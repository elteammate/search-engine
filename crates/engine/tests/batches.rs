const fn d(value: u64) -> engine::core::DocId {
    assert!(value <= u32::MAX as u64);
    engine::core::DocId::new(value as u32).unwrap()
}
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
    let mut iter = PostingBlockHandle::into_iter(vec![d(1u64), d(3), d(5)]);
    let iter: &mut dyn PostingBlockIter<D = DocId> = &mut iter;
    assert_eq!(iter.next_n(&mut []), 0);
    let mut docs = [Some(d(99)); 2];
    assert_eq!(iter.next_n(&mut docs[..1]), 1);
    assert_eq!(docs, [Some(d(1)), Some(d(99))]);
    let mut results = std::array::from_fn::<_, 4, _>(|_| None);
    assert_eq!(
        iter.advance_batch(&const { [d(3), d(2), d(4), d(8), d(9)] }, &mut results),
        4
    );
    assert!(matches!(
        results[0].as_ref().unwrap().result,
        AdvanceDoc::Found(doc0) if doc0.get() == d(3).get()));
    assert_eq!(results[0].as_ref().unwrap().skipped, 0);
    assert!(matches!(
        results[1].as_ref().unwrap().result,
        AdvanceDoc::NotFound(doc0) if doc0.get() == d(3).get()));
    assert_eq!(results[2].as_ref().unwrap().skipped, 1);
    assert!(matches!(
        results[3].as_ref().unwrap().result,
        AdvanceDoc::End
    ));
    assert_eq!(iter.document_offset(), 3);
    assert_eq!(iter.next_n(&mut docs), 0);
    assert_eq!(docs, [Some(d(1)), Some(d(99))]);
}

#[test]
fn dyn_source_cursor_batches_keep_positioned_documents_unread() {
    let block: &[DocId] = &const { [d(1), d(3), d(5)] };
    let source: &dyn DynPostingSource<D = DocId> = &block;
    let mut cursor = source.cursor();
    let mut results = std::array::from_fn::<_, 4, _>(|_| None);
    assert_eq!(
        ready(cursor.advance_batch(&const { [d(2), d(3), d(1)] }, &mut results)),
        3
    );
    assert!(matches!(results[0], Some(AdvanceDoc::NotFound(doc0)) if doc0.get() == d(3).get()));
    assert!(matches!(results[1], Some(AdvanceDoc::Found(doc0)) if doc0.get() == d(3).get()));
    assert!(matches!(results[2], Some(AdvanceDoc::NotFound(doc0)) if doc0.get() == d(3).get()));
    assert!(results[3].is_none());
    let mut docs = [None; 3];
    assert_eq!(ready(cursor.next_n(&mut docs)), 2);
    assert_eq!(docs, [Some(d(3)), Some(d(5)), None]);
    assert_eq!(
        ready(cursor.advance_batch(&const { [d(9), d(1)] }, &mut results)),
        2
    );
    assert!(matches!(results[0], Some(AdvanceDoc::End)));
    assert!(matches!(results[1], Some(AdvanceDoc::End)));
}

