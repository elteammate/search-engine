//! Optional bounded, same-execution observations of article ranking.
//! No per-posting events or second retrieval are needed.
use super::{
    ARTICLE_FEATURES, BlockWork, Hit, QUORUM_FEATURES, Quorum, Ranking, SearchResult, search::Query,
};
use crate::Term;
use serde::Serialize;

pub(super) const CANDIDATE_CAP: usize = 50;

#[derive(Debug, Serialize)]
pub struct InspectedSearch {
    pub result: SearchResult,
    pub inspection: Inspection,
}

#[derive(Debug, Serialize)]
pub struct Stage {
    pub name: &'static str,
    pub start_ms: f64,
    pub end_ms: f64,
}

#[derive(Debug, Serialize)]
pub struct TermInspection {
    pub term: Term,
    /// Global document frequency, regardless of language/filter.
    pub df: u32,
    pub idf: f64,
    /// Logical encoded payload span, not physical reads.
    pub payload_bytes: u64,
    pub source: &'static str,
}

#[derive(Debug, Serialize)]
pub struct GateEvaluation {
    pub raw_fraction: f64,
    pub offset: f64,
    pub adjusted_fraction: f64,
    pub unrounded_count: f64,
    pub minimum: usize,
}

#[derive(Debug, Serialize)]
pub struct FeatureVector {
    pub names: &'static [&'static str],
    pub values: Vec<f32>,
}

#[derive(Debug, Serialize)]
pub struct QuorumInspection {
    pub policy: Quorum,
    pub minimum: usize,
    pub input: Option<FeatureVector>,
    pub evaluation: Option<GateEvaluation>,
}

impl QuorumInspection {
    pub(super) fn adaptive(&mut self, values: Vec<f32>, evaluation: GateEvaluation) {
        self.input = Some(FeatureVector {
            names: &QUORUM_FEATURES,
            values,
        });
        self.evaluation = Some(evaluation);
    }
}

#[derive(Debug, Serialize)]
pub struct CandidateInspection {
    /// The score in this hit is the L1 score before any reranking.
    pub l1: Hit,
    pub l1_rank: usize,
    pub l2_rank: Option<usize>,
    pub l2_score: Option<f64>,
    pub l2_margin: Option<f64>,
    pub l2_features: Option<Vec<f32>>,
    /// Rank among returned hits (null if outside requested limit).
    pub final_rank: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct Inspection {
    pub query: String,
    pub tokens: Vec<Term>,
    pub terms: Vec<TermInspection>,
    pub quorum: QuorumInspection,
    pub lexical_ranking: Ranking,
    pub candidate_budget: usize,
    pub retained: usize,
    pub candidate_cap: usize,
    pub l2_feature_names: &'static [&'static str],
    /// [weight of L1 relative score, weight of raw model margin].
    pub l2_weights: Option<[f64; 2]>,
    /// At most CANDIDATE_CAP rows in their original L1 order.
    pub candidates: Vec<CandidateInspection>,
    pub blocks: Option<BlockWork>,
    pub stages: Vec<Stage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub personalization: Option<super::SessionInspection>,
}

impl Inspection {
    pub(super) fn new(query: &str, policy: Quorum) -> Self {
        Self {
            query: query.to_owned(),
            tokens: Vec::new(),
            terms: Vec::new(),
            quorum: QuorumInspection {
                policy,
                minimum: 0,
                input: None,
                evaluation: None,
            },
            lexical_ranking: Ranking::default(),
            candidate_budget: 0,
            retained: 0,
            candidate_cap: CANDIDATE_CAP,
            l2_feature_names: &ARTICLE_FEATURES,
            l2_weights: None,
            candidates: Vec::new(),
            blocks: None,
            stages: Vec::new(),
            personalization: None,
        }
    }

    pub(super) fn stage(&mut self, name: &'static str, end_ms: f64) {
        let start_ms = self.stages.last().map_or(0., |s| s.end_ms);
        self.stages.push(Stage {
            name,
            start_ms,
            end_ms: end_ms.max(start_ms),
        });
    }

    pub(super) fn collect_stages(&mut self, end_ms: f64, forward_ms: f64) {
        let start_ms = self.stages.last().map_or(0., |s| s.end_ms);
        self.stage("L1 scan & scoring", (end_ms - forward_ms).max(start_ms));
        self.stage("Eligibility & pool finalization", end_ms);
    }

    pub(super) fn query(&mut self, q: &Query) {
        self.tokens = q
            .sequence
            .iter()
            .map(|&i| q.words[i].text.clone())
            .collect();
        self.terms = q
            .words
            .iter()
            .map(|word| {
                let (payload_bytes, source) = match &word.source {
                    super::search::Source::Full(list) => (list.payload_bytes() as u64, "full"),
                    super::search::Source::Blocks(list) => (u64::from(list.bytes()), "blocks"),
                };
                TermInspection {
                    term: word.text.clone(),
                    df: word.df(),
                    idf: word.idf,
                    payload_bytes,
                    source,
                }
            })
            .collect();
    }
}
