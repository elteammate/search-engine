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

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(crate) struct OwnedBlock(pub(crate) Vec<DocId>);

    pub(crate) struct BorrowedIter<'a>(std::slice::Iter<'a, DocId>);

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
    }
}
