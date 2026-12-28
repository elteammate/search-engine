//! Shared execution bounds, checked inside every physical cursor edge.
use crate::{
    core::DocId,
    index::{block::AdvanceDoc, cursor::Cursor},
};
use std::{
    cell::Cell,
    io,
    pin::Pin,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

/// A work unit is a requested document/probe slot at a cursor edge. This is a
/// conservative traversal bound, not a count of CPU instructions or disk bytes.
#[derive(Clone, Debug)]
pub struct ExecutionOptions {
    pub max_work: u64,
    pub timeout: Duration,
    pub work_per_poll: u64,
    pub cancellation: Arc<AtomicBool>,
}

impl Default for ExecutionOptions {
    fn default() -> Self {
        Self {
            max_work: 100_000_000,
            timeout: Duration::from_secs(30),
            work_per_poll: 4096,
            cancellation: Arc::new(AtomicBool::new(false)),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Budget(Rc<State>);

struct State {
    options: ExecutionOptions,
    started: Instant,
    remaining: Cell<u64>,
    quantum: Cell<u64>,
    failed: Cell<Option<io::ErrorKind>>,
}

impl Budget {
    pub fn new(options: ExecutionOptions) -> Self {
        Self(Rc::new(State {
            remaining: Cell::new(options.max_work),
            quantum: Cell::new(0),
            options,
            started: Instant::now(),
            failed: Cell::new(None),
        }))
    }

    pub fn begin_poll(&self) {
        self.0.quantum.set(self.0.options.work_per_poll.max(1));
    }

    fn check(&self, cx: &mut Context<'_>, cost: usize, cooperative: bool) -> Poll<io::Result<()>> {
        let state = &self.0;
        let failure = state.failed.get().or_else(|| {
            if state.options.cancellation.load(Ordering::Relaxed) {
                Some(io::ErrorKind::Interrupted)
            } else if state.started.elapsed() >= state.options.timeout {
                Some(io::ErrorKind::TimedOut)
            } else if state.remaining.get() == 0 {
                Some(io::ErrorKind::Other)
            } else {
                None
            }
        });
        if let Some(kind) = failure {
            state.failed.set(Some(kind));
            return Poll::Ready(Err(io::Error::new(
                kind,
                "query execution cancelled or exceeded its time/work budget",
            )));
        }

        if cooperative && state.quantum.get() == 0 {
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }

        let cost = (cost as u64).max(1);

        // Charge only when admitting an operation. A request larger than the
        // per-poll quantum is admitted once, avoiding permanent starvation.
        if cost > state.remaining.get() {
            state.failed.set(Some(io::ErrorKind::Other));
            return Poll::Ready(Err(io::Error::other(
                "query execution exceeded its work budget",
            )));
        }
        state.remaining.set(state.remaining.get() - cost);
        if cooperative {
            state.quantum.set(state.quantum.get().saturating_sub(cost));
        }
        Poll::Ready(Ok(()))
    }
}

pub(crate) struct BudgetCursor<C> {
    pub cursor: C,
    pub budget: Budget,
    pub cooperative: bool,
    pub ended: bool,
}

impl<C: Cursor<D = DocId> + Unpin> Cursor for BudgetCursor<C> {
    type D = DocId;
    fn poll_peek(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        let this = self.get_mut();
        if this.ended {
            return Poll::Ready(Ok(None));
        }
        std::task::ready!(this.budget.check(cx, 1, this.cooperative))?;
        let result = Pin::new(&mut this.cursor).poll_peek(cx);
        this.ended |= matches!(result, Poll::Ready(Ok(None)));
        result
    }

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        let this = self.get_mut();
        if this.ended {
            return Poll::Ready(Ok(None));
        }
        std::task::ready!(this.budget.check(cx, 1, this.cooperative))?;
        let result = Pin::new(&mut this.cursor).poll_next(cx);
        this.ended |= matches!(result, Poll::Ready(Ok(None)));
        result
    }

    fn poll_next_n(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut [Option<DocId>],
    ) -> Poll<io::Result<usize>> {
        if out.is_empty() {
            return Poll::Ready(Ok(0));
        }

        let this = self.get_mut();
        if this.ended {
            return Poll::Ready(Ok(0));
        }
        std::task::ready!(this.budget.check(cx, out.len(), this.cooperative))?;
        let result = Pin::new(&mut this.cursor).poll_next_n(cx, out);
        this.ended |= matches!(result, Poll::Ready(Ok(0)));
        result
    }

    fn poll_advance(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        target: DocId,
    ) -> Poll<io::Result<AdvanceDoc<DocId>>> {
        let this = self.get_mut();
        if this.ended {
            return Poll::Ready(Ok(AdvanceDoc::End));
        }
        std::task::ready!(this.budget.check(cx, 1, this.cooperative))?;
        let result = Pin::new(&mut this.cursor).poll_advance(cx, target);
        this.ended |= matches!(result, Poll::Ready(Ok(AdvanceDoc::End)));
        result
    }

    fn poll_advance_batch(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        targets: &[DocId],
        out: &mut [Option<AdvanceDoc<DocId>>],
    ) -> Poll<io::Result<usize>> {
        if targets.is_empty() || out.is_empty() {
            return Poll::Ready(Ok(0));
        }

        let this = self.get_mut();
        if this.ended {
            let n = targets.len().min(out.len());
            for slot in &mut out[..n] {
                *slot = Some(AdvanceDoc::End);
            }

            return Poll::Ready(Ok(n));
        }
        std::task::ready!(
            this.budget
                .check(cx, targets.len().min(out.len()), this.cooperative)
        )?;
        let result = Pin::new(&mut this.cursor).poll_advance_batch(cx, targets, out);

        if let Poll::Ready(Ok(n)) = result {
            this.ended |= out[..n].iter().any(|v| matches!(v, Some(AdvanceDoc::End)));
        }
        result
    }
}
