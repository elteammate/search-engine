//! Opt-in ranked retrieval over small, independently built snapshots.
//! This module does not reinterpret Boolean postings as term frequencies.
mod dense;
mod fusion;
mod pipeline;
mod quorum;
mod rerank;
mod storage;
pub(crate) mod trees;

use crate::{Term, tokenizer};
pub use dense::{DenseHit, DenseIndex};
pub use fusion::{FusedHit, Fusion, FusionBudget, fuse};
pub use pipeline::{
    Admission, Language, PassageScore, Plan, Rescore, SearchBundle, SearchOutput, Settings, Source,
    Stages,
};
pub use quorum::{GATE_FEATURES, Quorum};
pub use rerank::{FeatureRow, RERANK_FEATURES, RerankedHit, Reranker};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
pub use storage::{IndexStats, RankIndex};
use storage::{List, Posting};

// Each matched query term occupies one bit per field in the L0 prediction cache.
const MAX_WORDS: usize = u64::BITS as usize;

// Selection and final order share a total comparator, including the ID tie
// break. Score every candidate, but sort only the requested prefix.
fn keep_best<T>(hits: &mut Vec<T>, limit: usize, order: impl Fn(&T, &T) -> std::cmp::Ordering) {
    if hits.len() > limit {
        hits.select_nth_unstable_by(limit, &order);
        hits.truncate(limit);
    }
    hits.sort_unstable_by(order);
}

#[derive(Debug, Default, Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    MatchedTerms,
    #[default]
    Bm25,
}

/// Match distinct words across both fields, then order the admitted documents.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub limit: usize,
    pub min_terms: usize,
    pub min_fraction: f64,
    pub quorum_margin: Option<f64>,
    /// Use exactly the candidate count of the supplied fixed rule. Select
    /// that many from OR by gate margin, then rank exclusively with L1.
    pub quorum_budget: bool,
    pub order: Order,
    pub k1: f64,
    pub b: f64,
    pub title_weight: f64,
    pub body_weight: f64,
    pub phrase_weight: f64,
    pub window_weight: f64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            limit: 100,
            min_terms: 1,
            min_fraction: 0.0,
            quorum_margin: None,
            quorum_budget: false,
            order: Order::Bm25,
            k1: 1.2,
            b: 0.75,
            title_weight: 1.0,
            body_weight: 1.0,
            phrase_weight: 0.0,
            window_weight: 0.0,
        }
    }
}

impl Config {
    fn validate(&self) -> Result<(), &'static str> {
        if !(1..=1000).contains(&self.limit)
            || self.min_terms == 0
            || !(0.0..=1.0).contains(&self.min_fraction)
            || self.quorum_margin.is_some_and(|x| !x.is_finite())
        {
            return Err("limit must be 1..1000, min_terms positive and min_fraction in [0,1]");
        }

        if !(0.0..=1.0).contains(&self.b)
            || !(0.0..=100.0).contains(&self.k1)
            || [
                self.title_weight,
                self.body_weight,
                self.phrase_weight,
                self.window_weight,
            ]
            .iter()
            .any(|&w| !(0.0..=1e6).contains(&w))
        {
            return Err("invalid BM25 or proximity parameters");
        }

        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
pub struct Hit {
    pub id: u32,
    pub score: f64,
    pub matched_terms: usize,
    /// Per-field scores before field weighting, in title then body order.
    pub bm25: [f64; 2],
    pub proximity_bonus: f64,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Ranked {
    pub matched: usize,
    pub admitted: usize,
    pub hits: Vec<Hit>,
}

struct Word<'a> {
    list: Option<&'a List>,
    idf: [f64; 2],
    importance: f64,
    needed: usize,
}

#[derive(Clone, Copy, Default)]
struct Match {
    word: usize,
    posting: Posting,
}

pub struct Query<'a> {
    index: &'a RankIndex,
    words: Vec<Word<'a>>,
    sequence: Vec<usize>,
    matches: Vec<Match>,
    offsets: Vec<usize>,
    total_idf: f64,
    max_idf: f64,
}

fn idf(n: usize, df: u32) -> f64 {
    ((n as f64 - f64::from(df) + 0.5) / (f64::from(df) + 0.5)).ln_1p()
}

