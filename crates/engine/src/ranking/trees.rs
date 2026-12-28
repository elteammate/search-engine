//! Compact inference for numeric symmetric trees exported by scripts/ranking.
//! The first split addresses the least significant leaf-index bit.
use serde::Deserialize;
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tree {
    splits: Vec<(usize, f32)>,
    leaves: Vec<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Ensemble {
    schema: Vec<String>,
    scale: f64,
    bias: f64,
    trees: Vec<Tree>,
}

impl Ensemble {
    pub fn open(path: impl AsRef<Path>, schema: &[&str]) -> io::Result<Self> {
        let f = File::open(path)?;
        if !f.metadata()?.is_file() || f.metadata()?.len() > 4 << 20 {
            return Err(io::Error::other("expected a tree model up to 4 MiB"));
        }

        let model: Self = serde_json::from_reader(f.take(4 << 20))?;
        if model.schema != schema
            || !(1..=512).contains(&model.trees.len())
            || model.scale.abs() > 1e6
            || model.bias.abs() > 1e6
            || model.trees.iter().any(|tree| {
                tree.splits.len() > 10
                    || tree.leaves.len() != 1 << tree.splits.len()
                    || tree.leaves.iter().any(|x| x.abs() > 1e6)
                    || tree
                        .splits
                        .iter()
                        .any(|&(field, cut)| field >= schema.len() || !cut.is_finite())
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "wrong feature order or malformed tree model",
            ));
        }

        Ok(model)
    }

    /// Distinct native numeric split predicates, in deterministic order.
    pub(crate) fn split_predicates(&self) -> Vec<(usize, f32)> {
        let mut s: Vec<_> = self
            .trees
            .iter()
            .flat_map(|t| t.splits.iter().copied())
            .collect();
        s.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        s.dedup();
        s
    }

    pub(crate) fn bounded_shape(&self, max_trees: usize, max_depth: usize) -> bool {
        self.trees.len() <= max_trees && self.trees.iter().all(|t| t.splits.len() <= max_depth)
    }

    /// Conservative interval for the ensemble given intervals for each
    /// numeric feature. Enumerate only leaves compatible with known split
    /// outcomes. Correlation among unfixed splits is deliberately ignored.
    pub(crate) fn margin_bounds(&self, lo: &[f32], hi: &[f32]) -> (f64, f64) {
        let (mut lower, mut upper, mut magnitude) = (0., 0., self.bias.abs());
        for tree in &self.trees {
            let (mut true_bits, mut false_bits) = (0, 0);
            for (i, &(field, cut)) in tree.splits.iter().enumerate() {
                if lo[field] > cut {
                    true_bits |= 1 << i;
                }

                if hi[field] <= cut {
                    false_bits |= 1 << i;
                }
            }

            let (mut a, mut b) = (f64::INFINITY, f64::NEG_INFINITY);
            for (i, &leaf) in tree.leaves.iter().enumerate() {
                if i & true_bits == true_bits && i & false_bits == 0 {
                    a = a.min(leaf);
                    b = b.max(leaf);
                }
            }
            lower += a;
            upper += b;
            magnitude += a.abs().max(b.abs()) * self.scale.abs();
        }

        let a = self.bias + self.scale * lower;
        let b = self.bias + self.scale * upper;

        // Outward rounding guard (much wider than the accumulation error of
        // <=512 finite terms) also covers differences at a threshold tie.
        let pad = 1e-10 * (1. + magnitude);
        (a.min(b) - pad, a.max(b) + pad)
    }

    pub fn margin(&self, features: &[f32]) -> f64 {
        self.bias
            + self.scale
                * self
                    .trees
                    .iter()
                    .map(|tree| {
                        let mut leaf = 0;
                        for (bit, &(field, border)) in tree.splits.iter().enumerate() {
                            leaf |= usize::from(features[field] > border) << bit;
                        }
                        tree.leaves[leaf]
                    })
                    .sum::<f64>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn split_order_ties_scale_and_bias() {
        let model = Ensemble {
            schema: vec!["a".into(), "b".into()],
            scale: 2.,
            bias: -1.,
            trees: vec![Tree {
                splits: vec![(1, 1.5), (0, 0.5)],
                leaves: vec![0., 1., 2., 3.],
            }],
        };
        assert_eq!(model.margin(&[0.5, 1.5]), -1.);
        assert_eq!(model.margin(&[0.5, 1.6]), 1.);
        assert_eq!(model.margin(&[1., 1.5]), 3.);
        assert_eq!(model.margin(&[1., 1.6]), 5.);
    }
}
