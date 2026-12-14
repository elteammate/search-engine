//! Matching corpus export and direct L0 benchmark for benchmarks/lucene/.
use engine::{
    Document,
    index::{ii::InvertedIndex, loader},
    query::{
        execute::execute,
        language::evaluate,
        plan::{Catalog, plan},
    },
};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, BufRead, BufReader, BufWriter, Write},
    path::Path,
    time::Instant,
};
fn new_file(path: impl AsRef<Path>) -> io::Result<File> {
    File::create_new(engine::publication::destination(path.as_ref())?)
}

fn export(source: &str, output: &str) -> io::Result<()> {
    let mut out = BufWriter::with_capacity(1024 * 1024, new_file(output)?);
    out.write_all(b"L0TOK001")?;
    let mut previous = None;
    let mut n = 0;
    for line in BufReader::new(File::open(source)?).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let doc: Document = serde_json::from_str(&line)?;
        if previous.is_some_and(|id| id >= doc.id) {
            return Err(io::Error::other(
                "source IDs must be strictly ascending for identical limit semantics",
            ));
        }
        previous = Some(doc.id);
        // The shared Lucene interchange format keeps its fixed 64-bit wire field.
        out.write_all(&(doc.id as u64).to_be_bytes())?;
        for text in [&doc.title, &doc.text] {
            // Keep identical to web-ui::playground::disk::build, including Unicode casing.
            let terms: BTreeSet<_> = engine::tokenizer::tokenize(text).collect();
            out.write_all(&(terms.len() as u32).to_be_bytes())?;
            for term in terms {
                let bytes = term.as_bytes();
                if bytes.len() > 32766 {
                    return Err(io::Error::other("term exceeds Lucene's byte limit"));
                }
                out.write_all(&(bytes.len() as u32).to_be_bytes())?;
                out.write_all(bytes)?;
            }
        }
        n += 1;
        if n % 10000 == 0 {
            eprintln!("exported {n} documents");
        }
    }
    out.flush()?;
    eprintln!("export complete: {n}");
    Ok(())
}
// Optional perf FIFO control, outside per-query timing; never used by the engine.
fn profile_phase(command: &str) -> io::Result<()> {
    if let Ok(path) = std::env::var("BENCH_PERF_CONTROL") {
        let mut control = std::fs::OpenOptions::new().write(true).open(path)?;
        writeln!(control, "{command}")?;
        let mut ack = String::new();
        BufReader::new(File::open(
            std::env::var("BENCH_PERF_ACK").map_err(io::Error::other)?,
        )?)
        .read_line(&mut ack)?;
        if ack.trim() != "ack" {
            return Err(io::Error::other("unexpected perf acknowledgement"));
        }
    }
    eprintln!("PROFILE_PHASE {command}");
    Ok(())
}
type SharedFields = Vec<(String, Vec<std::sync::Arc<loader::SharedShard>>)>;
async fn load_shared(directory: &str) -> io::Result<SharedFields> {
    let root = Path::new(directory);
    let manifest: serde_json::Value =
        serde_json::from_reader(File::open(root.join("manifest.json"))?)?;
    if manifest["version"].as_u64() != Some(5)
        || manifest["analyzer"].as_str() != Some(engine::tokenizer::ANALYZER_ID)
    {
        return Err(io::Error::other(
            "benchmark index uses an incompatible tokenizer; rebuild into a new HDD directory",
        ));
    }
    let mut fields = Vec::new();
    for name in ["title", "content"] {
        let n = manifest[format!("{name}_files")]
            .as_u64()
            .ok_or_else(|| io::Error::other("missing shard count"))?;
        let mut shards = Vec::new();
        for shard in 0..n {
            shards.push(loader::open_shared(root.join(format!("{name}-{shard}.bin"))).await?);
        }
        fields.push((name.to_owned(), shards));
    }
    eprintln!(
        "shared full directory: {} terms",
        fields
            .iter()
            .flat_map(|(_, s)| s)
            .map(|s| s.len())
            .sum::<usize>()
    );
    Ok(fields)
}
struct WorkerFiles {
    prefix: String,
    order: String,
    go: String,
}
fn setting(name: &str, worker: Option<&WorkerFiles>) -> Option<String> {
    match worker {
        None => std::env::var(name).ok(),
        Some(w) => Some(match name {
            "BENCH_ORDER" => w.order.clone(),
            "BENCH_READY" => format!("{}.ready", w.prefix),
            "BENCH_GO" => w.go.clone(),
            "BENCH_METRICS" => format!("{}.metrics.json", w.prefix),
            _ => return None,
        }),
    }
}
async fn bench(
    shared: &SharedFields,
    queries: &str,
    warmup: usize,
    rounds: usize,
    worker: Option<&WorkerFiles>,
) -> io::Result<()> {
    let query_text = std::fs::read_to_string(queries)?;
    let mut wanted = std::collections::HashMap::<String, BTreeSet<String>>::new();
    for line in query_text
        .lines()
        .filter(|s| !s.starts_with('#') && !s.is_empty())
    {
        let expr = line
            .split('\t')
            .nth(2)
            .ok_or_else(|| io::Error::other("invalid query"))?;
        for token in expr.split_whitespace() {
            if let Some((field, term)) = token.split_once(':') {
                wanted
                    .entry(field.to_owned())
                    .or_default()
                    .insert(term.to_owned());
            }
        }
    }
    let mut title = InvertedIndex::default();
    let mut content = InvertedIndex::default();
    for (name, shards) in shared {
        let index = if name == "title" {
            &mut title
        } else {
            &mut content
        };
        for shard in shards {
            let bound = shard.bind()?;
            if let Some(terms) = wanted.get(name) {
                for term in terms {
                    if let Some(posting) = bound.get(term)? {
                        if index.insert(engine::Term::new(term), posting).is_some() {
                            return Err(io::Error::other("duplicate term across shards"));
                        }
                    }
                }
            }
        }
    }
    let mut catalog = Catalog::new();
    catalog.insert("title", &title);
    catalog.insert("content", &content);
    let mut cases = Vec::new();
    for line in std::fs::read_to_string(queries)?
        .lines()
        .filter(|s| !s.starts_with('#') && !s.is_empty())
    {
        let parts: Vec<_> = line.split('\t').collect();
        assert_eq!(parts.len(), 3);
        let mut stack = Vec::<String>::new();
        for word in parts[2].split_whitespace() {
            if word == "&" || word == "|" {
                let r = stack.pop().unwrap();
                let l = stack.pop().unwrap();
                stack.push(format!("({l} {word} {r})"));
            } else {
                let (f, t) = word.split_once(':').unwrap();
                stack.push(format!(
                    "load({}, {}, NONE)",
                    f.to_uppercase(),
                    serde_json::to_string(t)?
                ));
            }
        }
        assert_eq!(stack.len(), 1);
        let mut script = stack.pop().unwrap();
        let limit: usize = parts[1].parse().unwrap();
        if limit > 0 {
            script = format!("({script}).limit({limit})");
        }
        cases.push((
            parts[0].to_owned(),
            evaluate(&script).map_err(|e| io::Error::other(e.to_string()))?,
        ));
    }
    let plans: Vec<_> = cases
        .iter()
        .map(|(_, dag)| plan(dag, &catalog).map_err(io::Error::other))
        .collect::<io::Result<_>>()?;
    for p in &plans {
        eprintln!("{}", p.explain());
    }
    let order: Option<Vec<usize>> = setting("BENCH_ORDER", worker)
        .map(|path| {
            std::fs::read_to_string(path)?
                .split_whitespace()
                .map(|s| s.parse::<usize>().map_err(io::Error::other))
                .collect::<io::Result<Vec<_>>>()
        })
        .transpose()?;
    if let Some(order) = &order {
        if order.len() != (warmup + rounds) * plans.len() || order.iter().any(|&i| i >= plans.len())
        {
            return Err(io::Error::other("invalid benchmark schedule"));
        }
    }
    let mut measurement = None;
    let mut samples = vec![Vec::<u128>::new(); plans.len()];
    let mut expected = vec![None; plans.len()];
    // Rotate case order between rounds; no result cache or trace recording.
    for round in 0..warmup + rounds {
        if round == warmup {
            if let Some(ready) = setting("BENCH_READY", worker) {
                new_file(ready)?.write_all(b"ready")?;
                let go = setting("BENCH_GO", worker)
                    .ok_or_else(|| io::Error::other("missing start gate"))?;
                while !Path::new(&go).exists() {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
            profile_phase("enable")?;
            measurement = Some((
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(io::Error::other)?
                    .as_millis(),
                Instant::now(),
            ));
        }
        for j in 0..plans.len() {
            let i = order.as_ref().map_or((j + round) % plans.len(), |order| {
                order[round * plans.len() + j]
            });
            let mut out = [None; 256];
            let start = Instant::now();
            let mut executor = execute(&plans[i]);
            let mut count = 0u64;
            let mut hash = 0u64;
            loop {
                let n = executor.next_batch(&mut out).await?;
                if n == 0 {
                    break;
                }
                for doc in &out[..n] {
                    count += 1;
                    hash = hash
                        .wrapping_mul(31)
                        .wrapping_add(doc.unwrap().get() as u64);
                }
            }
            drop(executor);
            let ns = start.elapsed().as_nanos();
            let digest = (count, hash);
            if let Some(previous) = expected[i] {
                assert_eq!(previous, digest);
            }
            expected[i] = Some(digest);
            std::hint::black_box(digest);
            if round >= warmup {
                samples[i].push(ns);
            }
        }
    }
    let (start_unix_ms, started) =
        measurement.ok_or_else(|| io::Error::other("no measured rounds"))?;
    let elapsed_ns = started.elapsed().as_nanos();
    if let Some(path) = setting("BENCH_METRICS", worker) {
        serde_json::to_writer(
            new_file(path)?,
            &serde_json::json!({
                "start_unix_ms": start_unix_ms, "elapsed_ns": elapsed_ns,
                "requests": rounds * plans.len()
            }),
        )?;
    }
    profile_phase("disable")?;
    let mut output: Box<dyn Write> = match worker {
        Some(w) => Box::new(BufWriter::new(new_file(format!("{}.jsonl", w.prefix))?)),
        None => Box::new(io::stdout().lock()),
    };
    for (i, (name, _)) in cases.iter().enumerate() {
        let (count, hash) = expected[i].unwrap();
        let mut sorted = samples[i].clone();
        sorted.sort();
        writeln!(
            output,
            "{}",
            serde_json::json!({"engine":"l0","name":name,"count":count,"hash":hash.to_string(),"median_ns":sorted[sorted.len()/2],"p95_ns":sorted[(sorted.len()-1)*95/100],"samples_ns":samples[i],"warmup":warmup,"rounds":rounds,"batch":256})
        )?;
    }
    output.flush()?;
    Ok(())
}
fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("export") => export(&args[2], &args[3]),
        Some("bench") => monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
            .build()?
            .block_on(async {
                let shared = load_shared(&args[2]).await?;
                bench(
                    &shared,
                    &args[3],
                    args.get(4).and_then(|s| s.parse().ok()).unwrap_or(100),
                    args.get(5).and_then(|s| s.parse().ok()).unwrap_or(100),
                    None,
                )
                .await
            }),
        Some("threads") => {
            let shared = monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
                .build()?
                .block_on(load_shared(&args[2]))?;
            let cpus: Vec<usize> = args[6]
                .split(',')
                .map(|s| s.parse().map_err(io::Error::other))
                .collect::<io::Result<_>>()?;
            let warmup = args[4].parse().map_err(io::Error::other)?;
            let rounds = args[5].parse().map_err(io::Error::other)?;
            let mut workers = Vec::new();
            for (id, cpu) in cpus.into_iter().enumerate() {
                let shared = shared.clone();
                let queries = args[3].clone();
                let files = WorkerFiles {
                    prefix: format!("{}-w{id}", args[7]),
                    order: format!("{}/order-{id}.txt", args[8]),
                    go: args[9].clone(),
                };
                workers.push(std::thread::spawn(move || {
                    let result = std::panic::catch_unwind(|| -> io::Result<()> {
                        pin_cpu(cpu)?;
                        monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
                            .build()?
                            .block_on(bench(&shared, &queries, warmup, rounds, Some(&files)))
                    });
                    if !matches!(result, Ok(Ok(()))) {
                        eprintln!("benchmark worker {id} failed: {result:?}");
                        std::process::exit(1);
                    }
                }));
            }
            for worker in workers {
                worker
                    .join()
                    .map_err(|_| io::Error::other("worker panicked"))?;
            }
            Ok(())
        }
        _ => Err(io::Error::other(
            "usage: lucene_bench export SOURCE OUTPUT | bench INDEX QUERIES [WARMUP ROUNDS]",
        )),
    }
}

// Linux-only benchmark affinity. No production execution code uses this FFI.
fn pin_cpu(cpu: usize) -> io::Result<()> {
    unsafe extern "C" {
        fn sched_setaffinity(pid: i32, size: usize, mask: *const usize) -> i32;
    }
    let mut mask = [0usize; 1024 / usize::BITS as usize];
    if cpu >= 1024 {
        return Err(io::Error::other("CPU exceeds affinity mask"));
    }
    mask[cpu / usize::BITS as usize] |= 1 << (cpu % usize::BITS as usize);
    // pid 0 selects the calling thread; mask is a fully initialized cpu_set_t.
    if unsafe { sched_setaffinity(0, std::mem::size_of_val(&mask), mask.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
