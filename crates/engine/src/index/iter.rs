use std::cmp::Ordering;

use crate::core::DocId;

/// A trait for document ids in the inversed index with additional metadata
/// that can be extracted.
pub trait DocStep: Send {
    fn doc(&self) -> DocId;
}

impl DocStep for DocId {
    fn doc(&self) -> DocId {
        *self
    }
}

/// Index blocks are units of storage in inverted index that can be iterated
/// over synchronously. Blocks cannot be empty.
pub trait PostingBlock: Send + Sync {
    type D: DocStep;
    type Iterator<'a>: PostingBlockIter<D = Self::D> + 'a
    where
        Self: 'a;

    /// Create an independent iterator borrowing this block immutably.
    fn iter(&self) -> Self::Iterator<'_>;

    fn len(&self) -> u64;

    fn last(&self) -> Self::D {
        let mut iter = self.iter();
        iter.skip(self.len() - 1);
        // The block cannot be empty by contract.
        iter.next().unwrap()
    }

    fn first(&self) -> Self::D {
        // SAFETY: The block cannot be empty by contract.
        self.iter().next().unwrap()
    }
}

pub enum AdvanceDoc<D> {
    /// The document was found after advancing.
    Found(D),
    /// The document was not found after advancing. The id of the next document
    /// is returned.
    NotFound(DocId),
    End,
}

pub struct AdvanceResult<D> {
    pub skipped: u64,
    pub result: AdvanceDoc<D>,
}

pub trait PostingBlockIter: Send {
    type D: DocStep;

    /// Check the next document without advancing the iterator.
    fn peek(&mut self) -> Option<Self::D>;

    /// Get the next document and advance the iterator.
    fn next(&mut self) -> Option<Self::D>;

    /// Advance the iterator to the next document that is greater than or equal
    /// to the target. If the document is present, return it. If the document is
    /// not present, return the next document that is greater than the target. If
    /// there is no such document, return None. Advances the iterator to the
    /// found document. May not move the iterator at all.
    fn advance(&mut self, target: DocId) -> AdvanceResult<Self::D> {
        let mut skipped = 0;
        while let Some(doc) = self.peek() {
            let result = match doc.doc().cmp(&target) {
                Ordering::Equal => AdvanceDoc::Found(doc),
                Ordering::Greater => AdvanceDoc::NotFound(doc.doc()),
                Ordering::Less => {
                    self.next();
                    skipped += 1;
                    continue;
                }
            };
            return AdvanceResult { skipped, result };
        }
        AdvanceResult {
            skipped,
            result: AdvanceDoc::End,
        }
    }

    /// Skip over the next `num` items.
    fn skip(&mut self, num: u64) {
        for _ in 0..num {
            self.next();
        }
    }
}

/// Asyncronous iterator over index blocks, possibly stored on disk.
/// Fetching a block may require IO.
pub trait PostingIter<'a>: Send {
    /// The type of the block that is returned by the iterator
    type Block: PostingBlock + 'a;

    /// Zero-based ordinal of the next unread block, or the total number of
    /// blocks when exhausted. Must stay current after every operation.
    fn block_position(&self) -> u64;

    /// Get the next block and advance the iterator. The returned block borrows
    /// the source, independently of the mutable borrow of this iterator.
    fn next_block(&mut self) -> impl Future<Output = Option<&'a Self::Block>> + Send;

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
    fn advance(&mut self, target: DocId) -> impl Future<Output = Option<&'a Self::Block>> + Send;
}

pub trait PostingSource {
    type Iterator<'a>: PostingIter<'a> + 'a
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
    Self::Iterator<'a>: PostingSourceSkipSpansIter<'a>,
{
    /// Returns the total number of nonempty skip spans in the source.
    fn num_skip_spans(&self) -> u64;
}

pub trait PostingSourceSkipSpansIter<'a>: PostingIter<'a> {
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
    ) -> impl Future<Output = Option<&'a Self::Block>> + Send;
}

/// Iterator over a single block.
pub struct SingleBlockIndexIter<'a, T: PostingBlock> {
    block: Option<&'a T>,
}

impl<T: PostingBlock> PostingSource for T {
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
    type Block = T;

    fn block_position(&self) -> u64 {
        u64::from(self.block.is_none())
    }

    async fn next_block(&mut self) -> Option<&'a Self::Block> {
        self.block.take()
    }

    async fn advance(&mut self, _: DocId) -> Option<&'a Self::Block> {
        self.next_block().await
    }
}

impl<'a, T: PostingBlock + 'a> PostingSourceSkipSpansIter<'a> for SingleBlockIndexIter<'a, T> {
    fn span_position(&self) -> u64 {
        self.block_position()
    }

    fn skip_spans(&mut self, num: u64) {
        if num > 0 {
            self.block = None;
        }
    }