impl RankIndex {
    /// Resolve the analyzed query once. A missing term still counts towards quorum.
    pub fn prepare(&self, text: &str) -> Result<Query<'_>, &'static str> {
        if text.len() > 4096 {
            return Err("query exceeds 4096 bytes");
        }

        let mut slots = HashMap::<Term, usize>::new();
        let mut sequence = Vec::new();
        let mut words = Vec::new();
        let mut offsets = vec![0; self.docs.len() + 1];

        for term in tokenizer::tokenize(text) {
            if sequence.len() >= MAX_WORDS {
                return Err("query exceeds 64 tokens");
            }

            let slot = *slots.entry(term).or_insert_with_key(|key| {
                let word = words.len();
                let list = self.terms.get(key);

                if let Some(list) = list {
                    for posting in &list.rows {
                        offsets[posting.row as usize + 1] += 1;
                    }
                }

                let df = list.map_or([0; 2], |l| l.df);
                words.push(Word {
                    list,
                    idf: df.map(|d| idf(self.docs.len(), d)),
                    importance: idf(self.docs.len(), list.map_or(0, |l| l.rows.len() as u32)),
                    needed: 0,
                });
                word
            });
            words[slot].needed += 1;
            sequence.push(slot);
        }

        // Store one compact row per document in a single allocation. Counts
        // become write cursors, then exclusive ends as we fill in query order.
        let mut count = 0;
        for offset in &mut offsets[1..] {
            let n = *offset;
            *offset = count;
            count += n;
        }

        let mut matches = vec![Match::default(); count];
        for (word, item) in words.iter().enumerate() {
            if let Some(list) = item.list {
                for &posting in &list.rows {
                    let cursor = &mut offsets[posting.row as usize + 1];
                    matches[*cursor] = Match { word, posting };
                    *cursor += 1;
                }
            }
        }

        Ok(Query {
            index: self,
            total_idf: words.iter().map(|w| w.importance).sum(),
            max_idf: words.iter().map(|w| w.importance).fold(0., f64::max),
            words,
            sequence,
            offsets,
            matches,
        })
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Proximity {
    exact: bool,
    compactness: f64,
}

impl Query<'_> {
    fn row(&self, row: usize) -> &[Match] {
        &self.matches[self.offsets[row]..self.offsets[row + 1]]
    }

    fn rows(&self) -> impl Iterator<Item = &[Match]> {
        self.offsets.windows(2).map(|w| &self.matches[w[0]..w[1]])
    }

    pub fn distinct_terms(&self) -> usize {
        self.words.len()
    }

    fn field_scores(&self, row: usize, matches: &[Match], config: &Config) -> [f64; 2] {
        let lengths = self.index.docs[row].lengths;
        [0, 1].map(|field| {
            let avg = self.index.averages[field];
            if avg == 0.0 {
                return 0.0;
            }

            let norm = config.k1 * (1. - config.b + config.b * f64::from(lengths[field]) / avg);
            matches
                .iter()
                .map(|m| {
                    let tf = f64::from(m.posting.tf[field]);
                    if tf == 0.0 {
                        return 0.0;
                    }
                    self.words[m.word].idf[field] * tf * (config.k1 + 1.) / (tf + norm)
                })
                .sum()
        })
    }

    // Minimum span must contain the complete query multiset within one field.
    // Positions are Unicode word ordinals, not byte or character offsets.
    fn proximity(&self, matches: &[Match]) -> [Proximity; 2] {
        let n = self.sequence.len();
        if n < 2 || matches.len() != self.words.len() {
            return [Proximity::default(); 2];
        }

        let eligible = [0, 1].map(|field| {
            matches
                .iter()
                .all(|m| m.posting.tf[field] as usize >= self.words[m.word].needed)
        });
        if !eligible[0] && !eligible[1] {
            return [Proximity::default(); 2];
        }

        let mut events = [Vec::new(), Vec::new()];
        for m in matches {
            let lists = self.words[m.word].list.unwrap().positions(m.posting);
            for (field, positions) in lists.into_iter().enumerate() {
                if eligible[field] {
                    events[field].extend(positions.into_iter().map(|p| (p, m.word)));
                }
            }
        }
        events.map(|mut hits| {
            if hits.is_empty() {
                return Proximity::default();
            }
            hits.sort_unstable();
            let exact = hits.windows(n).any(|w| {
                w[n - 1].0 - w[0].0 + 1 == n as u32
                    && w.iter().map(|p| p.1).eq(self.sequence.iter().copied())
            });
            let mut counts = vec![0; self.words.len()];
            let (mut left, mut satisfied, mut span) = (0, 0, u32::MAX);

            for &(end, word) in &hits {
                counts[word] += 1;
                if counts[word] == self.words[word].needed {
                    satisfied += 1;
                }

                while satisfied == self.words.len() {
                    let (start, drop_word) = hits[left];
                    span = span.min(end - start + 1);

                    if counts[drop_word] == self.words[drop_word].needed {
                        satisfied -= 1;
                    }
                    counts[drop_word] -= 1;
                    left += 1;
                }
            }
            Proximity {
                exact,
                compactness: n as f64 / f64::from(span),
            }
        })
    }

    fn score(&self, row: usize, matches: &[Match], config: &Config) -> Hit {
        let id = self.index.docs[row].doc.id;
        if config.order == Order::MatchedTerms {
            return Hit {
                id,
                score: matches.len() as f64,
                matched_terms: matches.len(),
                bm25: [0.; 2],
                proximity_bonus: 0.,
            };
        }

        let bm25 = self.field_scores(row, matches, config);
        let weights = [config.title_weight, config.body_weight];
        let proximity_bonus = if config.phrase_weight != 0. || config.window_weight != 0. {
            self.proximity(matches)
                .into_iter()
                .zip(weights)
                .map(|(p, w)| {
                    w * (config.phrase_weight * u8::from(p.exact) as f64
                        + config.window_weight * p.compactness)
                })
                .sum()
        } else {
            0.
        };

        let score = weights[0] * bm25[0] + weights[1] * bm25[1] + proximity_bonus;
        Hit {
            id,
            score,
            matched_terms: matches.len(),
            bm25,
            proximity_bonus,
        }
    }

    /// No DocId prefix cutoff. Rank all admissible matches before truncation.
    pub fn rank(&self, config: &Config) -> Result<Ranked, &'static str> {
        self.rank_with_gate(config, None)
    }

