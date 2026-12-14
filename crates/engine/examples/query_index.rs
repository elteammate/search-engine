//! cargo run -p engine --example query_index -- /hdd/search-engine/query-demo [query.rhai]
use engine::tracing::Tracer;
use engine::{
    index::{builder::DiskIndexWriter, loader},
    query::{
        execute::execute_traced,
        language::evaluate_traced,
        plan::{Catalog, plan_traced},
    },
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let directory = std::path::PathBuf::from(
        args.next()
            .ok_or("usage: query_index NEW_DIRECTORY [QUERY_SCRIPT]")?,
    );
    let script = match args.next() {
        Some(path) => std::fs::read_to_string(path)?,
        None => include_str!("query.rhai").to_owned(),
    };
    // Refuse to overwrite an existing demo directory.
    std::fs::create_dir(engine::publication::destination(&directory)?)?;
    let trace = engine::tracing::RecordingTracer::new();
    let result = run(&directory, &script, &trace);
    trace.record(|| {
        serde_json::json!({
            "event": "runner_finished",
            "error": result.as_ref().err().map(|error| error.to_string()),
        })
    });
    let recording = trace.finish();
    let path = directory.join("trace.json");
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    recording.write_json(file)?;
    println!(
        "Trace: {} (complete: {})",
        path.display(),
        recording.is_complete()
    );
    if !recording.is_complete() {
        return Err("query trace is incomplete".into());
    }
    result
}

fn run(
    directory: &std::path::Path,
    script: &str,
    trace: &engine::tracing::RecordingTracer,
) -> Result<(), Box<dyn std::error::Error>> {
    // The script needs no index or runtime; it only constructs a logical DAG.
    let query = evaluate_traced(script, trace)?;
    monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
        .build()?
        .block_on(async {
            let title_path = directory.join("title.bin");
            let content_path = directory.join("content.bin");
            let mut title = DiskIndexWriter::create(&title_path).await?;
            title
                .append(
                    "rust",
                    [1, 3, 5, 1000].map(|id| engine::core::DocId::new(id).unwrap()),
                )
                .await?;
            title.finish().await?;
            let mut content = DiskIndexWriter::create(&content_path).await?;
            content
                .append(
                    "rust",
                    [2, 3, 9].map(|id| engine::core::DocId::new(id).unwrap()),
                )
                .await?;
            content
                .append(
                    "search",
                    [3, 5, 9, 1000].map(|id| engine::core::DocId::new(id).unwrap()),
                )
                .await?;
            content.finish().await?;

            // Open every field index once, outside query evaluation and execution.
            let title = loader::open(title_path).await?;
            let content = loader::open(content_path).await?;
            let mut catalog = Catalog::new();
            catalog.insert("title", &title);
            catalog.insert("content", &content);
            let plan = plan_traced(&query, &catalog, trace)?;
            print!("{}", plan.explain());
            let mut executor = execute_traced(&plan, trace);
            let mut batch = [None; 16];
            loop {
                let count = executor.next_batch(&mut batch).await?;
                if count == 0 {
                    break;
                }
                for id in &batch[..count] {
                    println!("doc {}", id.unwrap());
                }
            }
            Ok::<_, Box<dyn std::error::Error>>(())
        })
}
