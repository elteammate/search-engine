//! Numeric features for whole articles. The online scorer and offline export
//! share this code. Relevance labels and target IDs are never inputs to scoring.
use super::{
    ArticleIndex, Coordinates, Page, SearchRequest, Stats, Wiki, invalid,
    search::{Query, Scored, Source, bad, bm25, early},
};
use crate::{Term, tokenizer};
use serde::Serialize;
use std::{collections::HashSet, io, time::Instant};

pub const ARTICLE_FEATURES: [&str; 37] = [
    "l1_score",
    "l1_relative",
    "l1_reciprocal_rank",
    "l1_gap",
    "query_words",
    "query_idf",
    "query_max_idf",
    "coverage_words",
    "coverage_fraction",
    "coverage_idf_fraction",
    "coverage_rarest",
    "title_bm25",
    "title_length",
    "title_hits",
    "title_idf_fraction",
    "title_density",
    "title_exact",
    "title_in_query",
    "title_has_query",
    "title_trigram",
    "title_parenthesis",
    "body_bm25",
    "body_length",
    "body_hits",
    "body_idf_fraction",
    "body_tf",
    "body_density",
    "early_title",
    "early_body",
    "early_title_adjacent",
    "early_body_adjacent",
    "early_lead",
    "early_first_weighted",
    "language_mean",
    "language_match",
    "language_vote",
    "language_stop",
];

pub const QUORUM_FEATURES: [&str; 13] = [
    "words",
    "tokens",
    "mean_chars",
    "total_idf",
    "max_idf",
    "min_idf",
    "mean_idf",
    "common",
    "rare",
    "absent",
    "sum_df_fraction",
    "language_confidence",
    "stop_fraction",
];

#[derive(Debug, Serialize)]
pub struct Candidate {
    pub id: u32,
    pub wiki: Wiki,
    pub source_page_id: u64,
    pub score: f64,
    pub features: Vec<f32>,
}

#[derive(Debug, Serialize)]
pub struct CandidatePool {
    pub candidates: Vec<Candidate>,
    pub query_features: Vec<f32>,
    pub stats: Stats,
    pub terms: Vec<Term>,
    /// Match counts for the requested audit IDs, computed after retrieval.
    /// No candidates are added to the fixed pool by this diagnostic.
    pub probe_counts: Vec<u32>,
}

fn fraction(n: f64, d: f64) -> f64 {
    if d == 0. { 0. } else { n / d }
}

fn language_vote(t: &str) -> f64 {
    match t {
        "who" | "when" | "how" | "what" | "which" | "why" | "where" | "of" | "on" | "in"
        | "the" | "is" | "was" | "are" | "did" | "were" | "do" | "does" | "has" | "and"
        | "with" | "by" | "for" | "from" | "to" | "that" => 1.,
        "qui" | "quand" | "comment" | "quel" | "quelle" | "quels" | "quelles" | "pourquoi"
        | "où" | "de" | "du" | "des" | "sur" | "dans" | "en" | "le" | "la" | "les" | "un"
        | "une" | "est" | "était" | "sont" | "été" | "aux" | "au" | "avec" | "par" | "pour"
        | "et" | "que" | "à" => -1.,
        _ => 0.,
    }
}

fn trigrams(words: impl Iterator<Item = impl AsRef<str>>) -> HashSet<[char; 3]> {
    let mut chars = vec![' '];
    for word in words {
        chars.extend(word.as_ref().chars());
        chars.push(' ');
    }
    chars.windows(3).map(|c| [c[0], c[1], c[2]]).collect()
}

pub(super) struct Context {
    ratios: Vec<f64>,
    mean: f64,
    vote: f64,
    stop: f64,
    sum_idf: f64,
    max_idf: f64,
    sequence: Vec<Term>,
    trigrams: HashSet<[char; 3]>,
}

impl Context {
    pub fn new(index: &ArticleIndex, q: &Query) -> io::Result<Self> {
        let en = f64::from(index.info.enwiki);
        let fr = f64::from(index.info.frwiki);
        let mut ratios = Vec::with_capacity(q.words.len());
        let mut stop = 0.;
        let mut sum_idf = 0.;
        let mut max_idf = 0.0_f64;
        for word in &q.words {
            let df = f64::from(word.df());
            let df_en = if let Source::Blocks(list) = &word.source {
                f64::from(list.english)
            } else if index.english_first {
                let mut cursor = word.full()?.cursor();
                f64::from(cursor.count_before(index.info.enwiki.saturating_add(1))?)
            } else {
                let mut cursor = word.full()?.cursor();
                let mut english = 0.;
                while cursor.next()? {
                    let page = index
                        .pages
                        .get(cursor.row as usize - 1)
                        .ok_or_else(|| invalid("invalid posting row"))?;
                    if page.wiki == Wiki::En {
                        english += 1.;
                    }
                }
                english
            };
            // Estimate evidence from per-wiki prevalence, shrinking very
            // rare words towards equal prevalence in the two collections.
            let prior = 12. / (en + fr);
            let ratio = if en == 0. || fr == 0. {
                0.
            } else {
                ((df_en / en + prior) / ((df - df_en) / fr + prior))
                    .ln()
                    .clamp(-4., 4.)
            };
            ratios.push(ratio);
            stop += language_vote(&word.text);
            sum_idf += word.idf;
            max_idf = max_idf.max(word.idf);
        }
        let n = q.words.len() as f64;
        let mean = ratios.iter().sum::<f64>() / n;
        let vote = ratios
            .iter()
            .map(|&x| {
                if x > 0.4 {
                    1.
                } else if x < -0.4 {
                    -1.
                } else {
                    0.
                }
            })
            .sum::<f64>()
            / n;
        let sequence: Vec<_> = q
            .sequence
            .iter()
            .map(|&i| q.words[i].text.clone())
            .collect();
        let trigrams = trigrams(sequence.iter());
        Ok(Self {
            ratios,
            mean,
            vote,
            stop,
            sum_idf,
            max_idf,
            sequence,
            trigrams,
        })
    }