    async fn advance_in_span(&mut self, target: DocId) -> Option<&'a Self::Block> {
        self.advance(target).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        pin::pin,
        task::{Context, Poll, Waker},
    };

    struct OwnedBlock(Vec<DocId>);

    struct BorrowedIter<'a>(std::slice::Iter<'a, DocId>);

    impl PostingBlockIter for BorrowedIter<'_> {
        type D = DocId;

        fn peek(&mut self) -> Option<DocId> {
            self.0.as_slice().first().copied()
        }

        fn next(&mut self) -> Option<DocId> {
            self.0.next().copied()
        }
    }

    impl PostingBlock for OwnedBlock {
        type D = DocId;
        type Iterator<'a> = BorrowedIter<'a>;

        fn iter(&self) -> Self::Iterator<'_> {
            BorrowedIter(self.0.as_slice().iter())
        }

        fn len(&self) -> u64 {
            self.0.len() as u64
        }
    }

    fn ready<F: Future>(future: F) -> F::Output {
        let mut future = pin!(future);
        match future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("in-memory iterator should be ready immediately"),
        }
    }

    #[test]
    fn default_advance_counts_only_consumed_documents() {
        let block = OwnedBlock(vec![1, 3, 5]);
        let mut iter = block.iter();
        let result = iter.advance(3);
        assert_eq!(result.skipped, 1);
        assert!(matches!(result.result, AdvanceDoc::Found(3)));
        assert_eq!(iter.peek(), Some(3));
        let result = iter.advance(4);
        assert_eq!(result.skipped, 1);
        assert!(matches!(result.result, AdvanceDoc::NotFound(5)));
        assert_eq!(iter.peek(), Some(5));
        let result = iter.advance(6);
        assert_eq!(result.skipped, 1);
        assert!(matches!(result.result, AdvanceDoc::End));
        let result = iter.advance(6);
        assert_eq!(result.skipped, 0);
        assert!(matches!(result.result, AdvanceDoc::End));
    }

    #[test]
    fn owned_block_supports_independent_borrowing_iterators() {
        let block = OwnedBlock(vec![1, 3, 5]);
        let mut first = block.iter();
        let mut second = block.iter();
        assert_eq!(first.next(), Some(1));
        assert_eq!(first.next(), Some(3));
        assert_eq!(second.next(), Some(1));
        assert_eq!(block.first(), 1);
        assert_eq!(block.last(), 5);
        assert_eq!(OwnedBlock(vec![7]).last(), 7);

        let mut first = block.posting_iter();
        let mut second = block.posting_iter();
        assert!(std::ptr::eq(ready(first.next_block()).unwrap(), &block));
        assert!(ready(first.next_block()).is_none());
        assert!(std::ptr::eq(ready(second.advance(1)).unwrap(), &block));
        assert!(ready(second.next_block()).is_none());
        assert!(ready(block.posting_iter().next_block()).is_some());
    }

    #[test]
    fn returned_block_outlives_iterator_and_positions_follow_every_operation() {
        let block = OwnedBlock(vec![1, 3, 5]);
        let returned = {
            let mut iter = block.posting_iter();
            assert_eq!((iter.block_position(), iter.span_position()), (0, 0));
            iter.skip_spans(0);
            assert_eq!((iter.block_position(), iter.span_position()), (0, 0));
            let returned = ready(iter.next_block()).unwrap();
            assert_eq!((iter.block_position(), iter.span_position()), (1, 1));
            assert!(ready(iter.advance(5)).is_none());
            iter.skip_spans(u64::MAX);
            assert_eq!((iter.block_position(), iter.span_position()), (1, 1));
            returned
        };
        assert_eq!(returned.last(), 5);

        let mut iter = block.posting_iter();
        assert!(ready(iter.advance(3)).is_some());
        assert_eq!((iter.block_position(), iter.span_position()), (1, 1));
        let mut iter = block.posting_iter();
        assert!(ready(iter.advance_in_span(3)).is_some());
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
            S::Iterator<'a>: PostingSourceSkipSpansIter<'a>,
        {
            let mut iter = source.posting_iter();
            iter.skip_spans(1);
            iter
        }

        let docs = vec![1, 3, 5];
        let block = docs.as_slice();
        let mut skipped = skip_one(&block);
        let mut untouched = block.posting_iter();
        assert!(ready(skipped.next_block()).is_none());
        untouched.skip_spans(0);
        let returned = ready(untouched.next_block()).unwrap();
        let mut first = PostingBlock::iter(returned);
        let mut second = PostingBlock::iter(returned);
        assert_eq!(first.next(), Some(1));
        assert_eq!(first.next(), Some(3));
        assert_eq!(second.next(), Some(1));
    }
}
