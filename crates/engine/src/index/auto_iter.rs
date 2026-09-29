use crate::{
    core::DocId,
    index::{
        block_iter::{AdvanceDoc, AdvanceResult, PostingBlockHandle, PostingBlockIter},
        source_iter::{PostingIter, PostingIterSkipSpans},
    },
};

/// Document cursor that loads and seeks across posting blocks automatically.
pub struct AutoIterator<'a, S: PostingIter<'a>> {
    source_iter: S,
    _lifetime: std::marker::PhantomData<&'a ()>,
    block_iter: Option<<S::Block as PostingBlockHandle>::Iterator>,
}

pub struct AutoAdvanceStats<D> {
    /// Blocks returned by the source during this call, excluding blocks skipped
    /// without loading and the block already buffered before the call.
    pub num_blocks_loaded: usize,
    /// Result of the last block-level advance in this call. `skipped` is local
    /// to that attempt, not a total across blocks. If no block was examined,
    /// this is End with zero skipped documents.
    pub last_block_result: AdvanceResult<D>,
}

impl<'a, S> AutoIterator<'a, S>
where
    S: PostingIter<'a>,
{
    pub fn new(source_iter: S) -> Self {
        Self {
            source_iter,
            _lifetime: std::marker::PhantomData,
            block_iter: None,
        }
    }

    /// Zero-based ordinal of the buffered block, or the source's next unread
    /// block when none is buffered. At exhaustion this is the total block count.
    /// A drained block remains buffered until the next read or seek.
    pub fn block_position(&self) -> u64 {
        self.source_iter.block_position() - u64::from(self.block_iter.is_some())
    }

    /// Offset of the next unread document in the buffered block. Equals the
    /// block's length when drained, and zero when no block is buffered.
    pub fn block_document_offset(&self) -> u64 {
        self.block_iter
            .as_ref()
            .map_or(0, PostingBlockIter::document_offset)
    }

    pub async fn next(&mut self) -> Option<<S::Block as PostingBlockHandle>::D> {
        loop {
            if let Some(block_iter) = self.block_iter.as_mut() {
                if let Some(doc) = block_iter.next() {
                    return Some(doc);
                }
            }
            self.block_iter = None;
            let block = self.source_iter.next_block().await?;
            self.block_iter = Some(block.into_iter());
        }
    }

    /// Seek without consuming the matching or next greater document.
    /// Retries when the source returns a block below the target.
    pub async fn advance_details(
        &mut self,
        target: DocId,
    ) -> AutoAdvanceStats<<S::Block as PostingBlockHandle>::D> {
        let mut stats = AutoAdvanceStats {
            num_blocks_loaded: 0,
            last_block_result: AdvanceResult {
                skipped: 0,
                result: AdvanceDoc::End,
            },
        };
        loop {
            if let Some(block_iter) = self.block_iter.as_mut() {
                stats.last_block_result = block_iter.advance(target);
                if !matches!(stats.last_block_result.result, AdvanceDoc::End) {
                    return stats;
                }
            }
            self.block_iter = None;
            let Some(block) = self.source_iter.advance(target).await else {
                return stats;
            };
            stats.num_blocks_loaded += 1;
            self.block_iter = Some(block.into_iter());
        }
    }

    pub async fn advance(
        &mut self,
        target: DocId,
    ) -> AdvanceDoc<<S::Block as PostingBlockHandle>::D> {
        self.advance_details(target).await.last_block_result.result
    }
}

