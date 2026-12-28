//! L2 operates only on a supplied pool. It never fetches extra candidates.
use super::{Config, Match, Order, Query, trees::Ensemble};
use serde::Serialize;
use std::{collections::HashSet, io, path::Path};

// Ordered model schema: keep this in sync with the numeric input vector.
pub const RERANK_FEATURES: [&str; 31] = [
    // L1 fixed-pool scores.
    "l1_score",           // Raw BM25-based L1 score.
    "l1_reciprocal_rank", // 1 / (1-based L1 rank).
    "l1_relative",        // L1 score divided by the best pool score.
    // Document-level coverage.
    "coverage_words",         // Distinct query words.
    "coverage_hits",          // Distinct matched query words.
    "coverage_word_fraction", // Matched words / distinct query words.
    "coverage_total_idf",     // Sum of query-word importance.
    "coverage_idf",           // Sum of importance over matched words.
    "coverage_idf_fraction",  // Matched importance / total importance.
    "coverage_max_idf",       // Maximum matched importance.
    "coverage_rarest",        // 1 if a highest-importance word matches.
    // Title evidence.
    "title_bm25",    // BM25 score in title field.
    "title_length",  // Title token count.
    "title_hits",    // Distinct matched query words in title.
    "title_tf",      // Sum of query-term frequencies in title.
    "title_idf",     // Sum of importance over title matches.
    "title_density", // Title TF / title length (denominator at least 1).
    // Body evidence.
    "body_bm25",    // BM25 score in body field.
    "body_length",  // Body token count.
    "body_hits",    // Distinct matched query words in body.
    "body_tf",      // Sum of query-term frequencies in body.
    "body_density", // Body TF / body length (denominator at least 1).
    // Positions: phrase, window, adjacent/near pairs and first body match.
    "position_title_phrase", // 1 if exact query phrase occurs in title.
    "position_body_phrase",  // 1 if exact query phrase occurs in body.
    "position_title_window", // Query length / smallest complete-query title span.
    "position_body_window",  // Query length / smallest complete-query body span.
    "position_title_pairs",  // Fraction of ordered adjacent query pairs in title.
    "position_body_pairs",   // Fraction of ordered adjacent query pairs in body.
    "position_title_near",   // Fraction of query pairs within eight positions in title.
    "position_body_near",    // Fraction of query pairs within eight positions in body.
    "position_first_body",   // Reciprocal position of earliest body match.
];

#[derive(Debug, Serialize, PartialEq)]
pub struct FeatureRow {
    pub id: u32,
    pub features: [f32; RERANK_FEATURES.len()],
}

impl FeatureRow {
    pub(super) fn relative(&self) -> f32 {
        const RELATIVE: usize = 2;
        debug_assert_eq!(RERANK_FEATURES[RELATIVE], "l1_relative");
        self.features[RELATIVE]
    }
}

#[derive(Debug, Serialize, PartialEq)]
pub struct RerankedHit {
    pub id: u32,
    pub margin: f64,
    pub score: f64,
}

pub struct Reranker(Ensemble);

impl Reranker {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Ensemble::open(path, &RERANK_FEATURES).map(Self)
    }

    pub fn rerank(&self, rows: &[FeatureRow]) -> Vec<RerankedHit> {
        self.order(rows, None)
    }

    /// Add the learned margin to the within-pool relative lexical score.
    pub fn blend(
        &self,
        rows: &[FeatureRow],
        weight: f64,
    ) -> Result<Vec<RerankedHit>, &'static str> {
        if !(0.0..=100.0).contains(&weight) {
            return Err("invalid L2 weight");
        }

        Ok(self.order(rows, Some(weight)))
    }

    fn order(&self, rows: &[FeatureRow], weight: Option<f64>) -> Vec<RerankedHit> {
        let mut hits: Vec<_> = rows
            .iter()
            .map(|r| {
                let margin = self.0.margin(&r.features);
                let score = weight.map_or(margin, |w| f64::from(r.relative()) + w * margin);
                RerankedHit {
                    id: r.id,
                    margin,
                    score,
                }
            })
            .collect();
        hits.sort_unstable_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
        hits
    }
}

// Strict inequality ensures repeated terms use different occurrences.
fn forward_gap(a: &[u32], b: &[u32]) -> u32 {
    a.iter()
        .filter_map(|&p| b.get(b.partition_point(|&t| t <= p)).map(|&v| v - p))
        .min()
        .unwrap_or(u32::MAX)
}

