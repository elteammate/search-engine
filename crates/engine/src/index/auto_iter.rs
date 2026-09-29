use crate::{
    core::DocId,
    index::{
        block_iter::{AdvanceDoc, AdvanceResult, PostingBlock, PostingBlockIter},
        source_iter::{self, PostingIter, PostingIterSkipSpans, PostingSource},
    },
};

pub struct AutoIterator<'a, S: PostingIter<'a>> {
    source_iter: S,
    block_iter: Option<<S::Block as PostingBlock>::Iterator<'a>>,
    _phantom: std::marker::PhantomData<&'a ()>,
}

pub struct AutoAdvanceStats<D> {
    pub num_blocks_loaded: usize,
    pub last_block_result: AdvanceResult<D>,
}

impl<'a, S> AutoIterator<'a, S>
where
    S: PostingIter<'a>,
{
    pub fn new(source_iter: S) -> Self {
        Self {
            source_iter,
            block_iter: None,
            _phantom: std::marker::PhantomData,
        }
    }

    pub async fn next(&mut self) -> Option<<S::Block as PostingBlock>::D> {
        if let Some(block_iter) = self.block_iter.as_mut() {
            if let Some(doc) = block_iter.next() {
                return Some(doc);
            }
        }

        if let Some(block) = self.source_iter.next_block().await {
            self.block_iter = Some(block.iter());
            self.next().await
        } else {
            None
        }
    }

    pub async fn advance_details(
        &mut self,
        target: DocId,
    ) -> AutoAdvanceStats<<S::Block as PostingBlock>::D> {
        todo!();
    }

    pub async fn advance(&mut self, target: DocId) -> AdvanceDoc<<S::Block as PostingBlock>::D> {
        self.advance_details(target).await.last_block_result.result
    }
}

impl<'a, S> AutoIterator<'a, S>
where
    S: PostingIterSkipSpans<'a>,
{
    pub fn skip_spans(&mut self, num: u64) {
        self.source_iter.skip_spans(num);
        self.block_iter = None;
    }
}
