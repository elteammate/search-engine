//! Document-level execution interface for direct (queue-free) composition.
//!
//! Storage sources still load blocks asynchronously. Operators and pipeline
//! pipes can implement this interface without exposing their future types.
//! Pinning permits implementations to retain suspended state. No allocation
//! is required by either poll method or the async convenience methods.
//!
//! ```
//! use std::pin::Pin;
//! use engine::{core::DocId, index::{
//!     cursor::{Cursor, CursorExt},
//!     source::{PostingIter, PostingSource},
//! }};
//!
//! # async fn example() {
//! let docs: Vec<DocId> = [1, 3, 5].map(|id| DocId::new(id).unwrap()).into();
//! let block = docs.as_slice();
//! let mut cursor: Pin<Box<dyn Cursor<D = DocId> + '_>> =
//!     Box::pin(block.posting_iter().into_cursor());
//! cursor.advance(DocId::new(3).unwrap()).await.unwrap();
//! assert_eq!(cursor.next().await.unwrap(), DocId::new(3));
//! # }
//! ```

use std::io;
use std::{
    future::poll_fn,
    ops::DerefMut,
    pin::Pin,
    task::{Context, Poll},
};

use super::block::{AdvanceDoc, DocStep, PostingBlockIter};
use crate::core::DocId;

/// A forward-only document cursor, usable as `dyn Cursor<D = ...>`.
///
/// Documents are strictly ordered by nonzero ID. `peek` returns the first
/// remaining step without consuming it; `next` consumes one document;
/// `advance` skips smaller documents but leaves its result unread. Seeking
/// backwards never rewinds. Exhaustion is permanent for all operations.
///
/// On `Pending`, retain progress and arrange to wake the most recently supplied
/// waker when another poll can make progress. The caller must resume the same
/// operation (and the same seek target) until it returns `Ready`. Dropping an
/// async convenience future does not cancel the operation: resume it with a
/// new future or drop the cursor. Implementations may reject switching a
/// pending operation. Dropping the cursor drops its locally owned work.
///
/// Futures and cursors may be thread-local (e.g. Monoio file I/O). Storage
/// failures are returned as `io::Error`, never exhaustion. On a batch error,
/// the output may contain a completed prefix but no count is returned: discard
/// that batch and abort the traversal. Source-backed cursors retain a terminal
/// failure and report it on subsequent reads/seeks.
pub trait Cursor {
    type D: DocStep;

    /// Read up to `out.len()` documents into its prefix. Returns the number
    /// written; untouched slots retain their previous values. Empty output is
    /// a no-op. Nonempty output returns zero only at exhaustion.
    ///
    /// `Pending` writes nothing. A short successful batch may leave a scalar
    /// read pending: resume reading before seeking, as in `poll_next`'s
    /// cancellation contract. This permits returning progress before I/O is
    /// ready without retaining the caller's buffer inside the cursor.
    fn poll_next_n(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut [Option<Self::D>],
    ) -> Poll<io::Result<usize>> {
        for (i, slot) in out.iter_mut().enumerate() {
            match self.as_mut().poll_next(cx) {
                Poll::Ready(Ok(Some(doc))) => *slot = Some(doc),
                Poll::Ready(Ok(None)) => return Poll::Ready(Ok(i)),
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Pending if i == 0 => return Poll::Pending,
                Poll::Pending => return Poll::Ready(Ok(i)),
            }
        }
        Poll::Ready(Ok(out.len()))
    }