impl Query<'_> {
    fn pair_evidence(&self, matches: &[Match]) -> ([f32; 2], [f32; 2], f32) {
        let mut positions = vec![[Vec::new(), Vec::new()]; self.words.len()];
        for m in matches {
            positions[m.word] = self.words[m.word].list.unwrap().positions(m.posting);
        }

        let mut adjacent = [0.; 2];
        let mut nearby = [0.; 2];

        for pair in self.sequence.windows(2) {
            for field in 0..2 {
                let a = &positions[pair[0]][field];
                let b = &positions[pair[1]][field];
                let gap = forward_gap(a, b);

                if gap == 1 {
                    adjacent[field] += 1.;
                }

                if gap.min(forward_gap(b, a)) <= 8 {
                    nearby[field] += 1.;
                }
            }
        }

        let denom = self.sequence.len().saturating_sub(1).max(1) as f32;
        let first = positions.iter().filter_map(|p| p[1].first()).min();
        (
            adjacent.map(|v| v / denom),
            nearby.map(|v| v / denom),
            first.map_or(0., |&p| 1. / p as f32),
        )
    }

    /// Recompute lexical evidence even for a dense-only hit. L1 relative score
    /// and rank are local to this fixed pool and independent of input order.
    pub fn rerank_features(
        &self,
        config: &Config,
        ids: &[u32],
    ) -> Result<Vec<FeatureRow>, &'static str> {
        config.validate()?;
        if config.order != Order::Bm25 || ids.len() > 1000 {
            return Err("L2 expects BM25 features and up to 1000 candidates");
        }

        let mut seen = HashSet::new();
        let mut pool = Vec::with_capacity(ids.len());

        for &id in ids {
            if !seen.insert(id) {
                return Err("duplicate L2 candidate");
            }

            let row = self
                .index
                .docs
                .binary_search_by_key(&id, |r| r.doc.id)
                .map_err(|_| "unknown L2 candidate")?;
            let hit = self.score(row, self.row(row), config);
            pool.push((row, hit));
        }
        pool.sort_unstable_by(|(i, a), (j, b)| b.score.total_cmp(&a.score).then_with(|| i.cmp(j)));
        let best = pool.first().map_or(0., |(_, h)| h.score);
        Ok(pool
            .into_iter()
            .enumerate()
            .map(|(rank, (row, hit))| {
                let matches = self.row(row);
                let [
                    words,
                    hits,
                    fraction,
                    total_idf,
                    matched_idf,
                    idf_fraction,
                    max_idf,
                    rarest,
                    title_hits,
                    body_hits,
                    title_idf,
                ] = self.coverage(matches);
                let [title_len, body_len] = self.index.docs[row].lengths.map(|v| v as f32);
                let [title_tf, body_tf] = [0, 1].map(|field| {
                    matches
                        .iter()
                        .map(|m| m.posting.tf[field] as f32)
                        .sum::<f32>()
                });
                let [title, body] = self.proximity(matches);
                let (adjacent, nearby, first) = self.pair_evidence(matches);
                FeatureRow {
                    id: hit.id,
                    features: [
                        hit.score as f32,
                        1. / (rank + 1) as f32,
                        if best > 0. {
                            (hit.score / best) as f32
                        } else {
                            0.
                        },
                        words,
                        hits,
                        fraction,
                        total_idf,
                        matched_idf,
                        idf_fraction,
                        max_idf,
                        rarest,
                        hit.bm25[0] as f32,
                        title_len,
                        title_hits,
                        title_tf,
                        title_idf,
                        title_tf / title_len.max(1.),
                        hit.bm25[1] as f32,
                        body_len,
                        body_hits,
                        body_tf,
                        body_tf / body_len.max(1.),
                        u8::from(title.exact) as f32,
                        u8::from(body.exact) as f32,
                        title.compactness as f32,
                        body.compactness as f32,
                        adjacent[0],
                        adjacent[1],
                        nearby[0],
                        nearby[1],
                        first,
                    ],
                }
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pair_distances_distinguish_order_gaps_and_singletons() {
        assert_eq!(forward_gap(&[1, 6], &[4, 7]), 1);
        assert_eq!(forward_gap(&[6], &[4, 17]), 11);
        assert_eq!(forward_gap(&[2], &[2]), u32::MAX);
        assert_eq!(forward_gap(&[2, 4], &[2, 4]), 2);
        assert_eq!(forward_gap(&[], &[1]), u32::MAX);
    }
}
