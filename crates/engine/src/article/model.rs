//! CPU CatBoost inference uses the same numeric tree reader as the frozen
//! v1 experiment. Article and quorum schemas are distinct from v1.
use super::{ARTICLE_FEATURES, GateEvaluation, QUORUM_FEATURES, invalid};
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
    boolean: Option<super::boolean_gate::BooleanModel>,
    snippets: Option<super::snippets::SnippetModel>,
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
            boolean: super::boolean_gate::BooleanModel::open(dir)?,
            snippets: super::snippets::SnippetModel::open(dir)?,
        })
    }

    pub fn has_boolean_gate(&self) -> bool {
        self.boolean.is_some()
    }

    pub fn boolean_gate_defaults(&self) -> Option<(f64, usize)> {
        self.boolean.as_ref().map(|m| m.defaults())
    }

    pub(super) fn boolean_gate(&self) -> io::Result<&super::boolean_gate::BooleanModel> {
        self.boolean
            .as_ref()
            .ok_or_else(|| super::search::bad("model has no Boolean gate"))
    }

    pub fn has_snippet_model(&self) -> bool {
        self.snippets.is_some()
    }

    pub(super) fn snippet_model(&self) -> Option<&super::snippets::SnippetModel> {
        self.snippets.as_ref()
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

    pub(super) fn evaluate_gate(
        &self,
        features: &[f32],
        terms: usize,
    ) -> io::Result<GateEvaluation> {
        let raw_fraction = self.gate(features)?;
        let offset = self.settings.quorum_offset;
        let adjusted_fraction = raw_fraction + offset;
        let unrounded_count = adjusted_fraction * terms as f64;
        Ok(GateEvaluation {
            raw_fraction,
            offset,
            adjusted_fraction,
            unrounded_count,
            minimum: (unrounded_count + 0.5).floor().clamp(1., terms as f64) as usize,
        })
    }

    pub(super) fn weights(&self) -> [f64; 2] {
        [self.settings.lexical_weight, self.settings.model_weight]
    }

    pub(super) fn score_and_margin(&self, features: &[f32]) -> io::Result<(f64, f64)> {
        let margin = self.margin(features)?;
        debug_assert_eq!(ARTICLE_FEATURES[1], "l1_relative");
        let score = self.settings.lexical_weight * f64::from(features[1])
            + self.settings.model_weight * margin;
        Ok((score, margin))
    }
}
