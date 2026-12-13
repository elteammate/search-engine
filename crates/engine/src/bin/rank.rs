//! Offline JSONL driver for the same engine used by the ranked demo.
use engine::ranking::{
    Config, DenseIndex, FusionBudget, GATE_FEATURES, Query, Quorum, RERANK_FEATURES, RankIndex,
    Reranker, fuse,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    env,
    io::{self, BufRead, Write},
    time::Instant,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    query: String,
    #[serde(default)]
    runs: Option<Vec<Config>>,
    #[serde(default)]
    details: bool,
    #[serde(default)]
    inspect: Vec<u32>,
    cuts: Option<Vec<f64>>,
    #[serde(default)]
    features: bool,
    #[serde(default)]
    rerank: bool,
    blend: Option<f64>,
    #[serde(default)]
    hybrid: bool,
}

impl Request {
    fn attach_reranking(
        &self,
        query: &Query<'_>,
        config: &Config,
        rerankers: &[Reranker],
        ids: &[u32],
        result: &mut Value,
    ) -> Result<(), &'static str> {
        if self.features || self.rerank || self.blend.is_some() {
            let start = Instant::now();
            let rows = query.rerank_features(config, ids)?;
            result["features_ns"] = json!(start.elapsed().as_nanos() as u64);
            if self.features {
                result["features"] = json!(rows);
            }
            if let Some(weight) = self.blend {
                let start = Instant::now();
                let scored = rerankers[0].blend(&rows, weight)?;
                let elapsed = start.elapsed().as_nanos() as u64;
                result["blended"] = json!({"elapsed_ns": elapsed,
                    "ids": scored.iter().map(|h|h.id).collect::<Vec<_>>()});
            }
            if self.rerank {
                let mut models = Vec::new();
                for model in rerankers {
                    let start = Instant::now();
                    let scored = model.rerank(&rows);
                    let elapsed = start.elapsed().as_nanos() as u64;
                    let mut model = json!({"elapsed_ns": elapsed,
                        "ids": scored.iter().map(|h|h.id).collect::<Vec<_>>()});
                    if self.features || self.details {
                        model["margins"] =
                            json!(scored.iter().map(|h| h.margin).collect::<Vec<_>>());
                    }
                    models.push(model);
                }
                result["reranked"] = Value::Array(models);
            }
        }
        Ok(())
    }
}

