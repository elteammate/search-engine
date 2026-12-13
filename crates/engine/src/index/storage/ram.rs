use std::{marker::PhantomData, sync::Arc};

use crate::{
    core::DocId,
    index::{
        block::{AdvanceDoc, AdvanceResult, PostingBlock, PostingBlockHandle, PostingBlockIter},
        storage::StoredDoc,
    },
};

pub struct UncompressedSliceIter<T, Storage> {
    ids: Storage,
    _doc: PhantomData<fn() -> T>,
    offset: usize,
}

impl<T, Storage> UncompressedSliceIter<T, Storage> {
    pub(crate) fn new(ids: Storage) -> Self {
        Self {
            ids,
            _doc: PhantomData,
            offset: 0,
        }
    }
}

impl<T: StoredDoc, Storage: AsRef<[T]>> PostingBlockIter for UncompressedSliceIter<T, Storage> {
    type D = T::D;

    fn document_offset(&self) -> u64 {
        self.offset as u64
    }

    fn peek(&mut self) -> Option<Self::D> {
        self.ids.as_ref().get(self.offset).map(|d| d.into_step())
    }

    fn next(&mut self) -> Option<Self::D> {
        let id = self.ids.as_ref().get(self.offset)?;
        self.offset += 1;
        Some(id.into_step())
    }

    fn next_n(&mut self, out: &mut [Option<Self::D>]) -> usize {
        let docs = &self.ids.as_ref()[self.offset..];
        let n = docs.len().min(out.len());
        for (slot, doc) in out[..n].iter_mut().zip(&docs[..n]) {
            *slot = Some(doc.into_step());
        }
        self.offset += n;
        n
    }

    fn advance_batch_in_block(
        &mut self,
        targets: &[DocId],
        out: &mut [Option<AdvanceDoc<Self::D>>],
    ) -> usize {
        let ids = self.ids.as_ref();
        let mut offset = self.offset;
        let mut written = 0;
        for (&target, slot) in targets.iter().zip(out.iter_mut()) {
            let tail = &ids[offset..];
            let mut hi = 1usize;
            while hi < tail.len() && tail[hi - 1].doc() < target {
                hi = hi.saturating_mul(2).min(tail.len());
            }
            offset += tail[..hi.min(tail.len())].partition_point(|id| id.doc() < target);
            let Some(doc) = ids.get(offset) else {
                break;
            };
            *slot = Some(if doc.doc() == target {
                AdvanceDoc::Found(doc.into_step())
            } else {
                AdvanceDoc::NotFound(doc.doc())
            });
            written += 1;
        }
        self.offset = offset;
        written
    }

    fn advance(&mut self, target: DocId) -> AdvanceResult<Self::D> {
        let tail = &self.ids.as_ref()[self.offset..];
        // Most operator seeks are at the current ID or only a few IDs ahead.
        // Galloping bounds the search by the distance skipped, not list length.
        let mut hi = 1usize;
        while hi < tail.len() && tail[hi - 1].doc() < target {
            hi = hi.saturating_mul(2).min(tail.len());
        }
        let skipped = tail[..hi.min(tail.len())].partition_point(|id| id.doc() < target);
        self.offset += skipped;
        let result = match self.ids.as_ref().get(self.offset) {
            Some(doc) if doc.doc() == target => AdvanceDoc::Found(doc.into_step()),
            Some(doc) => AdvanceDoc::NotFound(doc.doc()),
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

impl<T: StoredDoc> PostingBlock for [T] {
    type D = T::D;
    type Iterator<'a>
        = UncompressedSliceIter<T, &'a [T]>
    where
        Self: 'a;

    fn iter(&self) -> Self::Iterator<'_> {
        return UncompressedSliceIter {
            ids: self,
            _doc: PhantomData,
            offset: 0,
        };
    }

    fn len(&self) -> u64 {
        (self as &[_]).len() as u64
    }
}

// The cursor owns these handles, keeping loaded storage alive until dropped.
impl<T: StoredDoc> PostingBlockHandle for Arc<[T]> {
    type D = T::D;
    type Iterator = UncompressedSliceIter<T, Self>;

    fn into_iter(self) -> Self::Iterator {
        UncompressedSliceIter {
            ids: self,
            offset: 0,
            _doc: PhantomData,
        }
    }
}

impl<T: StoredDoc> PostingBlockHandle for Vec<T> {
    type D = T::D;
    type Iterator = UncompressedSliceIter<T, Self>;

    fn into_iter(self) -> Self::Iterator {
        UncompressedSliceIter {
            ids: self,
            offset: 0,
            _doc: PhantomData,
        }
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
