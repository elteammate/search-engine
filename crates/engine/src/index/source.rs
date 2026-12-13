use crate::core::DocId;
use std::io;

use super::block::{DocStep, PostingBlock, PostingBlockHandle};

/// Asynchronous iterator over index blocks, possibly stored on disk.
/// Fetching a block may require I/O. Iterators and their futures may be
/// thread-local; runtime choice belongs to the concrete storage implementation.
/// On a batch error, output may contain a completed prefix; discard the batch
/// and abort traversal. `Ok(None)` means exhaustion, never a storage failure.
pub trait PostingIter<'a> {
    /// The type of the block that is returned by the iterator
    type Block: PostingBlockHandle + 'a;

    /// Flatten this source into a poll-based document cursor. Block loading
    /// remains asynchronous; resident document operations do not box futures.
    fn into_cursor(self) -> super::source_cursor::SourceCursor<'a, Self>
    where
        Self: Sized + 'a,
    {
        super::source_cursor::SourceCursor::new(self)
    }

    /// Zero-based ordinal of the next unread block, or the total number of
    /// blocks when exhausted. Must stay current after every operation.
    fn block_position(&self) -> u64;

    /// Hint the document demand for the next read. May coalesce physical I/O,
    /// but must not advance logical block/span positions or require a full batch.
    /// Implementations must bound read-ahead independently of this value.
    fn set_batch_hint(&mut self, _documents: usize) {}

    /// Get the next block handle and advance the iterator. The handle may
    /// borrow the source or own its storage, independently of this iterator.
    fn next_block(&mut self) -> impl Future<Output = io::Result<Option<Self::Block>>>;

    /// Fill a prefix with block handles, returning its length. Empty output
    /// does no work; unwritten slots are unchanged. This is an overridable
    /// storage operation, allowing implementations to coalesce block I/O.
    /// Dropping this future may leave completed blocks in `out`; cancellation
    /// of an in-flight load follows the scalar iterator's contract.
    fn next_n(
        &mut self,
        out: &mut [Option<Self::Block>],
    ) -> impl Future<Output = io::Result<usize>> {
        async move {
            for (i, slot) in out.iter_mut().enumerate() {
                let Some(block) = self.next_block().await? else {
                    return Ok(i);
                };
                *slot = Some(block);
            }
            Ok(out.len())
        }
    }

    /// Consume one candidate block per target in input order, writing `None`
    /// for exhaustion. Returns the number of targets processed (not blocks).
    /// Processes the smaller slice length; other slots remain unchanged.
    /// As with `advance`, callers must ensure discarding the remaining
    /// documents of each previously returned block is appropriate. These are
    /// candidate blocks, not resolved document seeks. Cancellation is as in
    /// `next_n`; completed results remain in the output buffer.
    fn advance_batch(
        &mut self,
        targets: &[DocId],
        out: &mut [Option<Self::Block>],
    ) -> impl Future<Output = io::Result<usize>> {
        async move {
            for (&target, slot) in targets.iter().zip(out.iter_mut()) {
                *slot = self.advance(target).await?;
            }
            Ok(targets.len().min(out.len()))
        }
    }

    /// Advance the iterator to the next block that MAY contain a document with
    /// id greater than or equal to the target, and advance the iterator to that
    /// block. It MAY return blocks that do not contain any such document.
    /// It is guaranteed to:
    /// 1. Advance the iterator to AT LEAST the next block
    /// 2. Never skip a block whose last document is >= the target.
    ///
    /// Should only be called if block's `advance` is exhausted.
    ///
    /// Returns None only when exhausted. Consumed blocks, including the
    /// returned block, are reflected in `block_position()`.
    fn advance(&mut self, target: DocId) -> impl Future<Output = io::Result<Option<Self::Block>>>;
}

pub trait PostingSource {
    /// Document-step type shared by all cursors and blocks from this source.
    type D: DocStep;

