use crate::{
    core::DocId,
    index::{
        block_iter::{AdvanceDoc, AdvanceResult, PostingBlock, PostingBlockIter},
        storage::StoredDoc,
    },
};

pub struct UncompressedSliceIter<'a, T> {
    ids: &'a [T],
}

impl<T: StoredDoc> PostingBlockIter for UncompressedSliceIter<'_, T> {
    type D = T::D;

    fn peek(&mut self) -> Option<Self::D> {
        self.ids.first().map(|d| d.into_step())
    }

    fn next(&mut self) -> Option<Self::D> {
        let (id, rest) = self.ids.split_first()?;
        self.ids = rest;
        Some(id.into_step())
    }

    fn advance(&mut self, target: DocId) -> AdvanceResult<Self::D> {
        match self.ids.binary_search_by_key(&target, |id| id.doc()) {
            Ok(i) => {
                self.ids = &self.ids[i..];
                // SAFETY: we know that the index is valid
                let doc = self.ids.first().unwrap().into_step();
                AdvanceResult {
                    skipped: i as u64,
                    result: AdvanceDoc::Found(doc),
                }
            }

            Err(i) => {
                self.ids = &self.ids[i..];
                let result = if let Some(d) = self.ids.first() {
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
        if num as usize > self.ids.len() {
            self.ids = &[];
        } else {
            self.ids = &self.ids[num as usize..];
        }
    }
}

impl<T: StoredDoc + Send + Sync> PostingBlock for &[T] {
    type D = T::D;
    type Iterator<'a>
        = UncompressedSliceIter<'a, T>
    where
        Self: 'a;

    fn iter(&self) -> Self::Iterator<'_> {
        return UncompressedSliceIter { ids: self };
    }

    fn len(&self) -> u64 {
        (self as &[_]).len() as u64
    }
}
