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