impl<'a, S> AutoIterator<'a, S>
where
    S: PostingIterSkipSpans<'a>,
{
    /// Discard the buffered block and skip spans starting at the source's next
    /// unread block. That block may already belong to the following span.
    /// Skipping zero spans leaves both cursors unchanged.
    pub fn skip_spans(&mut self, num: u64) {
        if num == 0 {
            return;
        }
        self.source_iter.skip_spans(num);
        self.block_iter = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{
        block_iter::{PostingBlock, tests::OwnedBlock},
        source_iter::PostingSource,
    };
    use std::{
        pin::pin,
        task::{Context, Poll, Waker},
    };

    struct Blocks<'a> {
        blocks: &'a [OwnedBlock],
        position: usize,
        seek: bool,
    }

    impl<'a> PostingIter<'a> for Blocks<'a> {
        type Block = &'a OwnedBlock;

        fn block_position(&self) -> u64 {
            self.position as u64
        }

        async fn next_block(&mut self) -> Option<&'a OwnedBlock> {
            let block = self.blocks.get(self.position)?;
            self.position += 1;
            Some(block)
        }

        async fn advance(&mut self, target: DocId) -> Option<&'a OwnedBlock> {
            if self.seek {
                while self
                    .blocks
                    .get(self.position)
                    .is_some_and(|b| b.last() < target)
                {
                    self.position += 1;
                }
            }
            self.next_block().await
        }
    }

    fn ready<F: Future>(future: F) -> F::Output {
        match pin!(future)
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("in-memory iterator should be ready immediately"),
        }
    }

    #[test]
    fn next_crosses_blocks_and_handles_empty_sources() {
        let blocks = [
            OwnedBlock(vec![1, 3]),
            OwnedBlock(vec![5]),
            OwnedBlock(vec![8, 10]),
        ];
        let mut iter = AutoIterator::new(Blocks {
            blocks: &blocks,
            position: 0,
            seek: false,
        });
        for doc in [1, 3, 5, 8, 10] {
            assert_eq!(ready(iter.next()), Some(doc));
        }
        assert_eq!(ready(iter.next()), None);
        assert!(matches!(ready(iter.advance(0)), AdvanceDoc::End));
        let mut empty = AutoIterator::new(Blocks {
            blocks: &[],
            position: 0,
            seek: true,
        });
        let stats = ready(empty.advance_details(0));
        assert_eq!(stats.num_blocks_loaded, 0);
        assert_eq!(stats.last_block_result.skipped, 0);
        assert!(matches!(stats.last_block_result.result, AdvanceDoc::End));
        assert_eq!(ready(empty.next()), None);
    }

    #[test]
    fn advance_retries_lower_blocks_and_does_not_consume_the_result() {
        let blocks = [
            OwnedBlock(vec![1, 3]),
            OwnedBlock(vec![5]),
            OwnedBlock(vec![8, 10]),
        ];
        for seek in [false, true] {
            let mut iter = AutoIterator::new(Blocks {
                blocks: &blocks,
                position: 0,
                seek,
            });
            let stats = ready(iter.advance_details(9));
            assert_eq!(
                (iter.block_position(), iter.block_document_offset()),
                (2, 1)
            );
            assert_eq!(stats.num_blocks_loaded, if seek { 1 } else { 3 });
            assert_eq!(stats.last_block_result.skipped, 1);
            assert!(matches!(
                stats.last_block_result.result,
                AdvanceDoc::NotFound(10)
            ));
            let stats = ready(iter.advance_details(10));
            assert_eq!(
                (iter.block_position(), iter.block_document_offset()),
                (2, 1)
            );
            assert_eq!(stats.num_blocks_loaded, 0);
            assert_eq!(stats.last_block_result.skipped, 0);
            assert!(matches!(
                stats.last_block_result.result,
                AdvanceDoc::Found(10)
            ));
            assert!(matches!(ready(iter.advance(0)), AdvanceDoc::NotFound(10)));
            assert_eq!(ready(iter.next()), Some(10));
            assert_eq!(
                (iter.block_position(), iter.block_document_offset()),
                (2, 2)
            );
            assert_eq!(ready(iter.next()), None);
            assert_eq!(
                (iter.block_position(), iter.block_document_offset()),
                (3, 0)
            );
        }
    }

    #[test]
    fn advance_details_reports_only_the_last_block_attempt() {
        let blocks = [OwnedBlock(vec![1, 3]), OwnedBlock(vec![5, 7, 9])];
        let mut iter = AutoIterator::new(Blocks {
            blocks: &blocks,
            position: 0,
            seek: false,
        });
        assert_eq!(ready(iter.next()), Some(1));
        let stats = ready(iter.advance_details(8));
        assert_eq!(stats.num_blocks_loaded, 1);
        assert_eq!(stats.last_block_result.skipped, 2);
        assert!(matches!(
            stats.last_block_result.result,
            AdvanceDoc::NotFound(9)
        ));
        let stats = ready(iter.advance_details(10));
        assert_eq!(stats.num_blocks_loaded, 0);
        assert_eq!(stats.last_block_result.skipped, 1);
        assert!(matches!(stats.last_block_result.result, AdvanceDoc::End));
        let stats = ready(iter.advance_details(10));
        assert_eq!(stats.last_block_result.skipped, 0);

        let mut iter = AutoIterator::new(Blocks {
            blocks: &blocks,
            position: 0,
            seek: true,
        });
        let stats = ready(iter.advance_details(10));
        assert_eq!(stats.num_blocks_loaded, 0);
        assert_eq!(stats.last_block_result.skipped, 0);
        assert!(matches!(stats.last_block_result.result, AdvanceDoc::End));
    }

    #[test]
    fn skip_zero_preserves_buffer_and_positive_skip_discards_it() {
        let block = OwnedBlock(vec![1, 3, 5]);
        let mut iter = AutoIterator::new(block.posting_iter());
        iter.skip_spans(0);
        assert_eq!(ready(iter.next()), Some(1));
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (0, 1)
        );
        iter.skip_spans(0);
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (0, 1)
        );
        assert_eq!(ready(iter.next()), Some(3));
        iter.skip_spans(1);
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (1, 0)
        );
        assert_eq!(ready(iter.next()), None);
        assert!(matches!(ready(iter.advance(0)), AdvanceDoc::End));
    }

    #[test]
    fn positions_follow_reads_seeks_and_block_transitions() {
        let blocks = [OwnedBlock(vec![1, 3, 5, 7]), OwnedBlock(vec![9, 11])];
        let mut iter = AutoIterator::new(Blocks {
            blocks: &blocks,
            position: 0,
            seek: true,
        });
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (0, 0)
        );
        assert_eq!(ready(iter.next()), Some(1));
        assert!(matches!(ready(iter.advance(5)), AdvanceDoc::Found(5)));
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (0, 2)
        );
        assert!(matches!(ready(iter.advance(7)), AdvanceDoc::Found(7)));
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (0, 3)
        );
        assert_eq!(ready(iter.next()), Some(7));
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (0, 4)
        );
        assert_eq!(ready(iter.next()), Some(9));
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (1, 1)
        );
        assert!(matches!(ready(iter.advance(12)), AdvanceDoc::End));
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (2, 0)
        );

        // Construction can start from an already advanced source cursor.
        let mut iter = AutoIterator::new(Blocks {
            blocks: &blocks,
            position: 1,
            seek: true,
        });
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (1, 0)
        );
        assert!(matches!(ready(iter.advance(12)), AdvanceDoc::End));
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (2, 0)
        );
    }

    struct LoadedBlocks<'a> {
        blocks: &'a [&'a [DocId]],
        position: usize,
        loaded: &'a std::sync::Mutex<Vec<std::sync::Weak<[DocId]>>>,
    }

    impl<'a> PostingIter<'a> for LoadedBlocks<'a> {
        type Block = std::sync::Arc<[DocId]>;

        fn block_position(&self) -> u64 {
            self.position as u64
        }

        async fn next_block(&mut self) -> Option<Self::Block> {
            let docs = *self.blocks.get(self.position)?;
            let block = std::sync::Arc::<[DocId]>::from(docs);
            self.loaded
                .lock()
                .unwrap()
                .push(std::sync::Arc::downgrade(&block));
            self.position += 1;
            Some(block)
        }

        async fn advance(&mut self, _: DocId) -> Option<Self::Block> {
            self.next_block().await
        }
    }

    #[test]
    fn loaded_blocks_are_released_when_replaced_or_cursor_dropped() {
        let loaded = std::sync::Mutex::new(Vec::new());
        let mut iter = AutoIterator::new(LoadedBlocks {
            blocks: &[&[1, 3], &[5, 7]],
            position: 0,
            loaded: &loaded,
        });
        assert_eq!(ready(iter.next()), Some(1));
        assert!(loaded.lock().unwrap()[0].upgrade().is_some());
        assert!(matches!(ready(iter.advance(5)), AdvanceDoc::Found(5)));
        assert_eq!(iter.block_position(), 1);
        assert_eq!(iter.block_document_offset(), 0);
        assert!(loaded.lock().unwrap()[0].upgrade().is_none());
        assert!(loaded.lock().unwrap()[1].upgrade().is_some());
        drop(iter);
        assert!(loaded.lock().unwrap()[1].upgrade().is_none());

        let mut iter = AutoIterator::new(LoadedBlocks {
            blocks: &[&[1], &[3]],
            position: 0,
            loaded: &loaded,
        });
        assert_eq!(ready(iter.next()), Some(1));
        assert_eq!(ready(iter.next()), Some(3));
        assert!(loaded.lock().unwrap()[2].upgrade().is_none());
        assert_eq!(ready(iter.next()), None);
        assert!(loaded.lock().unwrap()[3].upgrade().is_none());
    }

    #[test]
    fn loaded_handle_can_outlive_its_source_iterator() {
        let loaded = std::sync::Mutex::new(Vec::new());
        let handle = {
            let mut source = LoadedBlocks {
                blocks: &[&[1, 3]],
                position: 0,
                loaded: &loaded,
            };
            ready(source.next_block()).unwrap()
        };
        let mut cursor = PostingBlockHandle::into_iter(handle);
        assert_eq!(cursor.next(), Some(1));
        assert!(loaded.lock().unwrap()[0].upgrade().is_some());
        drop(cursor);
        assert!(loaded.lock().unwrap()[0].upgrade().is_none());
    }
}
