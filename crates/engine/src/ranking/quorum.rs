//! L0 admission before BM25 or position reads. Scores never affect ordering.
use super::{Match, Query, trees::Ensemble};
use std::{collections::HashMap, io, path::Path};

// A coverage vector depends only on the two sets of matched query words.
// The same query and model must own the cache for its entire lifetime.
#[derive(Default)]
pub(super) struct MarginCache(HashMap<[u64; 2], f64>);

impl MarginCache {
    pub(super) fn predict(&mut self, query: &Query<'_>, model: &Quorum, matches: &[Match]) -> f64 {
        let mut key = [0u64; 2];
        for m in matches {
            for (mask, tf) in key.iter_mut().zip(m.posting.tf) {
                *mask |= u64::from(tf > 0) << m.word;
            }
        }
        *self
            .0
            .entry(key)
            .or_insert_with(|| model.margin(&query.coverage(matches)))
    }
}

// Ordered model schema: keep this in sync with the numeric input vector.
pub const GATE_FEATURES: [&str; 11] = [
    // Query/document coverage for the passage-level L0 model.
    "distinct_words", // Number of distinct query words.
    "matched_words",  // Number of distinct matched query words.
    "word_fraction",  // Matched / distinct query words.
    "query_idf",      // Total query importance (IDF).
    "matched_idf",    // Total importance of matched words.
    "idf_fraction",   // Matched importance / total query importance.
    "strongest_idf",  // Maximum matched word importance.
    "rarest_present", // 1 if a highest-importance query word matches.
    "title_words",    // Distinct matched words in title.
    "body_words",     // Distinct matched words in body.
    "title_idf",      // Sum of title-matched word importance.
];

pub struct Quorum(Ensemble);

impl Quorum {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Ensemble::open(path, &GATE_FEATURES).map(Self)
    }

    pub fn margin(&self, features: &[f32; GATE_FEATURES.len()]) -> f64 {
        self.0.margin(features)
    }
}

impl Query<'_> {
    pub(super) fn coverage(&self, matches: &[Match]) -> [f32; GATE_FEATURES.len()] {
        let (mut sum, mut strongest, mut title_sum) = (0.0, 0.0_f64, 0.0);
        let (mut title, mut body) = (0, 0);

        for m in matches {
            let importance = self.words[m.word].importance;
            sum += importance;
            strongest = strongest.max(importance);

            if m.posting.tf[0] > 0 {
                title += 1;
                title_sum += importance;
            }
            body += usize::from(m.posting.tf[1] > 0);
        }

        let n = self.words.len() as f32;
        let count = matches.len() as f32;
        [
            n,
            count,
            count / n.max(1.),
            self.total_idf as f32,
            sum as f32,
            if self.total_idf > 0. {
                (sum / self.total_idf) as f32
            } else {
                0.
            },
            strongest as f32,
            u8::from(strongest > 0. && strongest == self.max_idf) as f32,
            title as f32,
            body as f32,
            title_sum as f32,
        ]
    }

    /// Offline training probes. Absent documents and nonmatches cannot enter the gate.
    pub fn gate_input(&self, id: u32) -> Option<[f32; GATE_FEATURES.len()]> {
        let row = self
            .index
            .docs
            .binary_search_by_key(&id, |r| r.doc.id)
            .ok()?;
        let m = self.row(row);
        (!m.is_empty()).then(|| self.coverage(m))
    }

    /// Offline calibration over the actual OR set. The first histogram counts
    /// exact match cardinalities, the second counts margins >= each threshold.
    pub fn calibration(
        &self,
        model: &Quorum,
        cuts: &[f64],
    ) -> Result<(Vec<usize>, Vec<usize>), &'static str> {
        if cuts.len() > 4096 || cuts.iter().any(|v| !v.is_finite()) || !cuts.is_sorted() {
            return Err("expected up to 4096 sorted, finite thresholds");
        }

        let mut counts = vec![0; self.words.len() + 1];
        let mut bins = vec![0; cuts.len() + 1];
        let mut margins = MarginCache::default();

        for matches in self.rows() {
            if matches.is_empty() {
                continue;
            }
            counts[matches.len()] += 1;
            let margin = margins.predict(self, model, matches);
            bins[cuts.partition_point(|&cut| cut <= margin)] += 1;
        }

        for i in (1..cuts.len()).rev() {
            bins[i] += bins[i + 1];
        }

        Ok((counts, bins[1..].to_vec()))
    }
}