    /// Seek in input order, writing one result per completed target, including
    /// `End`. Processes at most `min(targets.len(), out.len())` targets and
    /// leaves positioned documents unread. Repeated/decreasing targets retain
    /// scalar forward-only semantics.
    ///
    /// `Pending` writes nothing. After `Ready(Ok(n))` with fewer results than the
    /// capacity, resume with `targets[n..]`: its first target may be pending
    /// and must not be replaced. Output beyond the written prefix is unchanged.
    fn poll_advance_batch(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        targets: &[DocId],
        out: &mut [Option<AdvanceDoc<Self::D>>],
    ) -> Poll<io::Result<usize>> {
        for (i, (&target, slot)) in targets.iter().zip(out.iter_mut()).enumerate() {
            match self.as_mut().poll_advance(cx, target) {
                Poll::Ready(Ok(result)) => *slot = Some(result),
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Pending if i == 0 => return Poll::Pending,
                Poll::Pending => return Poll::Ready(Ok(i)),
            }
        }
        Poll::Ready(Ok(targets.len().min(out.len())))
    }

    /// Return the first remaining step without consuming it. May load storage and
    /// return Pending. Resume a pending peek before switching operations.
    /// Each successful peek yields an owned step; no Clone bound is required.
    fn poll_peek(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<Self::D>>>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<Self::D>>>;

    /// Return `Found` for an exact match, `NotFound` with the next greater ID,
    /// or `End`. A subsequent `next` consumes the positioned document.
    fn poll_advance(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        target: DocId,
    ) -> Poll<io::Result<AdvanceDoc<Self::D>>>;
}

/// Async syntax over polling, without boxing a future per operation.
///
/// For a `!Unpin` cursor, use a pinned reference or `Pin<Box<_>>`; both forward
/// `Cursor`, including when their target is a trait object.
pub trait CursorExt: Cursor {
    fn peek(&mut self) -> impl Future<Output = io::Result<Option<Self::D>>>
    where
        Self: Unpin,
    {
        poll_fn(|cx| Pin::new(&mut *self).poll_peek(cx))
    }

    /// Await one batch, possibly short. See `Cursor::poll_next_n` for the
    /// pending-operation contract when resuming a short batch.
    fn next_n(&mut self, out: &mut [Option<Self::D>]) -> impl Future<Output = io::Result<usize>>
    where
        Self: Unpin,
    {
        poll_fn(|cx| Pin::new(&mut *self).poll_next_n(cx, out))
    }

    /// Await one batch of seeks. Resume with the unprocessed suffix after a
    /// short result, as specified by `Cursor::poll_advance_batch`.
    fn advance_batch(
        &mut self,
        targets: &[DocId],
        out: &mut [Option<AdvanceDoc<Self::D>>],
    ) -> impl Future<Output = io::Result<usize>>
    where
        Self: Unpin,
    {
        poll_fn(|cx| Pin::new(&mut *self).poll_advance_batch(cx, targets, out))
    }

    fn next(&mut self) -> impl Future<Output = io::Result<Option<Self::D>>>
    where
        Self: Unpin,
    {
        poll_fn(|cx| Pin::new(&mut *self).poll_next(cx))
    }

