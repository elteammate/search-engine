//! Offline JSONL driver for the same engine used by the ranked demo.
use engine::ranking::{Config, GATE_FEATURES, Quorum, RankIndex};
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
}

fn execute(index: &RankIndex, gate: Option<&Quorum>, req: Request) -> Result<Value, &'static str> {
    let started = Instant::now();
    let query = index.prepare(&req.query)?;
    let prepare_ns = started.elapsed().as_nanos() as u64;
    let runs = req.runs.unwrap_or_else(|| vec![Config::default()]);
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
        let mut result = json!({
            "elapsed_ns": elapsed, "matched": ranked.matched, "admitted": ranked.admitted,
            "ids": ranked.hits.iter().map(|h| h.id).collect::<Vec<_>>()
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
        results.push(result);
    }
    let mut answer =
        json!({"distinct": query.distinct_terms(), "prepare_ns": prepare_ns, "results": results});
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
        [action, source, dest] if action == "build" => {
            let index = RankIndex::from_jsonl(source)?;
            index.write_new(dest)?;
            println!(
                "{}",
                json!({"stats":index.stats(), "file_bytes": std::fs::metadata(dest)?.len()})
            );
        }
        [action, path, options @ ..] if action == "batch" => {
            let gate = match options {
                [] => None,
                [flag, file] if flag == "--gate" => Some(Quorum::open(file)?),
                _ => return Err("expected --gate MODEL".into()),
            };
            let index = RankIndex::open(path)?;
            let mut out = io::BufWriter::new(io::stdout().lock());
            for line in io::stdin().lock().lines() {
                let line = line?;
                let response = serde_json::from_str(&line)
                    .map_err(|e| e.to_string())
                    .and_then(|request| {
                        execute(&index, gate.as_ref(), request).map_err(str::to_owned)
                    })
                    .unwrap_or_else(|message| json!({"error": message}));
                writeln!(out, "{response}")?;
                out.flush()?;
            }
        }
        _ => {
            return Err(
                "usage: rank build DOCUMENTS.jsonl NEW_FILE | rank batch FILE [--gate MODEL] < REQUESTS.jsonl"
                    .into(),
            );
        }
    }
    Ok(())
}
