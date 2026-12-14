//! CPU CatBoost inference uses the same numeric tree reader as the frozen
//! v1 experiment. Article and quorum schemas are distinct from v1.
use super::{ARTICLE_FEATURES, QUORUM_FEATURES, invalid};
use crate::ranking::trees::Ensemble;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Config {
    version: u32,
    candidate_budget: usize,
    lexical_weight: f64,
    model_weight: f64,
    quorum_offset: f64,
}

pub struct ArticleModel {
    settings: Config,
    ranker: Ensemble,
    quorum: Ensemble,
}

impl ArticleModel {
    pub fn open(dir: &Path) -> io::Result<Self> {
        let settings: Config =
            serde_json::from_reader(File::open(dir.join("config.json"))?.take(16384))?;
        if settings.version != 1
            || !(1..=100).contains(&settings.candidate_budget)
            || !(0.0..=10.0).contains(&settings.lexical_weight)
            || !(0.0..=10.0).contains(&settings.model_weight)
            || settings.lexical_weight + settings.model_weight == 0.
            || !(-1.0..=1.0).contains(&settings.quorum_offset)
        {
            return Err(invalid("invalid article model configuration"));
        }
        let ranker = Ensemble::open(dir.join("ranker.json"), &ARTICLE_FEATURES)?;
        let quorum = Ensemble::open(dir.join("quorum.json"), &QUORUM_FEATURES)?;
        Ok(Self {
            settings,
            ranker,
            quorum,
        })
    }

    pub fn budget(&self) -> usize {
        self.settings.candidate_budget
    }

    pub fn margin(&self, features: &[f32]) -> io::Result<f64> {
        if features.len() != ARTICLE_FEATURES.len() || !features.iter().all(|x| x.is_finite()) {
            return Err(invalid("invalid article feature vector"));
        }
        Ok(self.ranker.margin(features))
    }

    pub fn gate(&self, features: &[f32]) -> io::Result<f64> {
        if features.len() != QUORUM_FEATURES.len() || !features.iter().all(|x| x.is_finite()) {
            return Err(invalid("invalid quorum feature vector"));
        }
        Ok(self.quorum.margin(features))
    }

    pub(super) fn minimum(&self, features: &[f32], terms: usize) -> io::Result<usize> {
        let fraction = self.gate(features)? + self.settings.quorum_offset;
        Ok((fraction * terms as f64 + 0.5)
            .floor()
            .clamp(1., terms as f64) as usize)
    }

    pub(super) fn score(&self, features: &[f32]) -> io::Result<f64> {
        let margin = self.margin(features)?;
        debug_assert_eq!(ARTICLE_FEATURES[1], "l1_relative");
        Ok(self.settings.lexical_weight * f64::from(features[1])
            + self.settings.model_weight * margin)
    }
}
