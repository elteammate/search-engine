//! Optional, stateless session reranking of the fixed L2 candidate pool.
//! The exported feature order and rank mixing reproduce the synthetic pilot;
//! prior clicked category memberships are real client events, never results.
use super::{
    ArticleIndex, Wiki, invalid,
    search::{Scored, bad},
    session_category::{COLD_READ_LIMIT, Categories, CategoryStore},
};
use crate::ranking::trees::Ensemble;
use caseless::Caseless;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, File},
    io::{self, Read},
    path::Path,
    sync::Arc,
    time::Instant,
};
use unicode_normalization::UnicodeNormalization;

const MAX_HISTORY: usize = 16;
const MAX_AGE: f64 = 1800.;
const TAU: f64 = 180.;
const HISTORY_FEATURES: [&str; 19] = [
    // L2 candidate score/order and query/title evidence.
    "score",
    "rank_recip",
    "rank_fraction",
    "matched_words",
    "query_title_jaccard",
    "query_title_coverage",
    "exact_title",
    "title_length",
    "enwiki",
    "current_query_language",
    // Decayed prior query profile (no inferred clicks).
    "prior_query_similarity",
    "prior_query_max_similarity",
    "query_history_match_title",
    "last_query_match_title",
    "query_history_language_affinity",
    "delay_log",
    "history_count",
    "new_query_fraction",
    "prior_title_delta",
];
const CATEGORY_FEATURES: [&str; 28] = [
    // The same nineteen history features in their original position.
    "score",
    "rank_recip",
    "rank_fraction",
    "matched_words",
    "query_title_jaccard",
    "query_title_coverage",
    "exact_title",
    "title_length",
    "enwiki",
    "current_query_language",
    "prior_query_similarity",
    "prior_query_max_similarity",
    "query_history_match_title",
    "last_query_match_title",
    "query_history_language_affinity",
    "delay_log",
    "history_count",
    "new_query_fraction",
    "prior_title_delta",
    // Nine explicit category features from actual prior article clicks.
    "category_weight_sum",
    "category_weight_mean",
    "category_weight_max",
    "category_overlap_count",
    "category_overlap_fraction",
    "category_cosine",
    "category_last_jaccard",
    "category_profile_mass",
    "category_count_log",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriorQuery {
    pub query: String,
    pub age_seconds: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriorClick {
    pub doc_id: u32,
    pub age_seconds: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionHistory {
    #[serde(default)]
    pub queries: Vec<PriorQuery>,
    #[serde(default)]
    pub clicks: Vec<PriorClick>,
}

impl SessionHistory {
    pub(super) fn validate(&self) -> io::Result<()> {
        let age = |x: f64| x.is_finite() && (0. ..=MAX_AGE).contains(&x);
        if self.queries.len() > MAX_HISTORY
            || self.clicks.len() > MAX_HISTORY
            || self.queries.iter().map(|q| q.query.len()).sum::<usize>() > 8192
            || self
                .queries
                .iter()
                .any(|q| q.query.is_empty() || q.query.len() > 2048 || !age(q.age_seconds))
            || self
                .clicks
                .iter()
                .any(|c| c.doc_id == 0 || !age(c.age_seconds))
        {
            return Err(bad("invalid or oversized session history"));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    version: u32,
    train_docs: u32,
    indexed_docs: u32,
    history_queries_lambda: f64,
    history_plus_categories_lambda: f64,
}

pub struct SessionModel {
    history: Ensemble,
    categories: Ensemble,
    membership: CategoryStore,
    settings: Config,
}

#[derive(Debug, Serialize)]
pub struct SessionSummary {
    pub mode: &'static str,
    pub reason: &'static str,
    pub prior_queries: usize,
    pub prior_clicks: usize,
    pub pool_size: usize,
    pub category_documents_needed: usize,
    pub category_cache_hits: usize,
    pub category_cold_reads: usize,
    pub lambda: Option<f64>,
    pub elapsed_ms: f64,
}

impl SessionSummary {
    pub(super) fn baseline(history: &SessionHistory, size: usize, reason: &'static str) -> Self {
        Self {
            mode: "baseline",
            reason,
            prior_queries: history.queries.len(),
            prior_clicks: history.clicks.len(),
            pool_size: size,
            category_documents_needed: 0,
            category_cache_hits: 0,
            category_cold_reads: 0,
            lambda: None,
            elapsed_ms: 0.,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct CategoryWeight {
    pub category: String,
    pub weight: f64,
}

#[derive(Debug, Serialize)]
pub struct SessionCandidate {
    pub id: u32,
    pub l2_rank: usize,
    pub final_rank: usize,
    pub score: f64,
    pub model_rank: usize,
    pub features: Vec<f32>,
    pub matching_categories: Vec<CategoryWeight>,
}

#[derive(Debug, Serialize)]
pub struct SessionInspection {
    pub feature_names: &'static [&'static str],
    pub top_categories: Vec<CategoryWeight>,
    pub candidates: Vec<SessionCandidate>,
}

fn tokens(text: &str) -> BTreeSet<String> {
    // Pilot tokenizer: Python NFKC → casefold → runs of alphanumerics;
    // this is deliberately separate from the positional article analyzer.
    let normalized: String = text.nfkc().default_case_fold().collect();
    normalized
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    a.intersection(b).count() as f64 / a.union(b).count().max(1) as f64
}

fn query_language(q: &BTreeSet<String>) -> f64 {
    const EN: &[&str] = &[
        "the", "of", "in", "for", "with", "what", "who", "where", "when", "why", "how", "is",
        "are", "and", "on", "to", "a", "an", "from", "was", "were",
    ];
    const FR: &[&str] = &[
        "le", "la", "les", "des", "du", "de", "en", "pour", "avec", "dans", "un", "une", "quel",
        "quels", "quelle", "quelles", "pourquoi", "comment", "est", "sont", "au", "aux", "et",
        "sur", "qui", "quoi", "où", "quand",
    ];
    let a = EN.iter().filter(|w| q.contains(**w)).count() as f64;
    let b = FR.iter().filter(|w| q.contains(**w)).count() as f64;
    (a - b) / (1. + a + b)
}

fn decay(age: f64) -> f64 {
    (-age / TAU).exp()
}

struct QueryProfile {
    query: BTreeSet<String>,
    terms: BTreeMap<String, f64>,
    last_query: BTreeSet<String>,
    continuity: f64,
    max_similarity: f64,
    language: f64,
    delay_log: f64,
    count: usize,
    new_fraction: f64,
    query_language: f64,
}

impl QueryProfile {
    fn new(current: &str, history: &SessionHistory) -> Self {
        let query = tokens(current);
        let mut terms = BTreeMap::new();
        let mut weight = 0.;
        let mut language = 0.;
        let mut continuity = 0.;
        let mut max_similarity = 0.0_f64;
        let mut queries: Vec<_> = history.queries.iter().collect();
        queries.sort_by(|a, b| b.age_seconds.total_cmp(&a.age_seconds));

        for prior in &queries {
            let previous = tokens(&prior.query);
            let w = decay(prior.age_seconds);
            let sim = jaccard(&query, &previous);
            continuity += sim * w;
            max_similarity = max_similarity.max(sim);
            language += w * query_language(&previous);
            weight += w;

            let portion = w / previous.len().max(1) as f64;
            for term in previous {
                *terms.entry(term).or_insert(0.) += portion;
            }
        }

        let (last_query, delay_log) = queries.last().map_or((BTreeSet::new(), 0.), |q| {
            (tokens(&q.query), q.age_seconds.ln_1p())
        });
        let new_fraction = query.iter().filter(|t| !terms.contains_key(*t)).count() as f64
            / query.len().max(1) as f64;
        let lang = query_language(&query);

        Self {
            query,
            terms,
            last_query,
            continuity: continuity / weight.max(1e-9),
            max_similarity,
            language: language / weight.max(1e-9),
            delay_log,
            count: queries.len(),
            new_fraction,
            query_language: lang,
        }
    }

    fn features(&self, title: &str, wiki: Wiki, score: f64, rank: usize, matched: u32) -> Vec<f32> {
        let title = tokens(title);
        let overlap = jaccard(&self.query, &title);
        let similarity = title
            .iter()
            .map(|t| self.terms.get(t).copied().unwrap_or(0.))
            .sum::<f64>()
            / self.terms.values().sum::<f64>().max(1e-9);
        let sign = if wiki == Wiki::En { 1. } else { -1. };
        [
            // Fixed 50-place L2 candidate features from the pilot.
            score,
            1. / rank as f64,
            rank as f64 / 50.,
            f64::from(matched),
            overlap,
            self.query.intersection(&title).count() as f64 / self.query.len().max(1) as f64,
            f64::from(self.query == title),
            title.len() as f64,
            f64::from(wiki == Wiki::En),
            self.query_language,
            // Query history features in the trained model's exact order.
            self.continuity,
            self.max_similarity,
            similarity,
            jaccard(&self.last_query, &title),
            sign * self.language,
            self.delay_log,
            self.count as f64,
            self.new_fraction,
            similarity - overlap,
        ]
        .map(|x| x as f32)
        .to_vec()
    }
}

#[derive(Default)]
struct CategoryProfile {
    weights: BTreeMap<Arc<str>, f64>,
    last: BTreeSet<Arc<str>>,
    at: Option<f64>,
}

impl CategoryProfile {
    fn advance(&mut self, t: f64) {
        if let Some(previous) = self.at {
            let factor = decay(t - previous);
            self.weights.retain(|_, v| {
                *v *= factor;
                *v > 1e-12
            });
        }
        self.at = Some(t);
    }

    fn click(&mut self, members: &Categories, t: f64, idf: impl Fn(&str) -> f64) {
        self.advance(t);
        self.last = members.iter().cloned().collect();

        let sum = self.last.iter().map(|c| idf(c)).sum::<f64>();
        if sum > 0. {
            for c in &self.last {
                *self.weights.entry(c.clone()).or_default() += idf(c) / sum;
            }
        }
    }

    fn features(&self, members: &Categories) -> [f32; 9] {
        let cs: BTreeSet<_> = members.iter().cloned().collect();
        let common: Vec<_> = cs
            .iter()
            .filter_map(|c| self.weights.get(c))
            .copied()
            .collect();
        let total = common.iter().sum::<f64>();
        let max = common.iter().copied().fold(0., f64::max);
        let denom = (self.weights.values().map(|v| v * v).sum::<f64>() * cs.len() as f64).sqrt();

        [
            // Candidate membership weight sum, mean and maximum.
            total,
            total / cs.len().max(1) as f64,
            max,
            // Coverage of the candidate's actual categories by the profile.
            common.len() as f64,
            common.len() as f64 / cs.len().max(1) as f64,
            if denom > 0. { total / denom } else { 0. },
            // Last-click Jaccard, profile mass and candidate category count.
            cs.intersection(&self.last).count() as f64 / cs.union(&self.last).count().max(1) as f64,
            self.weights.values().sum(),
            (cs.len() as f64).ln_1p(),
        ]
        .map(|v| v as f32)
    }

    fn explain(&self, members: Option<&Categories>, limit: usize) -> Vec<CategoryWeight> {
        let mut weights: Vec<_> = self
            .weights
            .iter()
            .filter(|(name, _)| members.is_none_or(|m| m.binary_search(name).is_ok()))
            .collect();
        weights.sort_by(|a, b| b.1.total_cmp(a.1).then(a.0.cmp(b.0)));
        weights
            .into_iter()
            .take(limit)
            .map(|(name, weight)| CategoryWeight {
                category: name.to_string(),
                weight: *weight,
            })
            .collect()
    }
}

fn blended_order(scores: &[f64], lambda: f64) -> (Vec<usize>, Vec<usize>) {
    // NumPy stable descending model order, then the same pilot rank blend
    // with baseline L2 order breaking every tie.
    let mut predicted: Vec<_> = (0..scores.len()).collect();
    predicted.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]));

    let mut ranks = vec![0; scores.len()];
    for (rank, &i) in predicted.iter().enumerate() {
        ranks[i] = rank;
    }

    let mix = |i: usize| (1. - lambda) * i as f64 + lambda * ranks[i] as f64;
    let mut order: Vec<_> = (0..scores.len()).collect();
    order.sort_by(|&a, &b| mix(a).total_cmp(&mix(b)));
    (order, ranks)
}

impl SessionModel {
    pub fn open(dir: &Path, snapshot: &Path, index: &ArticleIndex) -> io::Result<Self> {
        let cfg: Config =
            serde_json::from_reader(File::open(dir.join("config.json"))?.take(16384))?;
        if cfg.version != 1
            || !(0. ..=1.).contains(&cfg.history_queries_lambda)
            || !(0. ..=1.).contains(&cfg.history_plus_categories_lambda)
        {
            return Err(invalid("invalid session model configuration"));
        }

        let manifest = dir.join("snapshot-manifest.json");
        if fs::metadata(&manifest)?.len() > 8 << 20
            || fs::read(manifest)? != fs::read(snapshot.join("manifest.json"))?
        {
            return Err(invalid(
                "session category bundle is bound to a different snapshot",
            ));
        }

        Ok(Self {
            history: Ensemble::open(dir.join("history_queries.json"), &HISTORY_FEATURES)?,
            categories: Ensemble::open(
                dir.join("history_plus_categories.json"),
                &CATEGORY_FEATURES,
            )?,
            membership: CategoryStore::open(dir, index, cfg.train_docs, cfg.indexed_docs)?,
            settings: cfg,
        })
    }

    pub fn indexed_docs(&self) -> u32 {
        self.settings.indexed_docs
    }

    pub(super) fn rerank(
        &self,
        index: &ArticleIndex,
        query: &str,
        history: &SessionHistory,
        rows: &mut Vec<Scored>,
        inspect: bool,
    ) -> io::Result<(SessionSummary, Option<SessionInspection>)> {
        let start = Instant::now();
        let mut summary = SessionSummary::baseline(history, rows.len(), "no_history");

        if history.queries.is_empty() || rows.len() < 2 || rows.len() > 50 {
            if !history.queries.is_empty() {
                summary.reason = "candidate_pool_not_compatible";
            }
            return Ok((summary, None));
        }

        summary.mode = "query_history";
        summary.reason = "no_article_clicks";
        let profile = QueryProfile::new(query, history);
        let mut interest = CategoryProfile::default();
        let mut categories = HashMap::new();

        // Category signal is used only if the complete clicked/candidate
        // membership set is known. A budget or document error selects the
        // independently trained query-only model, not fabricated zeros.
        if !history.clicks.is_empty() {
            let needed: BTreeSet<_> = history
                .clicks
                .iter()
                .map(|c| c.doc_id)
                .chain(rows.iter().map(|s| index.pages[s.row as usize - 1].id))
                .collect();
            let hits = needed.iter().filter(|&&id| self.membership.has(id)).count();
            summary.category_documents_needed = needed.len();
            summary.category_cache_hits = hits;

            if needed.len() - hits > COLD_READ_LIMIT {
                summary.reason = "category_cold_read_budget";
            } else {
                let mut available = true;
                for id in needed {
                    match self.membership.get(index, id) {
                        Ok((value, cold)) => {
                            summary.category_cold_reads += usize::from(cold);
                            categories.insert(id, value);
                        }
                        Err(_) => {
                            available = false;
                            break;
                        }
                    }
                }
                if available {
                    let mut clicks: Vec<_> = history.clicks.iter().collect();
                    clicks.sort_by(|a, b| b.age_seconds.total_cmp(&a.age_seconds));
                    for click in clicks {
                        interest.click(&categories[&click.doc_id], -click.age_seconds, |c| {
                            self.membership.weight(c)
                        });
                    }
                    interest.advance(0.);
                    if interest.weights.is_empty() {
                        summary.reason = "clicked_articles_have_no_explicit_categories";
                    } else {
                        summary.mode = "history_plus_categories";
                        summary.reason = "complete_category_memberships";
                    }
                } else {
                    summary.reason = "category_membership_unavailable";
                }
            }
        }

        let use_cat = summary.mode == "history_plus_categories";
        let (model, lambda, names) = if use_cat {
            (
                &self.categories,
                self.settings.history_plus_categories_lambda,
                &CATEGORY_FEATURES[..],
            )
        } else {
            (
                &self.history,
                self.settings.history_queries_lambda,
                &HISTORY_FEATURES[..],
            )
        };
        summary.lambda = Some(lambda);

        let mut scores = Vec::with_capacity(rows.len());
        let mut traced = inspect.then(|| Vec::with_capacity(rows.len()));
        for (i, row) in rows.iter().enumerate() {
            let page = &index.pages[row.row as usize - 1];
            let mut features =
                profile.features(&page.title, page.wiki, row.value, i + 1, row.matched);
            if use_cat {
                features.extend(interest.features(&categories[&page.id]));
            }
            if !features.iter().all(|v| v.is_finite()) {
                return Err(invalid("nonfinite personalization feature"));
            }

            let score = model.margin(&features);
            scores.push(score);
            if let Some(t) = &mut traced {
                t.push(SessionCandidate {
                    id: page.id,
                    l2_rank: i + 1,
                    final_rank: 0,
                    score,
                    model_rank: 0,
                    features,
                    matching_categories: if use_cat {
                        interest.explain(Some(&categories[&page.id]), 5)
                    } else {
                        Vec::new()
                    },
                });
            }
        }

        let (order, model_ranks) = blended_order(&scores, lambda);
        let reordered: Vec<_> = order.iter().map(|&i| rows[i]).collect();
        *rows = reordered;

        let trace = traced.map(|mut candidates| {
            for (rank, &i) in order.iter().enumerate() {
                candidates[i].final_rank = rank + 1;
                candidates[i].model_rank = model_ranks[i] + 1;
            }
            SessionInspection {
                feature_names: names,
                top_categories: if use_cat {
                    interest.explain(None, 12)
                } else {
                    Vec::new()
                },
                candidates,
            }
        });

        summary.elapsed_ms = start.elapsed().as_secs_f64() * 1000.;
        Ok((summary, trace))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_features_and_stable_blending() {
        let history = SessionHistory {
            queries: vec![PriorQuery {
                query: "animal cat".into(),
                age_seconds: 180.,
            }],
            clicks: vec![],
        };
        let profile = QueryProfile::new("cat", &history);
        let f = profile.features("a cat", Wiki::En, 1., 1, 1);
        assert_eq!(f.len(), 19);
        assert_eq!(f[10], 0.5);
        assert_eq!(f[12], 0.5);
        assert_eq!(f[15], 180.0_f32.ln_1p());
        assert_eq!(blended_order(&[2., 2., 3.], 1.).0, vec![2, 0, 1]);
        assert_eq!(blended_order(&[2., 2., 3.], 0.).0, vec![0, 1, 2]);
        assert_eq!(
            tokens("Café—l’animal_２"),
            ["2", "animal", "café", "l"].map(str::to_owned).into()
        );
    }
}