    type Iterator<'a>: PostingIter<'a, Block: PostingBlockHandle<D = Self::D>> + 'a
    where
        Self: 'a;

    /// Create an independent iterator borrowing this source immutably.
    fn posting_iter(&self) -> Self::Iterator<'_>;

    /// Total number of documents in the index.
    fn num_docs(&self) -> u64;

    /// Total number of blocks in the index.
    fn num_blocks(&self) -> u64;
}

pub trait PostingSourceFixedBlock: PostingSource {
    /// Returns the number of elements in the block.
    fn block_size(&self) -> u64;
}

/// Marks that the posting source supports skip spans. A skip span is an
/// arbitrary region of the posting list that can be easily skipped over
/// en mass. For example, a varint encoded list is hard to skip over, so
/// it won't have skip spans. A list of fixed size blocks can be skipped
/// over in blocks, so it will have skip spans.
///
/// The iterator bound applies to the source's borrow lifetime `'a`, allowing
/// sources that themselves contain non-static references.
pub trait PostingSourceSkipSpans<'a>: PostingSource + 'a
where
    Self::Iterator<'a>: PostingIterSkipSpans<'a>,
{
    /// Returns the total number of nonempty skip spans in the source.
    fn num_skip_spans(&self) -> u64;
}

pub trait PostingIterSkipSpans<'a>: PostingIter<'a> {
    /// Batch the scalar span-constrained seek. Each target uses the span at
    /// the start of that individual seek; consuming its last block moves the
    /// next seek to the next span. Returns the processed target count, including
    /// exhausted results, and follows `advance_batch`'s buffer/cancellation rules.
    fn advance_in_span_batch(
        &mut self,
        targets: &[DocId],
        out: &mut [Option<Self::Block>],
    ) -> impl Future<Output = io::Result<usize>> {
        async move {
            for (&target, slot) in targets.iter().zip(out.iter_mut()) {
                *slot = self.advance_in_span(target).await?;
            }
            Ok(targets.len().min(out.len()))
        }
    }

    /// Zero-based span containing the next unread block, or the total number
    /// of spans when exhausted. Must stay current after every operation.
    fn span_position(&self) -> u64;

    /// Skip the remainder of the current span and then subsequent spans.
    /// Clamps at exhaustion and updates both block and span positions.
    /// Skipping zero spans leaves the iterator unchanged.
    fn skip_spans(&mut self, num: u64);

    /// Like `advance`, but cannot leave the span containing the next unread
    /// block. Consumes at least one block unless already exhausted; may return
    /// a block below the target. Updates both block and span positions.
    fn advance_in_span(
        &mut self,
        target: DocId,
    ) -> impl Future<Output = io::Result<Option<Self::Block>>>;
}

/// Iterator over a single block.
pub struct SingleBlockIndexIter<'a, T: PostingBlock> {
    block: Option<&'a T>,
}

impl<T: PostingBlock> PostingSource for T {
    type D = T::D;

    type Iterator<'a>
        = SingleBlockIndexIter<'a, T>
    where
        Self: 'a;

    fn posting_iter(&self) -> Self::Iterator<'_> {
        SingleBlockIndexIter { block: Some(self) }
    }

    fn num_docs(&self) -> u64 {
        self.len()
    }

    fn num_blocks(&self) -> u64 {
        1
    }
}

impl<T: PostingBlock> PostingSourceFixedBlock for T {
    fn block_size(&self) -> u64 {
        self.len()
    }
}

impl<'a, T: PostingBlock + 'a> PostingSourceSkipSpans<'a> for T {
    fn num_skip_spans(&self) -> u64 {
        1
    }
}

impl<'a, T: PostingBlock + 'a> PostingIter<'a> for SingleBlockIndexIter<'a, T> {
    type Block = &'a T;

    fn block_position(&self) -> u64 {
        u64::from(self.block.is_none())
    }

    async fn next_block(&mut self) -> io::Result<Option<Self::Block>> {
        Ok(self.block.take())
    }

