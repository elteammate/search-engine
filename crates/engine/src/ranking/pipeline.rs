//! Ready-to-query pair of small passage indexes with shared EN/FR models.
//! No HTTP, pagination, logging or corpus writes in this layer.
use super::{Config, DenseIndex, FusionBudget, Hit, Order, Quorum, RankIndex, Reranker, fuse};
use crate::Document;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::File,
    io::{self, Read},
    path::Path,
    time::Instant,
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    En,
    Fr,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Body,
    Lexical,
    Dense,
    Hybrid,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Admission {
    Or,
    Half,
    Boosted,
    Recall,
    EqualCount,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rescore {
    None,
    L2,
    Blend,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub lang: Language,
    pub source: Source,
    pub admission: Admission,
    pub rescore: Rescore,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub lexical: Config,
    pub quorum_margin: f64,
    pub recall_margin: f64,
    pub blend: f64,
}

struct Collection {
    index: RankIndex,
    dense: DenseIndex,
}

impl Collection {
    fn open(dir: &Path, lang: &str) -> io::Result<Self> {
        let index = RankIndex::open(dir.join(format!("{lang}.rank")))?;
        let dense = DenseIndex::open(&index, dir.join(format!("{lang}.dense")))?;
        Ok(Self { index, dense })
    }
}

pub struct SearchBundle {
    en: Collection,
    fr: Collection,
    settings: Settings,
    gate: Quorum,
    reranker: Reranker,
}

#[derive(Debug, Default, Serialize)]
pub struct Stages {
    pub prepare_ns: u64,
    pub lexical_ns: u64,
    pub dense_ns: u64,
    pub fusion_ns: u64,
    pub features_ns: u64,
    pub rerank_ns: u64,
    pub total_ns: u64,
}

#[derive(Debug, Serialize)]
pub struct PassageScore {
    pub id: u32,
    pub score: f64,
    pub base_rank: usize,
    pub base_score: f64,
    pub lexical: Option<Hit>,
    pub cosine: Option<f32>,
    pub source_ranks: [Option<usize>; 2],
    pub relative: Option<f32>,
    pub margin: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct SearchOutput {
    pub timings: Stages,
    /// No lexical counts are reported for a dense-only search.
    pub matched: Option<usize>,
    pub admitted: Option<usize>,
    pub consumed: [usize; 2],
    pub hits: Vec<PassageScore>,
}

fn ns(since: Instant) -> u64 {
    since.elapsed().as_nanos() as u64
}

impl SearchBundle {
    pub fn open(dir: impl AsRef<Path>) -> io::Result<Self> {
        let dir = dir.as_ref();
        let input = File::open(dir.join("config.json"))?;
        let settings: Settings = serde_json::from_reader(input.take(16384))?;
        let cfg = &settings.lexical;
        if cfg.validate().is_err()
            || cfg.limit != 100
            || cfg.order != Order::Bm25
            || cfg.quorum_margin.is_some()
            || cfg.quorum_budget
            || cfg.min_fraction != 0.
            || cfg.min_terms != 1
            || !(0.0..=100.).contains(&settings.blend)
            || !settings.quorum_margin.is_finite()
            || !settings.recall_margin.is_finite()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid ranking settings",
            ));
        }
        Ok(Self {
            settings,
            gate: Quorum::open(dir.join("quorum.json"))?,
            reranker: Reranker::open(dir.join("l2-full.json"))?,
            en: Collection::open(dir, "en")?,
            fr: Collection::open(dir, "fr")?,
        })
    }

    fn collection(&self, lang: Language) -> &Collection {
        match lang {
            Language::En => &self.en,
            Language::Fr => &self.fr,
        }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn document_count(&self, lang: Language) -> usize {
        self.collection(lang).index.documents().len()
    }

    pub fn dimensions(&self, lang: Language) -> usize {
        self.collection(lang).dense.dimensions()
    }

    pub fn document(&self, lang: Language, id: u32) -> Option<&Document> {
        self.collection(lang).index.document(id)
    }

    /// All scores use the same L1, model, cosine and fusion implementations
    /// as the batch driver. Reranking may reorder only the selected IDs.
    pub fn search(&self, text: &str, plan: Plan) -> Result<SearchOutput, &'static str> {
        let started = Instant::now();
        let collection = self.collection(plan.lang);
        let mut timings = Stages::default();
        if plan.source == Source::Dense && plan.admission != Admission::Or {
            return Err("quorum applies only to lexical candidates");
        }
        if plan.source == Source::Body
            && (plan.admission != Admission::Or || plan.rescore != Rescore::None)
        {
            return Err("the body baseline uses OR with no reranking");
        }
        let mut cfg = match plan.source {
            Source::Body => Config {
                title_weight: 0.,
                ..Default::default()
            },
            _ => self.settings.lexical.clone(),
        };
        match plan.admission {
            Admission::Or => {}
            Admission::Half => cfg.min_fraction = 0.5,
            Admission::Boosted => cfg.quorum_margin = Some(self.settings.quorum_margin),
            Admission::Recall => cfg.quorum_margin = Some(self.settings.recall_margin),
            Admission::EqualCount => {
                cfg.min_fraction = 0.5;
                cfg.quorum_budget = true;
            }
        }
        let need_lexical = plan.source != Source::Dense;
        let query = if need_lexical || plan.rescore != Rescore::None {
            let start = Instant::now();
            let q = collection.index.prepare(text)?;
            timings.prepare_ns = ns(start);
            Some(q)
        } else {
            None
        };
        let mut matched = None;
        let mut admitted = None;
        let lexical = if need_lexical {
            let start = Instant::now();
            let result = query
                .as_ref()
                .unwrap()
                .rank_with_gate(&cfg, Some(&self.gate))?;
            timings.lexical_ns = ns(start);
            matched = Some(result.matched);
            admitted = Some(result.admitted);
            result.hits
        } else {
            Vec::new()
        };
        let dense = if matches!(plan.source, Source::Dense | Source::Hybrid) {
            let start = Instant::now();
            let result = collection.dense.search(text, cfg.limit)?;
            timings.dense_ns = ns(start);
            result
        } else {
            Vec::new()
        };
        let mut consumed = [lexical.len(), dense.len()];
        let mut hits: Vec<PassageScore> = match plan.source {
            Source::Hybrid => {
                let start = Instant::now();
                let fused = fuse(
                    &lexical.iter().map(|h| h.id).collect::<Vec<_>>(),
                    &dense.iter().map(|h| h.id).collect::<Vec<_>>(),
                    cfg.limit,
                    FusionBudget::Unique,
                )?;
                consumed = fused.consumed;
                timings.fusion_ns = ns(start);
                let mut lexical: HashMap<_, _> = lexical.into_iter().map(|h| (h.id, h)).collect();
                fused
                    .hits
                    .into_iter()
                    .enumerate()
                    .map(|(i, h)| {
                        let mut row = PassageScore::new(h.id, i, h.score, h.ranks);
                        row.lexical = h.ranks[0].and_then(|_| lexical.remove(&h.id));
                        row.cosine = h.ranks[1].map(|r| dense[r - 1].cosine);
                        row
                    })
                    .collect()
            }
            Source::Dense => dense
                .into_iter()
                .enumerate()
                .map(|(i, h)| {
                    let mut row = PassageScore::new(h.id, i, h.cosine.into(), [None, Some(i + 1)]);
                    row.cosine = Some(h.cosine);
                    row
                })
                .collect(),
            _ => lexical
                .into_iter()
                .enumerate()
                .map(|(i, h)| {
                    let mut row = PassageScore::new(h.id, i, h.score, [Some(i + 1), None]);
                    row.lexical = Some(h);
                    row
                })
                .collect(),
        };
        if plan.rescore != Rescore::None {
            let start = Instant::now();
            let ids: Vec<_> = hits.iter().map(|h| h.id).collect();
            let rows = query.as_ref().unwrap().rerank_features(&cfg, &ids)?;
            timings.features_ns = ns(start);
            let start = Instant::now();
            let scores = match plan.rescore {
                Rescore::Blend => self.reranker.blend(&rows, self.settings.blend)?,
                _ => self.reranker.rerank(&rows),
            };
            let mut pool: HashMap<_, _> = hits.into_iter().map(|h| (h.id, h)).collect();
            for row in rows {
                pool.get_mut(&row.id).unwrap().relative = Some(row.relative());
            }
            hits = scores
                .into_iter()
                .map(|s| {
                    let mut hit = pool.remove(&s.id).unwrap();
                    hit.margin = Some(s.margin);
                    hit.score = s.score;
                    hit
                })
                .collect();
            timings.rerank_ns = ns(start);
        }
        timings.total_ns = ns(started);
        Ok(SearchOutput {
            timings,
            matched,
            admitted,
            consumed,
            hits,
        })
    }
}

impl PassageScore {
    fn new(id: u32, i: usize, score: f64, ranks: [Option<usize>; 2]) -> Self {
        Self {
            id,
            score,
            base_rank: i + 1,
            base_score: score,
            source_ranks: ranks,
            lexical: None,
            cosine: None,
            relative: None,
            margin: None,
        }
    }
}
