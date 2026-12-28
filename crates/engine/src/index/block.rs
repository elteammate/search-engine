use std::cmp::Ordering;

use crate::core::DocId;

/// A trait for document ids in the inversed index with additional metadata
/// that can be extracted.
pub trait DocStep {
    fn doc(&self) -> DocId;
}

impl DocStep for DocId {
    fn doc(&self) -> DocId {
        *self
    }
}

/// Index blocks are units of storage in inverted index that can be iterated
/// over synchronously. Blocks cannot be empty.
pub trait PostingBlock {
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

/// A borrowed or owned block handle that transfers its storage lifetime to a
/// cursor. No cloning or reference counting is required for borrowed handles.
pub trait PostingBlockHandle {
    type D: DocStep;
    type Iterator: PostingBlockIter<D = Self::D>;

    fn into_iter(self) -> Self::Iterator;
}

impl<B: PostingBlock + ?Sized> PostingBlock for &B {
    type D = B::D;
    type Iterator<'a>
        = B::Iterator<'a>
    where
        Self: 'a;

    fn iter(&self) -> Self::Iterator<'_> {
        B::iter(*self)
    }

    fn len(&self) -> u64 {
        B::len(*self)
    }
}

impl<'a, B: PostingBlock + ?Sized> PostingBlockHandle for &'a B {
    type D = B::D;
    type Iterator = B::Iterator<'a>;

    fn into_iter(self) -> Self::Iterator {
        self.iter()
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

// Most probes are nearby. Gallop to bracket the target and search only
// the unexamined gap, excluding the two endpoints we have already checked.
#[inline]
pub(crate) fn seek_offset<T: Ord>(tail: &[T], target: T) -> usize {
    let (mut lo, mut hi) = (0, 0);
    while hi < tail.len() && tail[hi] < target {
        lo = hi + 1;
        hi = lo * 2 - 1;
    }
    lo + tail[lo..hi.min(tail.len())].partition_point(|id| *id < target)
}

pub struct AdvanceResult<D> {
    pub skipped: u64,
    pub result: AdvanceDoc<D>,
}

pub trait PostingBlockIter {
    type D: DocStep;

    /// Zero-based offset of the next unread document, or the block's length
    /// when exhausted. Must stay current after next, advance, and skip.
    fn document_offset(&self) -> u64;

    /// Check the next document without advancing the iterator.
    fn peek(&mut self) -> Option<Self::D>;

    /// Get the next document and advance the iterator.
    fn next(&mut self) -> Option<Self::D>;

    /// Fill a prefix of `out`, returning the number of documents consumed.
    /// Empty output is a no-op. Unwritten slots are unchanged. Implementations
    /// may override this method to decode/copy multiple documents at once.
    fn next_n(&mut self, out: &mut [Option<Self::D>]) -> usize {
        for (i, slot) in out.iter_mut().enumerate() {
            let Some(doc) = self.next() else { return i };
            *slot = Some(doc);
        }
        out.len()
    }

    /// Seek once per target, in order, retaining scalar seek semantics and
    /// per-target skip counts. Processes `min(targets.len(), out.len())`
    /// targets, including after exhaustion. Unwritten slots are unchanged.
    fn advance_batch(
        &mut self,
        targets: &[DocId],
        out: &mut [Option<AdvanceResult<Self::D>>],
    ) -> usize {
        for (&target, slot) in targets.iter().zip(out.iter_mut()) {
            *slot = Some(self.advance(target));
        }
        targets.len().min(out.len())
    }

    /// Complete only the target prefix resolved inside this block. Stop before
    /// the first End, leaving its output slot untouched so a source cursor can
    /// load/skip to another block and retry that target. No global End is inferred.
    fn advance_batch_in_block(
        &mut self,
        targets: &[DocId],
        out: &mut [Option<AdvanceDoc<Self::D>>],
    ) -> usize {
        for (i, (&target, slot)) in targets.iter().zip(out.iter_mut()).enumerate() {
            let result = self.advance(target).result;
            if matches!(result, AdvanceDoc::End) {
                return i;
            }
            *slot = Some(result);
        }
        targets.len().min(out.len())
    }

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

#[cfg(test)]
const fn d(value: u64) -> crate::core::DocId {
    assert!(value <= u32::MAX as u64);
    crate::core::DocId::new(value as u32).unwrap()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(crate) struct OwnedBlock(pub(crate) Vec<DocId>);

    pub(crate) struct BorrowedIter<'a>(std::slice::Iter<'a, DocId>, usize);

    impl PostingBlockIter for BorrowedIter<'_> {
        type D = DocId;

        fn document_offset(&self) -> u64 {
            (self.1 - self.0.len()) as u64
        }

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
            BorrowedIter(self.0.as_slice().iter(), self.0.len())
        }

        fn len(&self) -> u64 {
            self.0.len() as u64
        }
    }

    #[test]
    fn default_advance_counts_only_consumed_documents() {
        let block = OwnedBlock(vec![d(1), d(3), d(5)]);
        let mut iter = block.iter();
        assert_eq!(iter.document_offset(), 0);
        let result = iter.advance(d(3));
        assert_eq!(result.skipped, 1);
        assert!(matches!(result.result, AdvanceDoc::Found(doc0) if doc0.get() == d(3).get()));
        assert_eq!(iter.peek(), Some(d(3)));
        assert_eq!(iter.document_offset(), 1);
        let result = iter.advance(d(4));
        assert_eq!(result.skipped, 1);
        assert!(matches!(result.result, AdvanceDoc::NotFound(doc0) if doc0.get() == d(5).get()));
        assert_eq!(iter.peek(), Some(d(5)));
        assert_eq!(iter.document_offset(), 2);
        let result = iter.advance(d(6));
        assert_eq!(result.skipped, 1);
        assert!(matches!(result.result, AdvanceDoc::End));
        assert_eq!(iter.document_offset(), 3);
        let result = iter.advance(d(6));
        assert_eq!(result.skipped, 0);
        assert!(matches!(result.result, AdvanceDoc::End));
        iter.skip(2);
        assert_eq!(iter.document_offset(), 3);
    }

    #[test]
    fn owned_block_supports_independent_borrowing_iterators() {
        let block = OwnedBlock(vec![d(1), d(3), d(5)]);
        let mut first = block.iter();
        let mut second = block.iter();
        assert_eq!(first.next(), Some(d(1)));
        assert_eq!(first.next(), Some(d(3)));
        assert_eq!(second.next(), Some(d(1)));
        assert_eq!(block.first(), d(1));
        assert_eq!(block.last(), d(5));
        assert_eq!(OwnedBlock(vec![d(7)]).last(), d(7));
    }
}
