//! Versioned, structured query tracing at the cursor protocol boundary.
//!
//! A recording contains the plan, physical cursor instances/edges, every poll's
//! request and response, wake callbacks, caller request lifetimes and teardown.
//! Leaf replies are the external inputs for replay without the original index.
//! This describes query execution, not storage internals or kernel scheduling.
//! Debug-only sinks cannot reconstruct execution; use `RecordingTracer` or a
//! tracer implementing structured `record`. An incomplete recording is not a
//! replayable session. Schema changes require incrementing TRACE_VERSION.

mod cursor;
pub(crate) use cursor::TracedCursor;

use super::{
    QueryDag,
    plan::{Plan, PlanOperation},
};
use crate::core::DocId;
use crate::{
    index::{block::AdvanceDoc, operators::AndStrategy},
    tracing::Tracer,
};
use serde::{Deserialize, Serialize};
use std::{io, task::Poll};

pub const TRACE_VERSION: u32 = 2;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlanSnapshot {
    pub root: usize,
    pub nodes: Vec<NodeSnapshot>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NodeSnapshot {
    pub operation: OperationSnapshot,
    pub estimated_docs: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "operator", rename_all = "snake_case")]
pub enum OperationSnapshot {
    Empty,
    Load {
        field: String,
        term: crate::Term,
    },
    And {
        lhs: usize,
        rhs: usize,
        strategy: AndStrategy,
    },
    AndNot {
        lhs: usize,
        rhs: usize,
    },
    Or {
        lhs: usize,
        rhs: usize,
    },
    Limit {
        input: usize,
        count: usize,
    },
}

impl OperationSnapshot {
    pub(crate) fn from_operation(op: &PlanOperation<'_>) -> Self {
        match op {
            PlanOperation::Empty => Self::Empty,
            PlanOperation::Load { field, term, .. } => Self::Load {
                field: field.as_str().into(),
                term: term.clone(),
            },
            PlanOperation::And { lhs, rhs, strategy } => Self::And {
                lhs: *lhs,
                rhs: *rhs,
                strategy: *strategy,
            },
            PlanOperation::AndNot { lhs, rhs } => Self::AndNot {
                lhs: *lhs,
                rhs: *rhs,
            },
            PlanOperation::Or { lhs, rhs } => Self::Or {
                lhs: *lhs,
                rhs: *rhs,
            },
            PlanOperation::Limit { input, count } => Self::Limit {
                input: *input,
                count: *count,
            },
        }
    }
}

