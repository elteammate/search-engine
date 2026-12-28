//! Equal-share reciprocal rank fusion. The score only uses the prefixes
//! consumed under the given budget, even when longer lists are available.
use serde::Serialize;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq)]
pub enum FusionBudget {
    /// Charge every result. A duplicate uses two slots.
    Raw,
    /// Refill duplicates up to the requested number of distinct results.
    Unique,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct FusedHit {
    pub id: u32,
    pub score: f64,
    /// One-based ranks in the consumed lexical and dense prefixes.
    pub ranks: [Option<usize>; 2],
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Fusion {
    pub consumed: [usize; 2],
    pub hits: Vec<FusedHit>,
}

/// Read the next lexical result, then the next dense result, and repeat.
/// Exhausting one source leaves the remaining slots to the other source.
pub fn fuse(
    lexical: &[u32],
    dense: &[u32],
    limit: usize,
    budget: FusionBudget,
) -> Result<Fusion, &'static str> {
    if !(1..=1000).contains(&limit) {
        return Err("fusion limit must be 1..1000");
    }

    let mut consumed = [0; 2];
    let mut ranks = HashMap::new();
    'merge: for i in 0..lexical.len().max(dense.len()) {
        for (channel, source) in [lexical, dense].into_iter().enumerate() {
            let Some(&id) = source.get(i) else {
                continue;
            };
            consumed[channel] += 1;

            if ranks.entry(id).or_insert([None; 2])[channel]
                .replace(i + 1)
                .is_some()
            {
                return Err("duplicate in one fusion source");
            }

            if ranks.len() == limit
                || (budget == FusionBudget::Raw && consumed[0] + consumed[1] == limit)
            {
                break 'merge;
            }
        }
    }

    let mut hits: Vec<_> = ranks
        .into_iter()
        .map(|(id, ranks)| FusedHit {
            id,
            score: ranks.iter().flatten().map(|&r| 1. / (60. + r as f64)).sum(),
            ranks,
        })
        .collect();
    hits.sort_unstable_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
    Ok(Fusion { consumed, hits })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charge_duplicates_and_never_peek_beyond_the_budget() {
        let lexical = [7, 2, 4, 5];
        let dense = [8, 7, 4, 8];
        let raw = fuse(&lexical, &dense, 4, FusionBudget::Raw).unwrap();
        assert_eq!(raw.consumed, [2, 2]);
        assert_eq!(raw.hits.iter().map(|h| h.id).collect::<Vec<_>>(), [7, 8, 2]);
        assert_eq!(raw.hits[0].score, 1. / 61. + 1. / 62.);
        assert_eq!(raw.hits[0].ranks, [Some(1), Some(2)]);
        let filled = fuse(&lexical, &dense, 4, FusionBudget::Unique).unwrap();
        assert_eq!(filled.consumed, [3, 2]);
        assert_eq!(filled.hits.len(), 4);
        assert_eq!(filled.hits[3].ranks, [Some(3), None]);
        assert!(fuse(&lexical, &dense, 10, FusionBudget::Unique).is_err());
    }

    #[test]
    fn short_lists_and_ties() {
        let tied = fuse(&[5], &[2, 1], 5, FusionBudget::Unique).unwrap();
        assert_eq!(tied.consumed, [1, 2]);
        assert_eq!(
            tied.hits.iter().map(|h| h.id).collect::<Vec<_>>(),
            [2, 5, 1]
        );
        assert_eq!(
            fuse(&[], &[5, 4], 2, FusionBudget::Raw).unwrap().consumed,
            [0, 2]
        );
        assert!(
            fuse(&[], &[], 1, FusionBudget::Raw)
                .unwrap()
                .hits
                .is_empty()
        );
        assert!(fuse(&[1], &[1], 0, FusionBudget::Unique).is_err());
    }
}
