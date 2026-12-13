//! Offline article sidecar builder, consistency checks and JSONL interface.
use engine::article::{
    ARTICLE_FEATURES, ArticleIndex, ArticleModel, BuildOptions, QUORUM_FEATURES, SearchRequest,
    build,
};
use serde_json::json;
use std::{
    env,
    io::{self, BufRead, Write},
    path::Path,
    time::Instant,
};

const HELP: &str = "\
article build V5_INDEX SNAPSHOT [--workers 2] [--run-mib 192] [--pilot 0]
              [--budget-gib 160] [--reserve-gib 64] [--runs-only]
              [--stop-after N] [--stop-segments N]
article check SNAPSHOT [--deep] [--samples N]
article build-blocks SNAPSHOT NEW_FILE
article check-blocks SNAPSHOT FILE
article search SNAPSHOT [--model DIR]  # one JSON request per line
article predict DIR           # raw model margins for numeric rows
article schema                # ordered numeric feature names
article analyze               # one JSON string per line, emits actual word tokens
article pool SNAPSHOT         # JSON lines of {request, probe_ids}
article coords SNAPSHOT DOCUMENT_ID WORD
article documents SNAPSHOT    # one original document ID per line";

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.into())
}

fn driver() -> io::Result<()> {
    let mut args = env::args().skip(1);
    let action = args.next().ok_or_else(|| bad(HELP))?;
    let mut value = || args.next().ok_or_else(|| bad(HELP));
    if action == "--help" || action == "-h" {
        println!("{HELP}");
        return Ok(());
    }
    if action == "schema" {
        println!(
            "{}",
            json!({"article":&ARTICLE_FEATURES[..],"quorum":QUORUM_FEATURES})
        );
        return Ok(());
    }
    if action == "analyze" {
        let mut out = io::BufWriter::new(io::stdout().lock());
        for line in io::stdin().lock().lines() {
            let text: String = serde_json::from_str(&line?)?;
            if text.len() > 2048 {
                return Err(bad("text exceeds 2048 bytes"));
            }
            let tokens: Vec<_> = engine::tokenizer::tokenize(&text).collect();
            serde_json::to_writer(&mut out, &tokens)?;
            writeln!(out)?;
        }
        return out.flush();
    }
    let path = value()?;
    let mut args = args.peekable();
    macro_rules! number {
        () => {
            args.next()
                .ok_or_else(|| bad(HELP))?
                .parse()
                .map_err(|_| bad("expected unsigned integer"))?
        };
    }
    match action.as_str() {
        "build" => {
            let dest = args.next().ok_or_else(|| bad(HELP))?;
            let mut opts = BuildOptions::default();
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--workers" => opts.workers = number!(),
                    "--run-mib" => opts.run_mib = number!(),
                    "--pilot" => opts.sample_per_decile = number!(),
                    "--stop-after" => opts.stop_after = Some(number!()),
                    "--stop-segments" => opts.stop_segments = Some(number!()),
                    "--runs-only" => opts.runs_only = true,
                    "--budget-gib" => opts.budget_gib = number!(),
                    "--reserve-gib" => opts.reserve_gib = number!(),
                    _ => return Err(bad(HELP)),
                }
            }
            let report = build(Path::new(&path), Path::new(&dest), &opts)?;
            println!("{}", json!(report));
        }
        "build-blocks" | "check-blocks" => {
            let file = args.next().ok_or_else(|| bad(HELP))?;
            if args.next().is_some() {
                return Err(bad(HELP));
            }
            let t = Instant::now();
            let mut idx = ArticleIndex::open(Path::new(&path))?;
            let opened = t.elapsed().as_secs_f64();
            let info = if action == "build-blocks" {
                idx.build_blocks(Path::new(&file))?
            } else {
                idx.enable_blocks(Path::new(&file))?
            };
            println!(
                "{}",
                json!({"info":info, "open_seconds":opened,
                                 "blocks_seconds":t.elapsed().as_secs_f64()-opened})
            );
        }
        "check" => {
            let mut samples = 0;
            let mut deep = false;
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--samples" => samples = number!(),
                    "--deep" => deep = true,
                    _ => return Err(bad(HELP)),
                }
            }
            let t = Instant::now();
            let idx = ArticleIndex::open(Path::new(&path))?;
            let opened = t.elapsed().as_secs_f64();
            let checks = idx.audit(samples)?;
            if deep {
                idx.verify_all()?;
            }
            println!(
                "{}",
                json!({"info":idx.info(),"deep":deep,"coordinates_checked":checks,
                "open_seconds":opened,"total_seconds":t.elapsed().as_secs_f64()})
            );
        }
        "coords" => {
            let id = number!();
            let term = args.next().ok_or_else(|| bad(HELP))?;
            if args.next().is_some() {
                return Err(bad(HELP));
            }
            let idx = ArticleIndex::open(Path::new(&path))?;
            let page = idx.page(id)?;
            println!(
                "{}",
                json!({"page":page,"edited_on":page.edited_on(),"term":term,"coordinates":idx.coordinates(id,&term)?})
            );
        }
        "pool" if args.peek().is_none() => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct PoolRequest {
                request: SearchRequest,
                #[serde(default)]
                probe_ids: Vec<u32>,
            }
            let idx = ArticleIndex::open(Path::new(&path))?;
            let mut out = io::BufWriter::new(io::stdout().lock());
            for (i, line) in io::stdin().lock().lines().enumerate() {
                let input: PoolRequest = serde_json::from_str(&line?)
                    .map_err(|e| bad(format!("pool request {}: {e}", i + 1)))?;
                let result = idx.candidate_pool(&input.request, &input.probe_ids)?;
                serde_json::to_writer(&mut out, &result)?;
                writeln!(out)?;
                out.flush()?;
            }
        }
        "predict" if args.peek().is_none() => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Prediction {
                query_features: Vec<f32>,
                candidates: Vec<Vec<f32>>,
            }
            let model = ArticleModel::open(Path::new(&path))?;
            let mut out = io::BufWriter::new(io::stdout().lock());
            for line in io::stdin().lock().lines() {
                let data: Prediction = serde_json::from_str(&line?)?;
                let scores = data
                    .candidates
                    .iter()
                    .map(|f| model.margin(f))
                    .collect::<io::Result<Vec<_>>>()?;
                writeln!(
                    out,
                    "{}",
                    json!({"margins":scores,"gate":model.gate(&data.query_features)?})
                )?;
            }
            out.flush()?;
        }
        "search" => {
            let model = match args.next().as_deref() {
                Some("--model") => Some(ArticleModel::open(Path::new(
                    &args.next().ok_or_else(|| bad(HELP))?,
                ))?),
                None => None,
                _ => return Err(bad(HELP)),
            };
            if args.next().is_some() {
                return Err(bad(HELP));
            }
            let idx = ArticleIndex::open(Path::new(&path))?;
            let mut out = io::BufWriter::new(io::stdout().lock());
            for (i, line) in io::stdin().lock().lines().enumerate() {
                let request = serde_json::from_str(&line?)
                    .map_err(|e| bad(format!("request {}: {e}", i + 1)))?;
                let result = idx.rank(&request, model.as_ref())?;
                serde_json::to_writer(&mut out, &result)?;
                writeln!(out)?;
                out.flush()?;
            }
        }
        "documents" if args.peek().is_none() => {
            let idx = ArticleIndex::open(Path::new(&path))?;
            let mut out = io::BufWriter::new(io::stdout().lock());
            for line in io::stdin().lock().lines() {
                let id = line?
                    .parse()
                    .map_err(|_| bad("expected an original document ID"))?;
                let doc = idx.document(id)?;
                serde_json::to_writer(&mut out, &doc)?;
                writeln!(out)?;
            }
            out.flush()?;
        }
        _ => return Err(bad(HELP)),
    }
    Ok(())
}

fn main() {
    if let Err(e) = driver() {
        eprintln!("article: {e}");
        std::process::exit(1);
    }
}