    pub fn gate(&self, q: &Query, documents: u32) -> Vec<f32> {
        let n = q.words.len() as f64;
        let mut total = 0.;
        let mut rare = 0.;
        let mut common = 0.;
        let mut missing = 0.;
        let mut min = f64::INFINITY;
        let mut chars = 0.;
        let mut function = 0.;
        for w in &q.words {
            let freq = f64::from(w.df()) / f64::from(documents);
            total += freq;
            min = min.min(w.idf);
            common += f64::from(freq > 0.1);
            rare += f64::from(freq < 0.001);
            missing += f64::from(w.df() == 0);
            chars += w.text.chars().count() as f64;
            function += language_vote(&w.text).abs();
        }
        let features: [f64; QUORUM_FEATURES.len()] = [
            n,
            q.sequence.len() as f64,
            chars / n,
            self.sum_idf,
            self.max_idf,
            min,
            self.sum_idf / n,
            common / n,
            rare / n,
            missing / n,
            total,
            self.mean.abs(),
            function / n,
        ];
        features.map(|x| x as f32).to_vec()
    }

    fn features(
        &self,
        q: &Query,
        page: &Page,
        coords: &[Coordinates],
        rows: &[Scored],
        rank: usize,
    ) -> Vec<f32> {
        let [t, b] = page.lengths;
        let [at, ab] = q.avg;
        let n = q.words.len() as f64;
        let s = rows[rank];
        let hits = f64::from(s.matched);
        let mut idf = 0.;
        let mut best = 0.0_f64;
        let mut bm = [0., 0.];
        let mut field_hits = [0., 0.];
        let mut field_idf = [0., 0.];
        let mut body_tf = 0.;
        let mut lead = 0.;
        let mut first = 0.;
        let mut evidence = 0.;
        for (i, (c, w)) in coords.iter().zip(&q.words).enumerate() {
            if c.title.tf + c.body.tf == 0 {
                continue;
            }
            idf += w.idf;
            best = best.max(w.idf);
            evidence += self.ratios[i];
            if c.title.tf != 0 {
                field_hits[0] += 1.;
                field_idf[0] += w.idf;
                bm[0] += w.idf * bm25(c.title.tf, t, at, 1.2, 0.35);
            }
            if let Some(&p) = c.body.positions().first() {
                field_hits[1] += 1.;
                field_idf[1] += w.idf;
                bm[1] += w.idf * bm25(c.body.tf, b, ab, 1.2, 0.75);
                body_tf += f64::from(c.body.tf);
                lead += f64::from(p < 128);
                first += w.idf / (1. + (1. + f64::from(p)).ln());
            }
        }
        let mut proximity = [0., 0.];
        let mut adjacent = [0., 0.];
        for pair in q.sequence.windows(2) {
            let (l, r) = (coords[pair[0]], coords[pair[1]]);
            for (i, gap) in [early(l.title, r.title), early(l.body, r.body)]
                .into_iter()
                .enumerate()
            {
                proximity[i] += gap;
                adjacent[i] += f64::from(gap == 1.);
            }
        }
        let pairs = (q.sequence.len() - 1).max(1) as f64;
        // Full title information comes from the forward page directory.
        let title: Vec<_> = tokenizer::tokenize(&page.title).collect();
        let grams = trigrams(title.iter());
        let dice = fraction(
            2. * self.trigrams.intersection(&grams).count() as f64,
            (self.trigrams.len() + grams.len()) as f64,
        );
        let sign = if page.wiki == Wiki::En { 1. } else { -1. };
        let contains = |a: &[Term], b: &[Term]| !b.is_empty() && a.windows(b.len()).any(|w| w == b);
        let features: [f64; ARTICLE_FEATURES.len()] = [
            s.value,
            fraction(s.value, rows[0].value),
            1. / (rank + 1) as f64,
            rows[0].value - s.value,
            n,
            self.sum_idf,
            self.max_idf,
            hits,
            hits / n,
            idf / self.sum_idf,
            f64::from(best == self.max_idf),
            bm[0],
            f64::from(t),
            field_hits[0],
            field_idf[0] / self.sum_idf,
            fraction(field_hits[0], f64::from(t)),
            f64::from(title == self.sequence),
            f64::from(contains(&self.sequence, &title)),
            f64::from(contains(&title, &self.sequence)),
            dice,
            f64::from(page.title.contains('(')),
            bm[1],
            f64::from(b),
            field_hits[1],
            field_idf[1] / self.sum_idf,
            body_tf,
            fraction(body_tf, f64::from(b)),
            proximity[0] / pairs,
            proximity[1] / pairs,
            adjacent[0] / pairs,
            adjacent[1] / pairs,
            lead / n,
            first / self.sum_idf,
            sign * self.mean,
            sign * fraction(evidence, hits),
            sign * self.vote,
            sign * self.stop,
        ];
        features.map(|x| x as f32).to_vec()
    }
}

