use super::{
    AdvanceInput, AdvanceOutput, AdvanceSnapshot, BatchInput, BatchOutput, Completion,
    CursorPollEvent, CursorReturnedEvent, ExecutionEvent, Outcome, Request,
};
use crate::core::DocId;
use crate::{
    index::{block::AdvanceDoc, cursor::Cursor},
    tracing::Tracer,
};
use std::{
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
};

pub(crate) struct TracedCursor<'a, T: Tracer> {
    inner: Pin<Box<dyn Cursor<D = DocId> + 'a>>,
    trace: T,
    id: u64,
    poll: u64,
    pending: bool,
}

// Neither the context nor bookkeeping is structurally pinned. The child stays
// pinned behind its owned handle.
impl<T: Tracer> Unpin for TracedCursor<'_, T> {}
impl<'a, T: Tracer + 'static> TracedCursor<'a, T> {
    pub fn new(inner: Pin<Box<dyn Cursor<D = DocId> + 'a>>, trace: T, id: u64) -> Self {
        Self {
            inner,
            trace,
            id,
            poll: 0,
            pending: false,
        }
    }

    fn begin<R: std::fmt::Debug + serde::Serialize>(
        &mut self,
        cx: &Context<'_>,
        request: impl FnOnce() -> R,
    ) -> Waker {
        self.poll += 1;
        self.trace.record(|| CursorPollEvent {
            event: "cursor_poll",
            cursor: self.id,
            poll: self.poll,
            request: request(),
        });
        Waker::from(Arc::new(ObservedWake {
            inner: cx.waker().clone(),
            trace: self.trace.fork(),
            cursor: self.id,
            poll: self.poll,
        }))
    }

    fn returned<O: std::fmt::Debug + serde::Serialize>(
        &mut self,
        pending: bool,
        outcome: impl FnOnce() -> O,
    ) {
        self.pending = pending;
        self.trace.record(|| CursorReturnedEvent {
            event: "cursor_returned",
            cursor: self.id,
            poll: self.poll,
            outcome: outcome(),
        });
    }
}

struct ObservedWake<T: Tracer> {
    inner: Waker,
    trace: T,
    cursor: u64,
    poll: u64,
}

impl<T: Tracer> Wake for ObservedWake<T> {
    fn wake(self: Arc<Self>) {
        self.trace.record(|| ExecutionEvent::Wake {
            cursor: self.cursor,
            poll: self.poll,
            by_ref: false,
        });
        self.inner.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.trace.record(|| ExecutionEvent::Wake {
            cursor: self.cursor,
            poll: self.poll,
            by_ref: true,
        });
        self.inner.wake_by_ref();
    }
}

impl<T: Tracer> Drop for TracedCursor<'_, T> {
    fn drop(&mut self) {
        self.trace.record(|| ExecutionEvent::CursorDropped {
            cursor: self.id,
            last_poll_pending: self.pending,
            unwinding: std::thread::panicking(),
        });
    }
}

impl<T: Tracer + 'static> Cursor for TracedCursor<'_, T> {
    type D = DocId;
    fn poll_peek(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        let this = self.get_mut();
        let wake = this.begin(cx, || Request::Peek);
        let result = this
            .inner
            .as_mut()
            .poll_peek(&mut Context::from_waker(&wake));
        this.returned(result.is_pending(), || Outcome::Peek {
            completion: Completion::from_poll(&result, |doc| *doc),
        });
        result
    }

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        let this = self.get_mut();
        let wake = this.begin(cx, || Request::Next);
        let result = this
            .inner
            .as_mut()
            .poll_next(&mut Context::from_waker(&wake));
        this.returned(result.is_pending(), || Outcome::Next {
            completion: Completion::from_poll(&result, |doc| *doc),
        });
        result
    }

    fn poll_advance(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        target: DocId,
    ) -> Poll<io::Result<AdvanceDoc<DocId>>> {
        let this = self.get_mut();
        let wake = this.begin(cx, || Request::Advance { target });
        let result = this
            .inner
            .as_mut()
            .poll_advance(&mut Context::from_waker(&wake), target);
        this.returned(result.is_pending(), || Outcome::Advance {
            completion: Completion::from_poll(&result, |value| AdvanceSnapshot::from(value)),
        });
        result
    }

    fn poll_next_n(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut [Option<DocId>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let full = this.trace.buffers_enabled();
        let wake = this.begin(cx, || BatchInput::new(out, full));
        let result = this
            .inner
            .as_mut()
            .poll_next_n(&mut Context::from_waker(&wake), out);
        // Preserve the child's batch override, including partial writes on an
        // error. Do not replace batching with a different scalar polling loop.
        this.returned(result.is_pending(), || BatchOutput::new(&result, out, full));
        result
    }

    fn poll_advance_batch(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        targets: &[DocId],
        out: &mut [Option<AdvanceDoc<DocId>>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let full = this.trace.buffers_enabled();
        let wake = this.begin(cx, || AdvanceInput::new(targets, out, full));
        let result =
            this.inner
                .as_mut()
                .poll_advance_batch(&mut Context::from_waker(&wake), targets, out);
        this.returned(result.is_pending(), || {
            AdvanceOutput::new(&result, out, full)
        });
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        index::{block::PostingBlockHandle, cursor::BlockCursor},
        tracing::{RecordKind, RecordingTracer},
    };

    #[test]
    fn peeks_are_recorded_as_nonconsuming_operations() {
        let trace = RecordingTracer::new();
        let id = DocId::new(7).unwrap();
        let child = BlockCursor::new(PostingBlockHandle::into_iter(vec![id]));
        let mut cursor = TracedCursor::new(Box::pin(child), trace.fork(), 0);
        let cx = &mut Context::from_waker(Waker::noop());

        for _ in 0..2 {
            assert!(matches!(Pin::new(&mut cursor).poll_peek(cx),
                Poll::Ready(Ok(Some(value))) if value == id));
        }
        assert!(matches!(Pin::new(&mut cursor).poll_next(cx),
            Poll::Ready(Ok(Some(value))) if value == id));
        drop(cursor);
        let recording = trace.finish();
        assert!(recording.is_complete());
        let operations: Vec<_> = recording
            .records
            .iter()
            .filter_map(|r| match &r.kind {
                RecordKind::Structured { value } if value["event"] == "cursor_returned" => {
                    Some(value["outcome"]["operation"].as_str().unwrap())
                }
                _ => None,
            })
            .collect();
        assert_eq!(operations, ["peek", "peek", "next"]);
    }
}
