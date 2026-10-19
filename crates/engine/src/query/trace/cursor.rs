use super::{
    AdvanceInput, AdvanceOutput, AdvanceSnapshot, BatchInput, BatchOutput, Completion,
    CursorPollEvent, CursorReturnedEvent, ExecutionEvent, Outcome, Request,
};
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
    inner: Pin<Box<dyn Cursor<D = u64> + 'a>>,
    trace: T,
    id: u64,
    poll: u64,
    pending: bool,
}
// Neither the context nor bookkeeping is structurally pinned. The child stays
// pinned behind its owned handle.
impl<T: Tracer> Unpin for TracedCursor<'_, T> {}
impl<'a, T: Tracer + 'static> TracedCursor<'a, T> {
    pub fn new(inner: Pin<Box<dyn Cursor<D = u64> + 'a>>, trace: T, id: u64) -> Self {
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
    type D = u64;
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<u64>>> {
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
        target: u64,
    ) -> Poll<io::Result<AdvanceDoc<u64>>> {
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
        out: &mut [Option<u64>],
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
        targets: &[u64],
        out: &mut [Option<AdvanceDoc<u64>>],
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
