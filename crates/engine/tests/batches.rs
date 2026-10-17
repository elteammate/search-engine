use engine::{
    core::DocId,
    index::{
        block::{AdvanceDoc, PostingBlockHandle, PostingBlockIter},
        cursor::{BlockCursor, Cursor, CursorExt},
        dyn_source::DynPostingSource,
        source::{PostingIter, PostingIterSkipSpans, PostingSource},
    },
};
use std::io;
use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll, Waker},
};

fn ready<T, F: Future<Output = io::Result<T>>>(future: F) -> T {
    match std::pin::pin!(future)
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    {
        Poll::Ready(value) => value.unwrap(),
        Poll::Pending => panic!("unexpected pending operation"),
    }
}

#[test]
fn dynamic_block_batches_preserve_offsets_and_seek_results() {
    let mut iter = PostingBlockHandle::into_iter(vec![1u64, 3, 5]);
    let iter: &mut dyn PostingBlockIter<D = DocId> = &mut iter;
    assert_eq!(iter.next_n(&mut []), 0);
    let mut docs = [Some(99); 2];
    assert_eq!(iter.next_n(&mut docs[..1]), 1);
    assert_eq!(docs, [Some(1), Some(99)]);
    let mut results = std::array::from_fn::<_, 4, _>(|_| None);
    assert_eq!(iter.advance_batch(&[3, 2, 4, 8, 9], &mut results), 4);
    assert!(matches!(
        results[0].as_ref().unwrap().result,
        AdvanceDoc::Found(3)
    ));
    assert_eq!(results[0].as_ref().unwrap().skipped, 0);
    assert!(matches!(
        results[1].as_ref().unwrap().result,
        AdvanceDoc::NotFound(3)
    ));
    assert_eq!(results[2].as_ref().unwrap().skipped, 1);
    assert!(matches!(
        results[3].as_ref().unwrap().result,
        AdvanceDoc::End
    ));
    assert_eq!(iter.document_offset(), 3);
    assert_eq!(iter.next_n(&mut docs), 0);
    assert_eq!(docs, [Some(1), Some(99)]);
}

#[test]
fn dyn_source_cursor_batches_keep_positioned_documents_unread() {
    let block: &[DocId] = &[1, 3, 5];
    let source: &dyn DynPostingSource<D = DocId> = &block;
    let mut cursor = source.cursor();
    let mut results = std::array::from_fn::<_, 4, _>(|_| None);
    assert_eq!(ready(cursor.advance_batch(&[2, 3, 1], &mut results)), 3);
    assert!(matches!(results[0], Some(AdvanceDoc::NotFound(3))));
    assert!(matches!(results[1], Some(AdvanceDoc::Found(3))));
    assert!(matches!(results[2], Some(AdvanceDoc::NotFound(3))));
    assert!(results[3].is_none());
    let mut docs = [None; 3];
    assert_eq!(ready(cursor.next_n(&mut docs)), 2);
    assert_eq!(docs, [Some(3), Some(5), None]);
    assert_eq!(ready(cursor.advance_batch(&[9, 0], &mut results)), 2);
    assert!(matches!(results[0], Some(AdvanceDoc::End)));
    assert!(matches!(results[1], Some(AdvanceDoc::End)));
}

// Scalar methods deliberately fail: these tests catch wrappers accidentally
// replacing specialized batch dispatch with their scalar default loops.
struct BatchOnly;
impl Cursor for BatchOnly {
    type D = DocId;
    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        panic!("scalar dispatch")
    }
    fn poll_advance(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: DocId,
    ) -> Poll<io::Result<AdvanceDoc<DocId>>> {
        panic!("scalar dispatch")
    }
    fn poll_next_n(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        out: &mut [Option<DocId>],
    ) -> Poll<io::Result<usize>> {
        out.fill(Some(7));
        Poll::Ready(Ok(out.len()))
    }
    fn poll_advance_batch(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        targets: &[DocId],
        out: &mut [Option<AdvanceDoc<DocId>>],
    ) -> Poll<io::Result<usize>> {
        for (&target, slot) in targets.iter().zip(out.iter_mut()) {
            *slot = Some(AdvanceDoc::Found(target));
        }
        Poll::Ready(Ok(targets.len().min(out.len())))
    }
}