impl ArticleIndex {
    /// Reuse coordinates retained for the L1 winners. Exact post-filtering
    /// can inspect arbitrarily deep ranks, so that path re-seeks only the
    /// confirmed rows. Both paths bound memory by pool size × query length.
    pub(super) fn features(
        &self,
        q: &Query,
        context: &Context,
        rows: &[Scored],
        pool: super::search::Pool,
    ) -> io::Result<Vec<Candidate>> {
        let coords = if let Some(mut saved) = pool.retained {
            rows.iter()
                .map(|s| {
                    saved
                        .remove(&s.row)
                        .ok_or_else(|| invalid("missing retained coordinates"))
                })
                .collect::<io::Result<Vec<_>>>()?
        } else {
            let mut sorted: Vec<_> = rows
                .iter()
                .enumerate()
                .map(|(rank, s)| (s.row, rank))
                .collect();
            sorted.sort_unstable();
            let mut coords = vec![vec![Coordinates::default(); q.words.len()]; rows.len()];
            for (i, w) in q.words.iter().enumerate() {
                let mut c = w.full()?.cursor();
                for &(row, rank) in &sorted {
                    if c.seek(row)? && c.row == row {
                        coords[rank][i] = c.hit;
                    }
                }
            }
            coords
        };
        let mut out = Vec::with_capacity(rows.len());
        for (rank, s) in rows.iter().enumerate() {
            let p = &self.pages[s.row as usize - 1];
            let fs = context.features(q, p, &coords[rank], rows, rank);
            out.push(Candidate {
                id: p.id,
                wiki: p.wiki,
                source_page_id: p.source_page_id,
                score: s.value,
                features: fs,
            });
        }
        Ok(out)
    }

    pub fn candidate_pool(&self, req: &SearchRequest, probe: &[u32]) -> io::Result<CandidatePool> {
        let start = Instant::now();
        let (q, filter) = self.prepare(req, false)?;
        if filter.exact()
            || req.minimum_match != 1
            || req.quorum != super::Quorum::Fixed
            || req.ranking == super::Ranking::Learned
            || probe.len() > 256
        {
            return Err(bad(
                "pool export requires OR, no phrase predicates and at most 256 audit IDs",
            ));
        }
        let mut stats = Stats {
            minimum_match: 1,
            postings: q.words.iter().map(|w| u64::from(w.df())).sum(),
            match_counts: vec![0; q.words.len() + 1],
            lookup_ms: start.elapsed().as_secs_f64() * 1000.,
            ..Default::default()
        };
        let t = Instant::now();
        let mut pool = super::search::Pool::new(req.limit, false, true);
        let rows = self.collect(&q, &filter, req, &mut pool, &mut stats, None)?;
        stats.scoring_ms = t.elapsed().as_secs_f64() * 1000. - stats.forward_ms;
        let t = Instant::now();
        let context = Context::new(self, &q)?;
        let candidates = self.features(&q, &context, &rows, pool)?;
        let query_features = context.gate(&q, self.info.documents);
        stats.features_ms = t.elapsed().as_secs_f64() * 1000.;
        stats.total_ms = start.elapsed().as_secs_f64() * 1000.;
        // Evaluation-only probe diagnostics. Freeze the pool first. No scorer,
        // selector or feature function above has access to these IDs.
        let mut probe_counts = vec![];
        for &id in probe {
            let row = self
                .pages
                .binary_search_by_key(&id, |p| p.id)
                .map_err(|_| bad("unknown audit document ID"))? as u32
                + 1;
            let mut count = 0;
            for w in &q.words {
                let mut c = w.full()?.cursor();
                if c.seek(row)? && c.row == row {
                    count += 1;
                }
            }
            probe_counts.push(count);
        }
        let terms = q.words.into_iter().map(|w| w.text).collect();
        Ok(CandidatePool {
            candidates,
            query_features,
            stats,
            terms,
            probe_counts,
        })
    }
}
