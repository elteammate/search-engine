//! Allocation audit for the warmed resident execution path (not setup or I/O).
use engine::core::DocId;
use engine::{
    index::ii::{InvertedIndex, PostingList, PostingSource},
    query::{
        execute::execute_traced,
        language::evaluate,
        plan::{Catalog, Plan, plan},
    },
    tracing::{NoopTracer, RecordingLevel, RecordingTracer, Tracer},
};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    pin::pin,
    task::{Context, Poll, Waker},
};
thread_local! {static ACTIVE:Cell<bool>=const{Cell::new(false)};static COUNT:Cell<usize>=const{Cell::new(0)};}
struct Audit;
fn allocated() {
    let _ = ACTIVE.try_with(|active| {
        if active.get() {
            let _ = COUNT.try_with(|count| count.set(count.get() + 1));
        }
    });
}
unsafe impl GlobalAlloc for Audit {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        allocated();
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        allocated();
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        allocated();
        unsafe { System.realloc(ptr, layout, size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}
#[global_allocator]
static ALLOCATOR: Audit = Audit;
fn allocations<T: Tracer + 'static>(plan: &Plan<'_>, tracer: &T) -> usize {
    let mut executor = execute_traced(plan, tracer);
    let mut out = [None; 256];
    let read = |executor: &mut engine::query::execute::Executor<'_, T>,
                out: &mut [Option<DocId>]| {
        let Poll::Ready(Ok(n)) =
            pin!(executor.next_batch(out)).poll(&mut Context::from_waker(Waker::noop()))
        else {
            panic!("resident query suspended")
        };
        n
    };
    assert_eq!(read(&mut executor, &mut out), 256); // Initial block load / cursor setup.
    COUNT.set(0);
    ACTIVE.set(true);
    let mut total = 256;
    loop {
        let n = read(&mut executor, &mut out);
        if n == 0 {
            break;
        }
        total += n;
        std::hint::black_box(&out[..n]);
    }
    ACTIVE.set(false);
    assert_eq!(total, 100000);
    COUNT.get()
}
#[test]
fn profile_adds_no_allocations_to_warmed_resident_batches() {
    let docs: Vec<DocId> = (1..100002).map(|id| DocId::new(id).unwrap()).collect();
    let mut index = InvertedIndex::default();
    index.insert(PostingList::new(
        "a".into(),
        PostingSource::DocId(Box::new(docs.as_slice())),
    ));
    let mut catalog = Catalog::new();
    catalog.insert("content", &index);
    let query = evaluate("load(CONTENT,\"a\",NONE).limit(100000)").unwrap();
    let plan = plan(&query, &catalog).unwrap();
    assert_eq!(allocations(&plan, &NoopTracer), 0);
    let trace = RecordingTracer::with_options(RecordingLevel::Profile, 1000);
    assert_eq!(allocations(&plan, &trace), 0);
    assert!(trace.finish().is_complete());
}
