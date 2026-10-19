//! Instantiate a physical plan, then pull batches on the source's runtime.
use super::{
    plan::{Plan, PlanOperation},
    trace::{
        BatchInput, BatchOutput, Completion, ExecutionEvent, Outcome, PlanSnapshot, Request,
        RequestGuard, RequestReturnedEvent, TRACE_VERSION, TracedCursor,
    },
};
use crate::{
    core::DocId,
    index::{
        block::PostingBlockHandle,
        cursor::{BlockCursor, Cursor, CursorExt},
        operators::{BatchedAnd, BatchedOr, Limit},
    },
    tracing::{NoopTracer, Tracer},
};
use std::{future::poll_fn, io, pin::Pin};

type DocCursor<'index> = Pin<Box<dyn Cursor<D = DocId> + 'index>>;

/// One independent execution. It exposes reads only: a root limit is an output
/// cap and cannot be bypassed by seeking. Drop a Pending future to abandon that
/// request; the cursor retains its work and a subsequent read resumes it.
pub struct Executor<'index, T: Tracer = NoopTracer> {
    cursor: DocCursor<'index>,
    trace: T,
    next_request: u64,
    exhausted: bool,
    failed: bool,
}
impl<T: Tracer> Executor<'_, T> {
    /// Only the returned prefix is written. A short batch can leave a read
    /// pending; resume reading. On an error, discard the batch.
    pub async fn next_batch(&mut self, out: &mut [Option<DocId>]) -> io::Result<usize> {
        if !self.trace.enabled() {
            return self.cursor.next_n(out).await;
        }
        let full = self.trace.buffers_enabled();
        let mut request = RequestGuard::new(&self.trace, self.next_request, || {
            BatchInput::new(out, full)
        });
        self.next_request += 1;
        let result = poll_fn(|cx| {
            request.begin_poll();
            let result = self.cursor.as_mut().poll_next_n(cx, out);
            request.trace.record(|| RequestReturnedEvent {
                event: "request_returned",
                request: request.id,
                poll: request.poll,
                outcome: BatchOutput::new(&result, out, full),
            });
            result
        })
        .await;
        self.exhausted |= matches!(result, Ok(0)) && !out.is_empty();
        self.failed |= result.is_err();
        request.finish();
        result
    }
    pub async fn next(&mut self) -> io::Result<Option<DocId>> {
        if !self.trace.enabled() {
            return self.cursor.next().await;
        }
        let mut request = RequestGuard::new(&self.trace, self.next_request, || Request::Next);
        self.next_request += 1;
        let result = poll_fn(|cx| {
            request.begin_poll();
            let result = self.cursor.as_mut().poll_next(cx);
            request.trace.record(|| ExecutionEvent::RequestReturned {
                request: request.id,
                poll: request.poll,
                outcome: Outcome::Next {
                    completion: Completion::from_poll(&result, |doc| *doc),
                },
            });
            result
        })
        .await;
        self.exhausted |= matches!(result, Ok(None));
        self.failed |= result.is_err();
        request.finish();
        result
    }
}
impl<T: Tracer> Drop for Executor<'_, T> {
    fn drop(&mut self) {
        self.trace.record(|| ExecutionEvent::ExecutionDropped {
            exhaustion_observed: self.exhausted,
            error_observed: self.failed,
            unwinding: std::thread::panicking(),
        });
    }
}

/// Construct cursors without polling them, on the runtime owning the sources.
pub fn execute<'index>(plan: &Plan<'index>) -> Executor<'index> {
    execute_traced(plan, &NoopTracer)
}
/// Record the full cursor protocol. Separate execution contexts disambiguate
/// identical cursor IDs when several runs share a recording sink.
pub fn execute_traced<'index, T: Tracer + 'static>(
    plan: &Plan<'index>,
    tracer: &T,
) -> Executor<'index, T> {
    let trace = tracer.span("execute");
    trace.record(|| ExecutionEvent::ExecutionStarted {
        version: TRACE_VERSION,
        engine_version: env!("CARGO_PKG_VERSION").into(),
        plan: PlanSnapshot::from_plan(plan),
    });
    let cursor = instantiate(plan, plan.root, &trace, &mut 0, None, "root");
    Executor {
        cursor,
        trace,
        next_request: 0,
        exhausted: false,
        failed: false,
    }
}
fn instantiate<'index, T: Tracer + 'static>(
    plan: &Plan<'index>,
    node: usize,
    trace: &T,
    next_id: &mut u64,
    parent: Option<u64>,
    edge: &'static str,
) -> DocCursor<'index> {
    let id = *next_id;
    *next_id += 1;
    let trace = trace.span("cursor");
    trace.record(|| ExecutionEvent::CursorCreated {
        cursor: id,
        physical: node,
        parent,
        edge: edge.into(),
    });
    let cursor: DocCursor<'index> = match &plan.nodes[node].operation {
        PlanOperation::Empty => Box::pin(BlockCursor::new(PostingBlockHandle::into_iter(Vec::<
            DocId,
        >::new(
        )))),
        PlanOperation::Load { source, .. } => source.cursor(),
        PlanOperation::And { lhs, rhs, strategy } => Box::pin(BatchedAnd::with_strategy(
            instantiate(plan, *lhs, &trace, next_id, Some(id), "lhs"),
            instantiate(plan, *rhs, &trace, next_id, Some(id), "rhs"),
            *strategy,
        )),
        PlanOperation::Or { lhs, rhs } => Box::pin(BatchedOr::new(
            instantiate(plan, *lhs, &trace, next_id, Some(id), "lhs"),
            instantiate(plan, *rhs, &trace, next_id, Some(id), "rhs"),
        )),
        PlanOperation::Limit { input, count } => Box::pin(Limit::new(
            instantiate(plan, *input, &trace, next_id, Some(id), "input"),
            *count,
        )),
    };
    if trace.enabled() {
        Box::pin(TracedCursor::new(cursor, trace, id))
    } else {
        cursor
    }
}