#[test]
fn boxed_and_pinned_dyn_wrappers_dispatch_batch_overrides() {
    let mut boxed: Box<dyn Cursor<D = DocId> + Unpin> = Box::new(BatchOnly);
    let mut pinned: Pin<Box<dyn Cursor<D = DocId>>> = Box::pin(BatchOnly);
    fn check(cursor: &mut (impl Cursor<D = DocId> + Unpin)) {
        let mut docs = [None; 2];
        assert_eq!(ready(cursor.next_n(&mut docs)), 2);
        assert_eq!(docs, [Some(7); 2]);
        let mut out = [None];
        assert_eq!(ready(cursor.advance_batch(&[42], &mut out)), 1);
        assert!(matches!(out[0], Some(AdvanceDoc::Found(42))));
    }
    check(&mut boxed);
    check(&mut pinned);
    let mut reference: Pin<&mut dyn Cursor<D = DocId>> = pinned.as_mut();
    check(&mut reference);
}

struct Pausing {
    calls: usize,
    pending_target: Option<DocId>,
}
impl Cursor for Pausing {
    type D = DocId;
    fn poll_next(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<Option<DocId>>> {
        self.calls += 1;
        if self.calls == 2 {
            cx.waker().wake_by_ref();
            Poll::Pending
        } else {
            Poll::Ready(Ok(Some(self.calls as u64)))
        }
    }
    fn poll_advance(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        target: DocId,
    ) -> Poll<io::Result<AdvanceDoc<DocId>>> {
        if let Some(pending) = self.pending_target.take() {
            assert_eq!(pending, target);
        }
        self.calls += 1;
        if self.calls == 2 {
            self.pending_target = Some(target);
            cx.waker().wake_by_ref();
            Poll::Pending
        } else {
            Poll::Ready(Ok(AdvanceDoc::Found(target)))
        }
    }
}

#[test]
fn partial_batches_resume_the_unprocessed_suffix() {
    let mut cursor = Pausing {
        calls: 0,
        pending_target: None,
    };
    let mut out = [None, None, None];
    assert_eq!(ready(cursor.advance_batch(&[1, 3, 5], &mut out)), 1);
    assert!(out[1].is_none());
    assert_eq!(ready(cursor.advance_batch(&[3, 5], &mut out[1..])), 2);
    for (result, target) in out.into_iter().zip([1, 3, 5]) {
        assert!(matches!(result, Some(AdvanceDoc::Found(id)) if id == target));
    }
    let mut cursor = Pausing {
        calls: 0,
        pending_target: None,
    };
    let mut docs = [None; 3];
    assert_eq!(ready(cursor.next_n(&mut docs)), 1);
    assert_eq!(ready(cursor.next_n(&mut docs[1..])), 2);
    assert_eq!(docs, [Some(1), Some(3), Some(4)]);
}

#[test]
fn pending_batch_does_not_touch_output_and_can_be_resumed_after_future_drop() {
    let mut cursor = Pausing {
        calls: 1,
        pending_target: None,
    };
    let mut out = [Some(AdvanceDoc::End)];
    {
        let future = cursor.advance_batch(&[42], &mut out);
        assert!(
            std::pin::pin!(future)
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }
    assert!(matches!(out[0], Some(AdvanceDoc::End)));
    assert_eq!(ready(cursor.advance_batch(&[42], &mut out)), 1);
    assert!(matches!(out[0], Some(AdvanceDoc::Found(42))));
}

#[test]
fn storage_and_span_batches_preserve_counts_and_borrowed_handles() {
    let docs: &[DocId] = &[1, 3];
    let mut iter = docs.posting_iter();
    let mut blocks = [None, None];
    assert_eq!(ready(iter.next_n(&mut [])), 0);
    assert_eq!(iter.block_position(), 0);
    assert_eq!(ready(iter.next_n(&mut blocks)), 1);
    assert_eq!(blocks[0].copied(), Some(docs));
    assert_eq!(iter.block_position(), 1);
    let mut iter = docs.posting_iter();
    assert_eq!(ready(iter.advance_batch(&[0, 4, 8], &mut blocks)), 2);
    assert!(blocks[0].is_some());
    assert!(blocks[1].is_none());
    let mut iter = docs.posting_iter();
    assert_eq!(ready(iter.advance_in_span_batch(&[0, 4], &mut blocks)), 2);
    assert!(blocks[0].is_some());
    assert!(blocks[1].is_none());
    assert_eq!((iter.block_position(), iter.span_position()), (1, 1));
}

#[test]
fn block_cursor_reads_batches() {
    let mut cursor = BlockCursor::new(PostingBlockHandle::into_iter(vec![2u64, 4]));
    let mut out = [None; 3];
    assert_eq!(ready(cursor.next_n(&mut out)), 2);
    assert_eq!(out, [Some(2), Some(4), None]);
}