impl PlanSnapshot {
    pub fn from_plan(plan: &Plan<'_>) -> Self {
        Self {
            root: plan.root(),
            nodes: plan
                .nodes()
                .iter()
                .map(|node| NodeSnapshot {
                    operation: OperationSnapshot::from_operation(&node.operation),
                    estimated_docs: node.estimated_docs,
                })
                .collect(),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum PlannerEvent {
    PlanningStarted {
        version: u32,
        query: QueryDag,
        max_cursors: usize,
    },
    QueryNormalized {
        query: QueryDag,
    },
    Resolved {
        logical: usize,
        field: String,
        term: crate::Term,
        found: bool,
        docs: u64,
        blocks: u64,
    },
    Reused {
        logical: usize,
        physical: usize,
    },
    Simplified {
        logical: usize,
        physical: usize,
        reason: String,
    },
    Planned {
        logical: usize,
        physical: usize,
        node: NodeSnapshot,
    },
    PlanningFinished {
        plan: PlanSnapshot,
    },
    PlanningFailed {
        message: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum Request {
    Next,
    Peek,
    Advance {
        target: DocId,
    },
    NextBatch {
        before: Vec<Option<DocId>>,
    },
    AdvanceBatch {
        targets: Vec<DocId>,
        before: Vec<Option<AdvanceSnapshot>>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "result", content = "doc", rename_all = "snake_case")]
pub enum AdvanceSnapshot {
    Found(DocId),
    NotFound(DocId),
    End,
}

impl From<&AdvanceDoc<DocId>> for AdvanceSnapshot {
    fn from(result: &AdvanceDoc<DocId>) -> Self {
        match result {
            AdvanceDoc::Found(doc) => Self::Found(*doc),
            AdvanceDoc::NotFound(doc) => Self::NotFound(*doc),
            AdvanceDoc::End => Self::End,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ErrorSnapshot {
    pub kind: String,
    pub raw_os_error: Option<i32>,
    pub message: String,
}

impl From<&io::Error> for ErrorSnapshot {
    fn from(error: &io::Error) -> Self {
        Self {
            kind: format!("{:?}", error.kind()),
            raw_os_error: error.raw_os_error(),
            message: error.to_string(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", content = "value", rename_all = "snake_case")]
pub enum Completion<T> {
    Pending,
    Ready(T),
    Error(ErrorSnapshot),
}

impl<T> Completion<T> {
    pub(crate) fn from_poll<U>(poll: &Poll<io::Result<U>>, convert: impl FnOnce(&U) -> T) -> Self {
        match poll {
            Poll::Pending => Self::Pending,
            Poll::Ready(Ok(value)) => Self::Ready(convert(value)),
            Poll::Ready(Err(error)) => Self::Error(error.into()),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum Outcome {
    Peek {
        completion: Completion<Option<DocId>>,
    },
    Next {
        completion: Completion<Option<DocId>>,
    },
    Advance {
        completion: Completion<AdvanceSnapshot>,
    },
    NextBatch {
        completion: Completion<usize>,
        after: Vec<Option<DocId>>,
    },
    AdvanceBatch {
        completion: Completion<usize>,
        after: Vec<Option<AdvanceSnapshot>>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ExecutionEvent {
    ExecutionStarted {
        version: u32,
        engine_version: String,
        plan: PlanSnapshot,
    },
    CursorCreated {
        cursor: u64,
        physical: usize,
        parent: Option<u64>,
        edge: String,
    },
    CursorPoll {
        cursor: u64,
        poll: u64,
        request: Request,
    },
    CursorReturned {
        cursor: u64,
        poll: u64,
        outcome: Outcome,
    },
    Wake {
        cursor: u64,
        poll: u64,
        by_ref: bool,
    },
    CursorDropped {
        cursor: u64,
        last_poll_pending: bool,
        unwinding: bool,
    },
    RequestStarted {
        request: u64,
        input: Request,
    },
    RequestPoll {
        request: u64,
        poll: u64,
    },
    RequestReturned {
        request: u64,
        poll: u64,
        outcome: Outcome,
    },
    RequestFinished {
        request: u64,
    },
    RequestAbandoned {
        request: u64,
        unwinding: bool,
    },
    ExecutionDropped {
        exhaustion_observed: bool,
        error_observed: bool,
        unwinding: bool,
    },
}

// Borrowed batch payloads serialize directly into the sink, with no temporary
// Vec clone. Their wire format matches the owned replay types above.
#[derive(Debug, Serialize)]
pub(crate) struct Omitted {
    buffer_len: usize,
    payload_omitted: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct BatchInput<'a> {
    operation: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    before: Option<&'a [Option<DocId>]>,
    #[serde(flatten)]
    omitted: Option<Omitted>,
}

impl<'a> BatchInput<'a> {
    pub fn new(out: &'a [Option<DocId>], full: bool) -> Self {
        Self {
            operation: "next_batch",
            before: full.then_some(out),
            omitted: (!full).then_some(Omitted {
                buffer_len: out.len(),
                payload_omitted: true,
            }),
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct BatchOutput<'a> {
    operation: &'static str,
    completion: Completion<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<&'a [Option<DocId>]>,
    #[serde(flatten)]
    omitted: Option<Omitted>,
}

impl<'a> BatchOutput<'a> {
    pub fn new(result: &Poll<io::Result<usize>>, out: &'a [Option<DocId>], full: bool) -> Self {
        Self {
            operation: "next_batch",
            completion: Completion::from_poll(result, |n| *n),
            after: full.then_some(out),
            omitted: (!full).then_some(Omitted {
                buffer_len: out.len(),
                payload_omitted: true,
            }),
        }
    }
}

pub(crate) struct AdvanceBuffer<'a>(&'a [Option<AdvanceDoc<DocId>>]);

impl std::fmt::Debug for AdvanceBuffer<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|v| v.as_ref().map(AdvanceSnapshot::from)))
            .finish()
    }
}

impl Serialize for AdvanceBuffer<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().map(|v| v.as_ref().map(AdvanceSnapshot::from)))
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct AdvanceInput<'a> {
    operation: &'static str,
    targets: &'a [DocId],
    #[serde(skip_serializing_if = "Option::is_none")]
    before: Option<AdvanceBuffer<'a>>,
    #[serde(flatten)]
    omitted: Option<Omitted>,
}

impl<'a> AdvanceInput<'a> {
    pub fn new(targets: &'a [DocId], out: &'a [Option<AdvanceDoc<DocId>>], full: bool) -> Self {
        Self {
            operation: "advance_batch",
            targets,
            before: full.then_some(AdvanceBuffer(out)),
            omitted: (!full).then_some(Omitted {
                buffer_len: out.len(),
                payload_omitted: true,
            }),
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct AdvanceOutput<'a> {
    operation: &'static str,
    completion: Completion<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<AdvanceBuffer<'a>>,
    #[serde(flatten)]
    omitted: Option<Omitted>,
}

impl<'a> AdvanceOutput<'a> {
    pub fn new(
        result: &Poll<io::Result<usize>>,
        out: &'a [Option<AdvanceDoc<DocId>>],
        full: bool,
    ) -> Self {
        Self {
            operation: "advance_batch",
            completion: Completion::from_poll(result, |n| *n),
            after: full.then_some(AdvanceBuffer(out)),
            omitted: (!full).then_some(Omitted {
                buffer_len: out.len(),
                payload_omitted: true,
            }),
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct CursorPollEvent<R> {
    pub event: &'static str,
    pub cursor: u64,
    pub poll: u64,
    pub request: R,
}

#[derive(Debug, Serialize)]
pub(crate) struct CursorReturnedEvent<O> {
    pub event: &'static str,
    pub cursor: u64,
    pub poll: u64,
    pub outcome: O,
}

#[derive(Debug, Serialize)]
struct RequestStartedEvent<R> {
    event: &'static str,
    request: u64,
    input: R,
}

#[derive(Debug, Serialize)]
pub(crate) struct RequestReturnedEvent<O> {
    pub event: &'static str,
    pub request: u64,
    pub poll: u64,
    pub outcome: O,
}

/// Lives inside the caller's future. Dropping a Pending future abandons the
/// request, not the cursor's pending operation; a new request can resume it.
pub(crate) struct RequestGuard<T: Tracer> {
    pub trace: T,
    pub id: u64,
    pub poll: u64,
    finished: bool,
}

impl<T: Tracer> RequestGuard<T> {
    pub fn new<R: std::fmt::Debug + Serialize>(
        trace: &T,
        id: u64,
        input: impl FnOnce() -> R,
    ) -> Self {
        let trace = trace.span("request");
        trace.record(|| RequestStartedEvent {
            event: "request_started",
            request: id,
            input: input(),
        });
        Self {
            trace,
            id,
            poll: 0,
            finished: false,
        }
    }

    pub fn begin_poll(&mut self) {
        self.poll += 1;
        self.trace.record(|| ExecutionEvent::RequestPoll {
            request: self.id,
            poll: self.poll,
        });
    }

    pub fn finish(&mut self) {
        self.finished = true;
        self.trace
            .record(|| ExecutionEvent::RequestFinished { request: self.id });
    }
}

impl<T: Tracer> Drop for RequestGuard<T> {
    fn drop(&mut self) {
        if !self.finished {
            self.trace.record(|| ExecutionEvent::RequestAbandoned {
                request: self.id,
                unwinding: std::thread::panicking(),
            });
        }
    }
}

#[cfg(test)]
const fn d(value: u64) -> crate::core::DocId {
    assert!(value <= u32::MAX as u64);
    crate::core::DocId::new(value as u32).unwrap()
}

#[cfg(test)]
mod batch_wire_tests {
    use super::*;
    #[test]
    fn borrowed_batches_preserve_full_wire_format_and_omit_trace_buffers() {
        let out = [Some(d(1)), Some(d(u32::MAX as u64)), None];
        assert_eq!(
            serde_json::to_value(BatchInput::new(&out, true)).unwrap(),
            serde_json::to_value(Request::NextBatch {
                before: out.to_vec()
            })
            .unwrap()
        );
        let poll = Poll::Ready(Ok(2));
        assert_eq!(
            serde_json::to_value(BatchOutput::new(&poll, &out, true)).unwrap(),
            serde_json::to_value(Outcome::NextBatch {
                completion: Completion::Ready(2),
                after: out.to_vec()
            })
            .unwrap()
        );
        let light = serde_json::to_value(BatchOutput::new(&poll, &out, false)).unwrap();
        assert!(light.get("after").is_none());
        assert_eq!(light["buffer_len"], 3);
        assert_eq!(light["payload_omitted"], true);
        let advances = [
            Some(AdvanceDoc::Found(d(u32::MAX as u64))),
            Some(AdvanceDoc::NotFound(d(5))),
            Some(AdvanceDoc::End),
            None,
        ];
        let snapshot: Vec<_> = advances
            .iter()
            .map(|v| v.as_ref().map(AdvanceSnapshot::from))
            .collect();
        assert_eq!(
            serde_json::to_value(AdvanceInput::new(&const { [d(1), d(2)] }, &advances, true))
                .unwrap(),
            serde_json::to_value(Request::AdvanceBatch {
                targets: vec![d(1), d(2)],
                before: snapshot.clone()
            })
            .unwrap()
        );
        assert_eq!(
            serde_json::to_value(AdvanceOutput::new(&poll, &advances, true)).unwrap(),
            serde_json::to_value(Outcome::AdvanceBatch {
                completion: Completion::Ready(2),
                after: snapshot
            })
            .unwrap()
        );
        assert!(
            serde_json::to_value(AdvanceOutput::new(&poll, &advances, false))
                .unwrap()
                .get("after")
                .is_none()
        );
    }
}