// Scalar methods deliberately fail: these tests catch wrappers accidentally
// replacing specialized batch dispatch with their scalar default loops.
struct BatchOnly;
impl Cursor for BatchOnly {
    type D = DocId;
    fn poll_peek(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        panic!("scalar dispatch")
    }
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
        out.fill(Some(d(7)));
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
        assert_eq!(docs, [Some(d(7)); 2]);
        let mut out = [None];
        assert_eq!(ready(cursor.advance_batch(&const { [d(42)] }, &mut out)), 1);
        assert!(matches!(out[0], Some(AdvanceDoc::Found(doc0)) if doc0.get() == d(42).get()));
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
    fn poll_peek(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        panic!("peek is not exercised by this fixture")
    }
    fn poll_next(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<Option<DocId>>> {
        self.calls += 1;
        if self.calls == 2 {
            cx.waker().wake_by_ref();
            Poll::Pending
        } else {
            Poll::Ready(Ok(Some(d(self.calls as u64))))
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
    assert_eq!(
        ready(cursor.advance_batch(&const { [d(1), d(3), d(5)] }, &mut out)),
        1
    );
    assert!(out[1].is_none());
    assert_eq!(
        ready(cursor.advance_batch(&const { [d(3), d(5)] }, &mut out[1..])),
        2
    );
    for (result, target) in out.into_iter().zip([1, 3, 5]) {
        assert!(matches!(result, Some(AdvanceDoc::Found(id)) if id == d(target)));
    }
    let mut cursor = Pausing {
        calls: 0,
        pending_target: None,
    };
    let mut docs = [None; 3];
    assert_eq!(ready(cursor.next_n(&mut docs)), 1);
    assert_eq!(ready(cursor.next_n(&mut docs[1..])), 2);
    assert_eq!(docs, [Some(d(1)), Some(d(3)), Some(d(4))]);
}

#[test]
fn pending_batch_does_not_touch_output_and_can_be_resumed_after_future_drop() {
    let mut cursor = Pausing {
        calls: 1,
        pending_target: None,
    };
    let mut out = [Some(AdvanceDoc::End)];
    {
        let future = cursor.advance_batch(&const { [d(42)] }, &mut out);
        assert!(
            std::pin::pin!(future)
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }
    assert!(matches!(out[0], Some(AdvanceDoc::End)));
    assert_eq!(ready(cursor.advance_batch(&const { [d(42)] }, &mut out)), 1);
    assert!(matches!(out[0], Some(AdvanceDoc::Found(doc0)) if doc0.get() == d(42).get()));
}

#[test]
fn storage_and_span_batches_preserve_counts_and_borrowed_handles() {
    let docs: &[DocId] = &const { [d(1), d(3)] };
    let mut iter = docs.posting_iter();
    let mut blocks = [None, None];
    assert_eq!(ready(iter.next_n(&mut [])), 0);
    assert_eq!(iter.block_position(), 0);
    assert_eq!(ready(iter.next_n(&mut blocks)), 1);
    assert_eq!(blocks[0].copied(), Some(docs));
    assert_eq!(iter.block_position(), 1);
    let mut iter = docs.posting_iter();
    assert_eq!(
        ready(iter.advance_batch(&const { [d(1), d(4), d(8)] }, &mut blocks)),
        2
    );
    assert!(blocks[0].is_some());
    assert!(blocks[1].is_none());
    let mut iter = docs.posting_iter();
    assert_eq!(
        ready(iter.advance_in_span_batch(&const { [d(1), d(4)] }, &mut blocks)),
        2
    );
    assert!(blocks[0].is_some());
    assert!(blocks[1].is_none());
    assert_eq!((iter.block_position(), iter.span_position()), (1, 1));
}

#[test]
fn block_cursor_reads_batches() {
    let mut cursor = BlockCursor::new(PostingBlockHandle::into_iter(vec![d(2u64), d(4)]));
    let mut out = [None; 3];
    assert_eq!(ready(cursor.next_n(&mut out)), 2);
    assert_eq!(out, [Some(d(2)), Some(d(4)), None]);
}

#[test]
fn limit_forwards_batches_and_spends_only_returned_prefix() {
    use engine::index::operators::Limit;
    let mut cursor = Limit::new(BatchOnly, 3);
    let mut out = [Some(d(99)); 5];
    assert_eq!(ready(cursor.next_n(&mut [])), 0);
    assert_eq!(ready(cursor.next_n(&mut out[..2])), 2);
    assert_eq!(ready(cursor.next_n(&mut out[2..])), 1);
    assert_eq!(
        out,
        [Some(d(7)), Some(d(7)), Some(d(7)), Some(d(99)), Some(d(99))]
    );
    assert_eq!(ready(cursor.next_n(&mut out)), 0);
}

struct BatchBlock(Vec<DocId>);
struct BatchBlockIter(<Vec<DocId> as PostingBlockHandle>::Iterator);
impl PostingBlockHandle for BatchBlock {
    type D = DocId;
    type Iterator = BatchBlockIter;
    fn into_iter(self) -> Self::Iterator {
        BatchBlockIter(PostingBlockHandle::into_iter(self.0))
    }
}
impl PostingBlockIter for BatchBlockIter {
    type D = DocId;
    fn document_offset(&self) -> u64 {
        self.0.document_offset()
    }
    fn peek(&mut self) -> Option<DocId> {
        self.0.peek()
    }
    fn next(&mut self) -> Option<DocId> {
        panic!("source must forward block batches")
    }
    fn next_n(&mut self, out: &mut [Option<DocId>]) -> usize {
        let n = out.len().min(1);
        self.0.next_n(&mut out[..n])
    }
    fn advance_batch_in_block(
        &mut self,
        targets: &[DocId],
        out: &mut [Option<AdvanceDoc<DocId>>],
    ) -> usize {
        self.0.advance_batch_in_block(targets, out)
    }
    fn advance(&mut self, _: DocId) -> engine::index::block::AdvanceResult<DocId> {
        panic!("source must forward the storage batch override")
    }
    fn skip(&mut self, n: u64) {
        self.0.skip(n)
    }
}
struct BatchBlocks(usize);
impl<'a> PostingIter<'a> for BatchBlocks {
    type Block = BatchBlock;
    fn block_position(&self) -> u64 {
        self.0 as u64
    }
    async fn next_block(&mut self) -> io::Result<Option<BatchBlock>> {
        self.0 += 1;
        if self.0 == 2 {
            let mut first = true;
            std::future::poll_fn(|cx| {
                if first {
                    first = false;
                    cx.waker().wake_by_ref();
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            })
            .await;
        }
        Ok(match self.0 {
            1 => Some(BatchBlock(vec![d(1), d(3)])),
            2 => Some(BatchBlock(vec![d(5), d(7)])),
            _ => None,
        })
    }
    async fn advance(&mut self, _: DocId) -> io::Result<Option<BatchBlock>> {
        self.next_block().await
    }
}
#[test]
fn source_batches_forward_short_blocks_and_resume_pending_loads() {
    let mut cursor = BatchBlocks(0).into_cursor();
    let mut out = [Some(d(99)); 5];
    assert_eq!(ready(cursor.next_n(&mut out)), 2);
    assert_eq!(
        out,
        [
            Some(d(1)),
            Some(d(3)),
            Some(d(99)),
            Some(d(99)),
            Some(d(99))
        ]
    );
    assert_eq!(ready(cursor.next_n(&mut out[2..])), 2);
    assert_eq!(
        out,
        [Some(d(1)), Some(d(3)), Some(d(5)), Some(d(7)), Some(d(99))]
    );
    assert_eq!(ready(cursor.next_n(&mut out)), 0);
}
#[test]
fn galloping_seeks_match_linear_reference_for_near_far_and_backward_targets() {
    let docs: Vec<DocId> = (1..2049)
        .map(|i| i * i * 3)
        .chain([u32::MAX as u64])
        .map(d)
        .collect();
    let mut iter = PostingBlockHandle::into_iter(docs.clone());
    let mut position = 0;
    for target in [
        1,
        1,
        3,
        2,
        12,
        999,
        1,
        100000,
        100001,
        u32::MAX as u64,
        1,
        u32::MAX as u64,
    ] {
        let start = position;
        let target = d(target);
        while position < docs.len() && docs[position] < target {
            position += 1;
        }
        let result = iter.advance(target);
        assert_eq!(result.skipped, (position - start) as u64);
        match (result.result, docs.get(position)) {
            (AdvanceDoc::Found(id), Some(expected)) => {
                assert_eq!(id, *expected);
                assert_eq!(id, target)
            }
            (AdvanceDoc::NotFound(id), Some(expected)) => {
                assert_eq!(id, *expected);
                assert!(id > target)
            }
            (AdvanceDoc::End, None) => {}
            _ => panic!("incorrect seek result"),
        }
        assert_eq!(iter.peek(), docs.get(position).copied());
    }
}

struct DemandBlocks {
    hint: usize,
    remaining: usize,
    seen: std::rc::Rc<std::cell::RefCell<Vec<usize>>>,
}
impl<'a> PostingIter<'a> for DemandBlocks {
    type Block = Vec<DocId>;
    fn block_position(&self) -> u64 {
        if self.remaining == 0 { 1 } else { 0 }
    }
    fn set_batch_hint(&mut self, n: usize) {
        self.hint = n;
    }
    async fn next_block(&mut self) -> io::Result<Option<Self::Block>> {
        self.seen.borrow_mut().push(self.hint);
        if self.remaining == 0 {
            return Ok(None);
        }
        let n = std::mem::take(&mut self.remaining);
        Ok(Some((1..=n as u64).map(d).collect()))
    }
    async fn advance(&mut self, _: DocId) -> io::Result<Option<Self::Block>> {
        self.next_block().await
    }
}
#[test]
fn limit_constrains_storage_demand_before_read_ahead() {
    let seen = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
    let source = DemandBlocks {
        hint: 0,
        remaining: 512,
        seen: seen.clone(),
    };
    let mut cursor = engine::index::operators::Limit::new(source.into_cursor(), 10);
    let mut out = [None; 4096];
    assert_eq!(ready(cursor.next_n(&mut out)), 10);
    assert_eq!(*seen.borrow(), vec![10]);
    assert_eq!(ready(cursor.next_n(&mut out)), 0);
    assert_eq!(seen.borrow().len(), 1);
}

#[test]
fn source_seeks_forward_batches_to_blocks_and_keep_last_match_unread() {
    let mut cursor = BatchBlocks(0).into_cursor();
    let mut out = std::array::from_fn::<_, 6, _>(|_| None);
    assert_eq!(
        ready(cursor.advance_batch(&const { [d(1), d(2), d(3), d(6), d(5)] }, &mut out)),
        3
    );
    assert!(matches!(out[0], Some(AdvanceDoc::Found(doc0)) if doc0.get() == d(1).get()));
    assert!(matches!(out[1], Some(AdvanceDoc::NotFound(doc0)) if doc0.get() == d(3).get()));
    assert!(matches!(out[2], Some(AdvanceDoc::Found(doc0)) if doc0.get() == d(3).get()));
    assert!(out[3..].iter().all(Option::is_none));
    assert_eq!(
        ready(cursor.advance_batch(&const { [d(6), d(5)] }, &mut out)),
        2
    );
    assert!(matches!(out[0], Some(AdvanceDoc::NotFound(doc0)) if doc0.get() == d(7).get()));
    assert!(matches!(out[1], Some(AdvanceDoc::NotFound(doc0)) if doc0.get() == d(7).get()));
    let mut read = [None];
    assert_eq!(ready(cursor.next_n(&mut read)), 1);
    assert_eq!(read, [Some(d(7))]);
}
