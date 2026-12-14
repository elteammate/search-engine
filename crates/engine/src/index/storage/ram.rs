use std::sync::Arc;

use crate::{
    core::DocId,
    index::block::{AdvanceDoc, AdvanceResult, PostingBlock, PostingBlockHandle, PostingBlockIter},
};

pub struct UncompressedSliceIter<Storage> {
    ids: Storage,
    offset: usize,
}

impl<Storage> UncompressedSliceIter<Storage> {
    pub(crate) fn new(ids: Storage) -> Self {
        Self { ids, offset: 0 }
    }
}

impl<Storage: AsRef<[DocId]>> PostingBlockIter for UncompressedSliceIter<Storage> {
    type D = DocId;

    fn document_offset(&self) -> u64 {
        self.offset as u64
    }

    fn peek(&mut self) -> Option<Self::D> {
        self.ids.as_ref().get(self.offset).copied()
    }

    fn next(&mut self) -> Option<Self::D> {
        let id = self.ids.as_ref().get(self.offset)?;
        self.offset += 1;
        Some(*id)
    }

    fn next_n(&mut self, out: &mut [Option<Self::D>]) -> usize {
        let docs = &self.ids.as_ref()[self.offset..];
        let n = docs.len().min(out.len());
        for (slot, doc) in out[..n].iter_mut().zip(&docs[..n]) {
            *slot = Some(*doc);
        }
        self.offset += n;
        n
    }

    fn advance(&mut self, target: DocId) -> AdvanceResult<Self::D> {
        let tail = &self.ids.as_ref()[self.offset..];
        // Most operator seeks are at the current ID or only a few IDs ahead.
        // Galloping bounds the search by the distance skipped, not list length.
        let mut hi = 1usize;
        while hi < tail.len() && tail[hi - 1] < target {
            hi = hi.saturating_mul(2).min(tail.len());
        }
        let skipped = tail[..hi.min(tail.len())].partition_point(|id| *id < target);
        self.offset += skipped;
        let result = match self.ids.as_ref().get(self.offset) {
            Some(doc) if *doc == target => AdvanceDoc::Found(*doc),
            Some(doc) => AdvanceDoc::NotFound(*doc),
            None => AdvanceDoc::End,
        };
        AdvanceResult {
            skipped: skipped as u64,
            result,
        }
    }

    fn skip(&mut self, num: u64) {
        self.offset += num.min((self.ids.as_ref().len() - self.offset) as u64) as usize;
    }
}

impl PostingBlock for [DocId] {
    type D = DocId;
    type Iterator<'a> = UncompressedSliceIter<&'a [DocId]>;

    fn iter(&self) -> Self::Iterator<'_> {
        UncompressedSliceIter::new(self)
    }

    fn len(&self) -> u64 {
        self.len() as u64
    }
}

// The cursor owns these handles, keeping loaded storage alive until dropped.
impl PostingBlockHandle for Arc<[DocId]> {
    type D = DocId;
    type Iterator = UncompressedSliceIter<Self>;

    fn into_iter(self) -> Self::Iterator {
        UncompressedSliceIter::new(self)
    }
}

impl PostingBlockHandle for Vec<DocId> {
    type D = DocId;
    type Iterator = UncompressedSliceIter<Self>;

    fn into_iter(self) -> Self::Iterator {
        UncompressedSliceIter::new(self)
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

    #[test]
    fn document_offset_tracks_all_cursor_operations() {
        let block: &[DocId] = &const { [d(1), d(3), d(5), d(7), d(9)] };
        let mut iter = PostingBlock::iter(&block);
        assert_eq!(iter.document_offset(), 0);
        assert_eq!(iter.peek(), Some(d(1)));
        assert_eq!(iter.document_offset(), 0);
        assert_eq!(iter.next(), Some(d(1)));
        assert_eq!(iter.document_offset(), 1);
        assert!(
            matches!(iter.advance(d(5)).result, AdvanceDoc::Found(doc0) if doc0.get() == d(5).get())
        );
        assert_eq!(iter.document_offset(), 2);
        assert!(
            matches!(iter.advance(d(6)).result, AdvanceDoc::NotFound(doc0) if doc0.get() == d(7).get())
        );
        assert_eq!(iter.document_offset(), 3);
        iter.skip(0);
        assert_eq!(iter.document_offset(), 3);
        iter.skip(1);
        assert_eq!(iter.document_offset(), 4);
        iter.skip(u64::MAX);
        assert_eq!(iter.document_offset(), 5);
        assert_eq!(iter.next(), None);
        assert!(matches!(iter.advance(d(1)).result, AdvanceDoc::End));
        assert_eq!(iter.document_offset(), 5);

        let mut iter = PostingBlock::iter(&block);
        assert!(matches!(iter.advance(d(10)).result, AdvanceDoc::End));
        assert_eq!(iter.document_offset(), 5);
    }

    #[test]
    fn borrowed_shared_and_owned_handles_support_independent_cursors() {
        let docs: &[DocId] = &const { [d(1), d(3), d(5)] };
        let mut borrowed = PostingBlockHandle::into_iter(docs);
        assert_eq!(borrowed.next(), Some(d(1)));
        let block: Arc<[DocId]> = Arc::from(docs);
        let mut first = PostingBlockHandle::into_iter(block.clone());
        let mut second = PostingBlockHandle::into_iter(block);
        assert!(
            matches!(first.advance(d(3)).result, AdvanceDoc::Found(doc0) if doc0.get() == d(3).get())
        );
        assert_eq!(first.document_offset(), 1);
        assert_eq!(second.next(), Some(d(1)));
        assert_eq!(first.next(), Some(d(3)));
        let mut owned = PostingBlockHandle::into_iter(Vec::from(docs));
        assert_eq!(owned.next(), Some(d(1)));
        owned.skip(1);
        assert_eq!(owned.next(), Some(d(5)));
    }
}
