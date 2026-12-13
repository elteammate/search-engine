//! Offline JSONL driver for the same engine used by the ranked demo.
use engine::ranking::{Config, RankIndex};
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
    runs: Vec<Config>,
    #[serde(default)]
    details: bool,
}

fn execute(index: &RankIndex, mut req: Request) -> Result<Value, &'static str> {
    let started = Instant::now();
    let query = index.prepare(&req.query)?;
    let prepare_ns = started.elapsed().as_nanos() as u64;
    if req.runs.is_empty() {
        req.runs.push(Config::default());
    }
    if req.runs.len() > 64 {
        return Err("at most 64 configurations");
    }
    let mut results = Vec::new();
    for config in req.runs {
        let start = Instant::now();
        let ranked = query.rank(&config)?;
        let elapsed = start.elapsed().as_nanos() as u64;
        let mut result = json!({
            "elapsed_ns": elapsed, "matched": ranked.matched, "admitted": ranked.admitted,
            "ids": ranked.hits.iter().map(|h| h.id).collect::<Vec<_>>()
        });
        if req.details {
            result["hits"] = json!(ranked.hits);
        }
        results.push(result);
    }
    Ok(json!({"distinct": query.distinct_terms(), "prepare_ns": prepare_ns, "results": results}))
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
        [action, path] if action == "batch" => {
            let index = RankIndex::open(path)?;
            let mut out = io::BufWriter::new(io::stdout().lock());
            for line in io::stdin().lock().lines() {
                let line = line?;
                let response = serde_json::from_str(&line)
                    .map_err(|e| e.to_string())
                    .and_then(|request| execute(&index, request).map_err(str::to_owned))
                    .unwrap_or_else(|message| json!({"error": message}));
                writeln!(out, "{response}")?;
                out.flush()?;
            }
        }
        _ => {
            return Err(
                "usage: rank build DOCUMENTS.jsonl NEW_FILE | rank batch FILE < REQUESTS.jsonl"
                    .into(),
            );
        }
    }
    Ok(())
}
