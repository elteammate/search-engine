//! Resident-posting benchmark: cargo run --release -p engine --example execution_bench
//! Excludes parsing/planning, I/O, result materialization, and trace export.
use engine::{
    index::ii::{InvertedIndex, PostingList, PostingSource},
    query::{
        execute::execute_traced,
        language::evaluate,
        plan::{Catalog, plan},
    },
    tracing::{NoopTracer, RecordingLevel, RecordingTracer, Tracer},
};
use std::{
    hint::black_box,
    pin::pin,
    task::{Context, Poll, Waker},
    time::Instant,
};
fn measure<T: Tracer + 'static>(
    plan: &engine::query::plan::Plan<'_>,
    make: impl Fn() -> T,
) -> (f64, u64) {
    let mut samples = vec![];
    let mut checksum = 0;
    for _ in 0..9 {
        let tracer = make();
        let start = Instant::now();
        let mut executor = execute_traced(plan, &tracer);
        let mut out = [None; 256];
        let mut sum = 0u64;
        loop {
            let n = {
                // Resident operators may now yield cooperatively during long
                // rejection runs. Resume the same request until it completes.
                let mut future = pin!(executor.next_batch(&mut out));
                loop {
                    if let Poll::Ready(result) = future
                        .as_mut()
                        .poll(&mut Context::from_waker(Waker::noop()))
                    {
                        break result.expect("resident query failed");
                    }
                }
            };
            if n == 0 {
                break;
            }
            for value in &out[..n] {
                sum = sum.wrapping_add(black_box(value.unwrap().get() as u64));
            }
        }
        drop(executor);
        samples.push(start.elapsed().as_secs_f64() * 1000.);
        checksum = black_box(sum);
    }
    samples.sort_by(f64::total_cmp);
    (samples[4], checksum)
}
fn main() {
    let n = std::env::args()
        .nth(1)
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(200_000);
    let a: Vec<_> = (1..=n)
        .map(|id| engine::core::DocId::new(id.try_into().unwrap()).unwrap())
        .collect();
    let b: Vec<_> = (1..=n)
        .step_by(2)
        .map(|id| engine::core::DocId::new(id.try_into().unwrap()).unwrap())
        .collect();
    let mut index = InvertedIndex::default();
    for (key, docs) in [("a", a.as_slice()), ("b", b.as_slice())] {
        index.insert(PostingList::new(
            engine::Term::new(key),
            PostingSource::DocId(Box::new(docs)),
        ));
    }
    let mut catalog = Catalog::new();
    catalog.insert("content", &index);
    for (name, script) in [
        ("load", "load(CONTENT,\"a\",NONE)"),
        ("limit", "load(CONTENT,\"a\",NONE).limit(100000)"),
        ("and", "load(CONTENT,\"a\",NONE) & load(CONTENT,\"b\",NONE)"),
        ("or", "load(CONTENT,\"a\",NONE) | load(CONTENT,\"b\",NONE)"),
    ] {
        let dag = evaluate(script).unwrap();
        let plan = plan(&dag, &catalog).unwrap();
        let plain = measure(&plan, || NoopTracer);
        let profile = measure(&plan, || {
            RecordingTracer::with_options(RecordingLevel::Profile, usize::MAX)
        });
        assert_eq!(plain.1, profile.1);
        println!(
            "{name}: noop={:.3}ms profile={:.3}ms checksum={}",
            plain.0, profile.0, plain.1
        );
        if n <= 2000 {
            let trace = measure(&plan, || {
                RecordingTracer::with_options(RecordingLevel::Trace, usize::MAX)
            });
            let full = measure(&plan, || {
                RecordingTracer::with_options(RecordingLevel::Full, usize::MAX)
            });
            assert_eq!(plain.1, trace.1);
            assert_eq!(plain.1, full.1);
            println!("  trace={:.3}ms full={:.3}ms", trace.0, full.0);
        }
    }
}
