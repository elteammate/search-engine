use std::{
    io,
    pin::Pin,
    task::{Context, Poll, ready},
};

use crate::{
    core::DocId,
    index::{block::AdvanceDoc, cursor::Cursor},
};

/// Yield at most `limit` documents consumed from a child cursor.
///
/// Only successful `next` calls spend the allowance, including those returned by
/// the child batch method. `advance` leaves a document unread and does not
/// spend the allowance; documents skipped by seeking do not count either.
/// Once exhausted, neither operation polls the child again. A zero limit
/// never polls the child. No `Clone` bound is required on document steps.
///
/// Wrap pinned or dynamic children in `Pin<Box<_>>` or `Pin<&mut _>`.
pub struct Limit<C> {
    cursor: C,
    remaining: usize,
}

impl<C: Cursor> Limit<C> {
    pub fn new(cursor: C, limit: usize) -> Self {
        Self {
            cursor,
            remaining: limit,
        }
    }
}

impl<C: Cursor + Unpin> Cursor for Limit<C> {
    type D = C::D;

    fn poll_peek(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<Self::D>>> {
        let this = self.get_mut();
        if this.remaining == 0 {
            return Poll::Ready(Ok(None));
        }

        let step = ready!(Pin::new(&mut this.cursor).poll_peek(cx))?;
        if step.is_none() {
            this.remaining = 0;
        }
        Poll::Ready(Ok(step))
    }

    fn poll_next_n(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut [Option<Self::D>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let capacity = out.len().min(this.remaining);

        if capacity == 0 {
            return Poll::Ready(Ok(0));
        }

        let count = ready!(Pin::new(&mut this.cursor).poll_next_n(cx, &mut out[..capacity]))?;
        this.remaining = if count == 0 {
            0
        } else {
            this.remaining - count
        };
        Poll::Ready(Ok(count))
    }

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<Self::D>>> {
        let this = self.get_mut();
        if this.remaining == 0 {
            return Poll::Ready(Ok(None));
        }

        let step = ready!(Pin::new(&mut this.cursor).poll_next(cx))?;
        if step.is_some() {
            this.remaining -= 1;
        } else {
            this.remaining = 0;
        }
        Poll::Ready(Ok(step))
    }

    fn poll_advance(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        target: DocId,
    ) -> Poll<io::Result<AdvanceDoc<Self::D>>> {
        let this = self.get_mut();
        if this.remaining == 0 {
            return Poll::Ready(Ok(AdvanceDoc::End));
        }

        let step = ready!(Pin::new(&mut this.cursor).poll_advance(cx, target))?;
        if matches!(step, AdvanceDoc::End) {
            this.remaining = 0;
        }
        Poll::Ready(Ok(step))
    }
}
