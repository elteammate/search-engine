use crate::{
    core::DocId,
    index::{
        block_iter::{AdvanceDoc, AdvanceResult, PostingBlock, PostingBlockIter},
        storage::StoredDoc,
    },
};

pub struct UncompressedSliceIter<'a, T> {
    ids: &'a [T],
    offset: usize,
}

impl<T: StoredDoc> PostingBlockIter for UncompressedSliceIter<'_, T> {
    type D = T::D;

    fn document_offset(&self) -> u64 {
        self.offset as u64
    }

    fn peek(&mut self) -> Option<Self::D> {
        self.ids.get(self.offset).map(|d| d.into_step())
    }

    fn next(&mut self) -> Option<Self::D> {
        let id = self.ids.get(self.offset)?;
        self.offset += 1;
        Some(id.into_step())
    }

    fn advance(&mut self, target: DocId) -> AdvanceResult<Self::D> {
        match self.ids[self.offset..].binary_search_by_key(&target, |id| id.doc()) {
            Ok(i) => {
                self.offset += i;
                // SAFETY: we know that the index is valid
                let doc = self.ids[self.offset].into_step();
                AdvanceResult {
                    skipped: i as u64,
                    result: AdvanceDoc::Found(doc),
                }
            }

            Err(i) => {
                self.offset += i;
                let result = if let Some(d) = self.ids.get(self.offset) {
                    AdvanceDoc::NotFound(d.doc())
                } else {
                    AdvanceDoc::End
                };

                return AdvanceResult {
                    skipped: i as u64,
                    result,
                };
            }
        }
    }

    fn skip(&mut self, num: u64) {
        self.offset += num.min((self.ids.len() - self.offset) as u64) as usize;
    }
}

impl<T: StoredDoc + Send + Sync> PostingBlock for &[T] {
    type D = T::D;
    type Iterator<'a>
        = UncompressedSliceIter<'a, T>
    where
        Self: 'a;

    fn iter(&self) -> Self::Iterator<'_> {
        return UncompressedSliceIter {
            ids: self,
            offset: 0,
        };
    }

    fn len(&self) -> u64 {
        (self as &[_]).len() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_offset_tracks_all_cursor_operations() {
        let block: &[DocId] = &[1, 3, 5, 7, 9];
        let mut iter = PostingBlock::iter(&block);
        assert_eq!(iter.document_offset(), 0);
        assert_eq!(iter.peek(), Some(1));
        assert_eq!(iter.document_offset(), 0);
        assert_eq!(iter.next(), Some(1));
        assert_eq!(iter.document_offset(), 1);
        assert!(matches!(iter.advance(5).result, AdvanceDoc::Found(5)));
        assert_eq!(iter.document_offset(), 2);
        assert!(matches!(iter.advance(6).result, AdvanceDoc::NotFound(7)));
        assert_eq!(iter.document_offset(), 3);
        iter.skip(0);
        assert_eq!(iter.document_offset(), 3);
        iter.skip(1);
        assert_eq!(iter.document_offset(), 4);
        iter.skip(u64::MAX);
        assert_eq!(iter.document_offset(), 5);
        assert_eq!(iter.next(), None);
        assert!(matches!(iter.advance(0).result, AdvanceDoc::End));
        assert_eq!(iter.document_offset(), 5);

        let mut iter = PostingBlock::iter(&block);
        assert!(matches!(iter.advance(10).result, AdvanceDoc::End));
        assert_eq!(iter.document_offset(), 5);
    }
}