fn execute(
    index: &RankIndex,
    gate: Option<&Quorum>,
    rerankers: &[Reranker],
    dense: Option<&DenseIndex>,
    mut req: Request,
) -> Result<Value, &'static str> {
    if (req.rerank || req.blend.is_some()) && rerankers.is_empty() {
        return Err("missing reranker");
    }
    let started = Instant::now();
    let query = index.prepare(&req.query)?;
    let prepare_ns = started.elapsed().as_nanos() as u64;
    let runs = req.runs.take().unwrap_or_else(|| vec![Config::default()]);
    if req.hybrid && runs.len() != 1 {
        return Err("hybrid expects one lexical configuration");
    }
    if runs.len() > 64 {
        return Err("at most 64 configurations");
    }
    let mut results = Vec::new();
    for config in runs {
        let mut admitted = Vec::new();
        let start = Instant::now();
        let ranked = query.rank_observing(&config, gate, |id| {
            if !req.inspect.is_empty() {
                admitted.push(id);
            }
        })?;
        let elapsed = start.elapsed().as_nanos() as u64;
        let lexical: Vec<_> = ranked.hits.iter().map(|h| h.id).collect();
        let mut result = json!({
            "elapsed_ns": elapsed, "matched": ranked.matched, "admitted": ranked.admitted,
            "ids": lexical
        });
        if req.details {
            result["hits"] = json!(ranked.hits);
        }
        if !req.inspect.is_empty() {
            result["admitted_probes"] = json!(
                req.inspect
                    .iter()
                    .filter(|id| admitted.contains(id))
                    .collect::<Vec<_>>()
            );
        }
        req.attach_reranking(&query, &config, rerankers, &lexical, &mut result)?;
        if req.hybrid {
            let index = dense.ok_or("missing dense model")?;
            let start = Instant::now();
            let hits = index.search(&req.query, config.limit)?;
            let elapsed = start.elapsed().as_nanos() as u64;
            let ids: Vec<_> = hits.iter().map(|h| h.id).collect();
            let mut channel = json!({"ids": ids, "elapsed_ns": elapsed});
            if req.details {
                channel["hits"] = json!(hits);
            }
            req.attach_reranking(&query, &config, rerankers, &ids, &mut channel)?;
            result["dense"] = channel;
            for (name, policy) in [
                ("union_raw", FusionBudget::Raw),
                ("union", FusionBudget::Unique),
            ] {
                let start = Instant::now();
                let fused = fuse(&lexical, &ids, config.limit, policy)?;
                let elapsed = start.elapsed().as_nanos() as u64;
                let pool: Vec<_> = fused.hits.iter().map(|h| h.id).collect();
                let mut channel =
                    json!({"ids":pool, "consumed": fused.consumed, "elapsed_ns":elapsed});
                if req.details {
                    channel["hits"] = json!(fused.hits);
                }
                req.attach_reranking(&query, &config, rerankers, &pool, &mut channel)?;
                result[name] = channel;
            }
        }
        results.push(result);
    }
    let mut answer =
        json!({"distinct": query.distinct_terms(), "prepare_ns": prepare_ns, "results": results});
    if req.features {
        answer["schema"] = json!(RERANK_FEATURES);
    }
    if !req.inspect.is_empty() {
        answer["gate_features"] = json!(GATE_FEATURES);
        answer["inspected"] = Value::Array(req.inspect.into_iter().filter_map(|id|{
            let features = query.gate_input(id)?;
            Some(json!({"id":id, "features":features, "margin":gate.map(|m|m.margin(&features))}))
        }).collect());
    }
    if let Some(cuts) = req.cuts {
        let (counts, above) =
            query.calibration(gate.ok_or("missing learned quorum model")?, &cuts)?;
        answer["matches"] = json!(counts);
        answer["above"] = json!(above);
    }
    Ok(answer)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.as_slice() {
        [action, source] if action == "matrix" => {
            RankIndex::open(source)?.write_term_matrix(io::BufWriter::new(io::stdout().lock()))?;
        }
        [action, source, dest] if action == "build" => {
            let index = RankIndex::from_jsonl(source)?;
            index.write_new(dest)?;
            println!(
                "{}",
                json!({"stats":index.stats(), "file_bytes": std::fs::metadata(dest)?.len()})
            );
        }
        [action, path, options @ ..] if action == "batch" => {
            let index = RankIndex::open(path)?;
            let mut dense = None;
            let mut gate = None;
            let mut rerankers = Vec::new();
            for pair in options.chunks(2) {
                match pair {
                    [flag, file] if flag == "--gate" && gate.is_none() => {
                        gate = Some(Quorum::open(file)?)
                    }
                    [flag, file] if flag == "--l2" => rerankers.push(Reranker::open(file)?),
                    [flag, file] if flag == "--dense" && dense.is_none() => {
                        dense = Some(DenseIndex::open(&index, file)?)
                    }
                    _ => return Err("expected --gate MODEL, --dense FILE or --l2 MODEL".into()),
                }
            }
            let mut out = io::BufWriter::new(io::stdout().lock());
            for line in io::stdin().lock().lines() {
                let line = line?;
                let response = serde_json::from_str(&line)
                    .map_err(|e| e.to_string())
                    .and_then(|request| {
                        execute(&index, gate.as_ref(), &rerankers, dense.as_ref(), request)
                            .map_err(str::to_owned)
                    })
                    .unwrap_or_else(|message| json!({"error": message}));
                writeln!(out, "{response}")?;
                out.flush()?;
            }
        }
        _ => {
            return Err(
                "usage: rank build DOCUMENTS.jsonl NEW_FILE | rank matrix FILE | rank batch FILE [--gate MODEL] [--l2 MODEL] [--dense FILE] < REQUESTS.jsonl"
                    .into(),
            );
        }
    }
    Ok(())
}