    async fn advance(&mut self, _: DocId) -> io::Result<Option<Self::Block>> {
        self.next_block().await
    }
}

impl<'a, T: PostingBlock + 'a> PostingIterSkipSpans<'a> for SingleBlockIndexIter<'a, T> {
    fn span_position(&self) -> u64 {
        self.block_position()
    }

    fn skip_spans(&mut self, num: u64) {
        if num > 0 {
            self.block = None;
        }
    }

    async fn advance_in_span(&mut self, target: DocId) -> io::Result<Option<Self::Block>> {
        self.advance(target).await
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
    use crate::index::block::{PostingBlockIter, tests::OwnedBlock};
    use std::{
        pin::pin,
        task::{Context, Poll, Waker},
    };

    fn ready<T, F: Future<Output = io::Result<T>>>(future: F) -> T {
        let mut future = pin!(future);
        match future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(value) => value.unwrap(),
            Poll::Pending => panic!("in-memory iterator should be ready immediately"),
        }
    }

    #[test]
    fn owned_block_supports_independent_borrowing_iterators() {
        let block = OwnedBlock(vec![d(1), d(3), d(5)]);
        let mut first = block.posting_iter();
        let mut second = block.posting_iter();
        assert!(std::ptr::eq(ready(first.next_block()).unwrap(), &block));
        assert!(ready(first.next_block()).is_none());
        assert!(std::ptr::eq(ready(second.advance(d(1))).unwrap(), &block));
        assert!(ready(second.next_block()).is_none());
        assert!(ready(block.posting_iter().next_block()).is_some());
    }

    #[test]
    fn returned_block_outlives_iterator_and_positions_follow_every_operation() {
        let block = OwnedBlock(vec![d(1), d(3), d(5)]);
        let returned = {
            let mut iter = block.posting_iter();
            assert_eq!((iter.block_position(), iter.span_position()), (0, 0));
            iter.skip_spans(0);
            assert_eq!((iter.block_position(), iter.span_position()), (0, 0));
            let returned = ready(iter.next_block()).unwrap();
            assert_eq!((iter.block_position(), iter.span_position()), (1, 1));
            assert!(ready(iter.advance(d(5))).is_none());
            iter.skip_spans(u64::MAX);
            assert_eq!((iter.block_position(), iter.span_position()), (1, 1));
            returned
        };
        assert_eq!(returned.last(), d(5));

        let mut iter = block.posting_iter();
        assert!(ready(iter.advance(d(3))).is_some());
        assert_eq!((iter.block_position(), iter.span_position()), (1, 1));
        let mut iter = block.posting_iter();
        assert!(ready(iter.advance_in_span(d(3))).is_some());
        assert_eq!((iter.block_position(), iter.span_position()), (1, 1));
        let mut iter = block.posting_iter();
        iter.skip_spans(u64::MAX);
        assert_eq!((iter.block_position(), iter.span_position()), (1, 1));
        assert!(ready(iter.next_block()).is_none());
    }

    #[test]
    fn borrowed_slice_supports_skip_spans_without_static_lifetime() {
        fn skip_one<'a, S: PostingSourceSkipSpans<'a>>(source: &'a S) -> S::Iterator<'a>
        where
            S::Iterator<'a>: PostingIterSkipSpans<'a>,
        {
            let mut iter = source.posting_iter();
            iter.skip_spans(1);
            iter
        }

        let docs = vec![d(1), d(3), d(5)];
        let block = docs.as_slice();
        let mut skipped = skip_one(&block);
        let mut untouched = block.posting_iter();
        assert!(ready(skipped.next_block()).is_none());
        untouched.skip_spans(0);
        let returned = ready(untouched.next_block()).unwrap();
        let mut first = PostingBlock::iter(returned);
        let mut second = PostingBlock::iter(returned);
        assert_eq!(first.next(), Some(d(1)));
        assert_eq!(first.next(), Some(d(3)));
        assert_eq!(second.next(), Some(d(1)));
    }
}