    pub fn rank_with_gate(
        &self,
        config: &Config,
        gate: Option<&Quorum>,
    ) -> Result<Ranked, &'static str> {
        self.rank_observing(config, gate, |_| {})
    }

    /// Observe admitted IDs before ranking. This hook cannot inject candidates
    /// or change their scores.
    pub fn rank_observing(
        &self,
        config: &Config,
        gate: Option<&Quorum>,
        mut observe: impl FnMut(u32),
    ) -> Result<Ranked, &'static str> {
        config.validate()?;
        if config.quorum_budget && config.quorum_margin.is_some() {
            return Err("choose either a learned threshold or fixed budget");
        }

        let cutoff = match config.quorum_margin {
            Some(margin) => Some((gate.ok_or("missing learned quorum model")?, margin)),
            None => None,
        };

        let minimum = config
            .min_terms
            .max((config.min_fraction * self.words.len() as f64).ceil() as usize);
        let mut hits = Vec::new();
        let mut matched = 0;
        let mut margins = quorum::MarginCache::default();
        let mut admit = |row: usize| {
            observe(self.index.docs[row].doc.id);
            hits.push(self.score(row, self.row(row), config));
        };

        if config.quorum_budget {
            let model = gate.ok_or("missing learned quorum model")?;
            let mut budget = 0;
            let mut candidates = Vec::new();

            for (row, matches) in self.rows().enumerate() {
                if matches.is_empty() {
                    continue;
                }
                budget += usize::from(matches.len() >= minimum);
                candidates.push((row, margins.predict(self, model, matches)));
            }
            matched = candidates.len();
            keep_best(&mut candidates, budget, |&(i, a), &(j, b)| {
                b.total_cmp(&a).then(i.cmp(&j))
            });
            for (row, _) in candidates {
                admit(row);
            }
        } else {
            for (row, matches) in self.rows().enumerate() {
                if matches.is_empty() {
                    continue;
                }
                matched += 1;
                if matches.len() >= minimum
                    && cutoff.is_none_or(|(model, margin)| {
                        margins.predict(self, model, matches) >= margin
                    })
                {
                    admit(row);
                }
            }
        }

        let admitted = hits.len();
        keep_best(&mut hits, config.limit, |a, b| {
            b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id))
        });
        Ok(Ranked {
            matched,
            admitted,
            hits,
        })
    }
}