    fn advance(&mut self, target: DocId) -> impl Future<Output = io::Result<AdvanceDoc<Self::D>>>
    where
        Self: Unpin,
    {
        poll_fn(move |cx| Pin::new(&mut *self).poll_advance(cx, target))
    }
}

impl<I: Cursor + ?Sized> CursorExt for I {}

impl<P> Cursor for Pin<P>
where
    P: DerefMut + Unpin,
    P::Target: Cursor,
{
    type D = <P::Target as Cursor>::D;

    fn poll_next_n(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut [Option<Self::D>],
    ) -> Poll<io::Result<usize>> {
        self.get_mut().as_mut().poll_next_n(cx, out)
    }

    fn poll_advance_batch(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        targets: &[DocId],
        out: &mut [Option<AdvanceDoc<Self::D>>],
    ) -> Poll<io::Result<usize>> {
        self.get_mut().as_mut().poll_advance_batch(cx, targets, out)
    }

    fn poll_peek(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<Self::D>>> {
        self.get_mut().as_mut().poll_peek(cx)
    }

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<Self::D>>> {
        self.get_mut().as_mut().poll_next(cx)
    }

    fn poll_advance(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        target: DocId,
    ) -> Poll<io::Result<AdvanceDoc<Self::D>>> {
        self.get_mut().as_mut().poll_advance(cx, target)
    }
}

impl<I: Cursor + Unpin + ?Sized> Cursor for Box<I> {
    type D = I::D;

    fn poll_next_n(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut [Option<Self::D>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut **self.get_mut()).poll_next_n(cx, out)
    }

    fn poll_advance_batch(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        targets: &[DocId],
        out: &mut [Option<AdvanceDoc<Self::D>>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut **self.get_mut()).poll_advance_batch(cx, targets, out)
    }

    fn poll_peek(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<Self::D>>> {
        Pin::new(&mut **self.get_mut()).poll_peek(cx)
    }

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<Self::D>>> {
        Pin::new(&mut **self.get_mut()).poll_next(cx)
    }

    fn poll_advance(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        target: DocId,
    ) -> Poll<io::Result<AdvanceDoc<Self::D>>> {
        Pin::new(&mut **self.get_mut()).poll_advance(cx, target)
    }
}

/// Expose a synchronous resident-block cursor through the document interface.
pub struct BlockCursor<I>(I);

impl<I: PostingBlockIter> BlockCursor<I> {
    pub fn new(iter: I) -> Self {
        Self(iter)
    }
}

// The wrapped synchronous cursor is never structurally pinned.
impl<I> Unpin for BlockCursor<I> {}

impl<I: PostingBlockIter> Cursor for BlockCursor<I> {
    type D = I::D;

    fn poll_advance_batch(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        targets: &[DocId],
        out: &mut [Option<AdvanceDoc<Self::D>>],
    ) -> Poll<io::Result<usize>> {
        let size = targets.len().min(out.len());
        let n = self
            .get_mut()
            .0
            .advance_batch_in_block(&targets[..size], &mut out[..size]);
        for slot in &mut out[n..size] {
            *slot = Some(AdvanceDoc::End);
        }
        Poll::Ready(Ok(size))
    }

    fn poll_next_n(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        out: &mut [Option<Self::D>],
    ) -> Poll<io::Result<usize>> {
        Poll::Ready(Ok(self.get_mut().0.next_n(out)))
    }

    fn poll_peek(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<Option<Self::D>>> {
        Poll::Ready(Ok(self.get_mut().0.peek()))
    }

    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<Option<Self::D>>> {
        Poll::Ready(Ok(self.get_mut().0.next()))
    }

    fn poll_advance(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        target: DocId,
    ) -> Poll<io::Result<AdvanceDoc<Self::D>>> {
        Poll::Ready(Ok(self.get_mut().0.advance(target).result))
    }
}

#[cfg(test)]
const fn d(value: u64) -> crate::core::DocId {
    assert!(value <= u32::MAX as u64);
    crate::core::DocId::new(value as u32).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{block::PostingBlockHandle, source::PostingSource};
    use std::task::Waker;

    fn ready<T, F: Future<Output = io::Result<T>>>(future: F) -> T {
        match std::pin::pin!(future)
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(value) => value.unwrap(),
            Poll::Pending => panic!("resident operation unexpectedly suspended"),
        }
    }

    // An operator can hold a runtime-selected child and expose richer metadata,
    // without queues or boxing any per-document future.
    struct WithMetadata<I>(I);

    struct Step {
        id: DocId,
        label: &'static str,
    }

    impl DocStep for Step {
        fn doc(&self) -> DocId {
            self.id
        }
    }

    impl<I: Cursor<D = DocId> + Unpin> Cursor for WithMetadata<I> {
        type D = Step;

        fn poll_peek(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<Step>>> {
            Pin::new(&mut self.get_mut().0).poll_peek(cx).map(|doc| {
                doc.map(|doc| {
                    doc.map(|id| Step {
                        id,
                        label: "matched",
                    })
                })
            })
        }

        fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<Step>>> {
            Pin::new(&mut self.get_mut().0).poll_next(cx).map(|doc| {
                doc.map(|doc| {
                    doc.map(|id| Step {
                        id,
                        label: "matched",
                    })
                })
            })
        }

        fn poll_advance(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            target: DocId,
        ) -> Poll<io::Result<AdvanceDoc<Step>>> {
            Pin::new(&mut self.get_mut().0)
                .poll_advance(cx, target)
                .map(|result| {
                    result.map(|result| match result {
                        AdvanceDoc::Found(id) => AdvanceDoc::Found(Step {
                            id,
                            label: "matched",
                        }),
                        AdvanceDoc::NotFound(id) => AdvanceDoc::NotFound(id),
                        AdvanceDoc::End => AdvanceDoc::End,
                    })
                })
        }
    }

    #[test]
    fn runtime_selected_children_compose_directly_and_preserve_metadata() {
        let docs = vec![d(1), d(3), d(5)];
        let slice = docs.as_slice();

        // Both a resident block and a source-backed cursor have the same erased interface.
        for source_backed in [false, true] {
            let child: Pin<Box<dyn Cursor<D = DocId> + '_>> = if source_backed {
                use crate::index::source::PostingIter;
                Box::pin(slice.posting_iter().into_cursor())
            } else {
                Box::pin(BlockCursor::new(PostingBlockHandle::into_iter(slice)))
            };

            let mut parent: Box<dyn Cursor<D = Step> + Unpin + '_> = Box::new(WithMetadata(child));
            let step = ready(parent.next()).unwrap();
            assert_eq!((step.doc(), step.label), (d(1), "matched"));
            assert!(
                matches!(ready(parent.advance(d(2))), AdvanceDoc::NotFound(doc0) if doc0.get() == d(3).get())
            );
            let AdvanceDoc::Found(step) = ready(parent.advance(d(3))) else {
                panic!("expected exact match")
            };
            assert_eq!((step.doc(), step.label), (d(3), "matched"));
            assert_eq!(ready(parent.next()).unwrap().doc(), d(3));
            assert_eq!(ready(parent.next()).unwrap().doc(), d(5));
            assert!(ready(parent.next()).is_none());
            assert!(matches!(ready(parent.advance(d(1))), AdvanceDoc::End));
        }
    }

    struct PinnedCursor {
        inner: std::cell::RefCell<BlockCursor<<Vec<DocId> as PostingBlockHandle>::Iterator>>,
        _pinned: std::marker::PhantomPinned,
    }

    impl Cursor for PinnedCursor {
        type D = DocId;
        fn poll_peek(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<io::Result<Option<DocId>>> {
            let mut inner = self.as_ref().get_ref().inner.borrow_mut();
            Pin::new(&mut *inner).poll_peek(cx)
        }

        fn poll_next(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<io::Result<Option<DocId>>> {
            let mut inner = self.as_ref().get_ref().inner.borrow_mut();
            Pin::new(&mut *inner).poll_next(cx)
        }

        fn poll_advance(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            target: DocId,
        ) -> Poll<io::Result<AdvanceDoc<DocId>>> {
            let mut inner = self.as_ref().get_ref().inner.borrow_mut();
            Pin::new(&mut *inner).poll_advance(cx, target)
        }
    }

    #[test]
    fn async_helpers_support_pinned_references_to_non_unpin_dyn_cursors() {
        let cursor = PinnedCursor {
            inner: std::cell::RefCell::new(BlockCursor::new(PostingBlockHandle::into_iter(vec![
                d(2),
                d(4),
            ]))),
            _pinned: std::marker::PhantomPinned,
        };

        let mut pinned = std::pin::pin!(cursor);
        let mut erased: Pin<&mut dyn Cursor<D = DocId>> = pinned.as_mut();
        assert!(
            matches!(ready(erased.advance(d(2))), AdvanceDoc::Found(doc0) if doc0.get() == d(2).get())
        );
        assert_eq!(ready(erased.next()), Some(d(2)));
        assert_eq!(ready(erased.next()), Some(d(4)));
        assert_eq!(ready(erased.next()), None);
    }
}
