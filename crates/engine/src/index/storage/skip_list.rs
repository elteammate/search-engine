use crate::{
    core::DocId,
    index::{
        block_iter::{AdvanceDoc, PostingBlock, PostingBlockIter},
        source_iter::{
            PostingIter, PostingSource, PostingSourceFixedBlock, PostingSourceSkipSpans,
            PostingSourceSkipSpansIter,
        },
    },
};

/// A skip-list layer whose index contains the last document of every source
/// skip span, in order. Documents and span boundaries must be strictly ordered.
/// Every index block except the final block has `index.block_size()` entries.
pub struct SkipListStorage<'src, Source, Index> {
    source: &'src Source,
    index: Index,
}

impl<'src, Source, Index> SkipListStorage<'src, Source, Index> {
    /// `index` must contain one entry per source span, obtained from `last()`
    /// on that span's final block.
    pub fn new(source: &'src Source, index: Index) -> Self {
        Self { source, index }
    }

    pub fn posting_iter<'a>(&'a self) -> SkipListStorageIter<'a, Source, Index>
    where
        Source: PostingSourceSkipSpans<'a>,
        Source::Iterator<'a>: PostingSourceSkipSpansIter<'a>,
        Index: PostingSourceFixedBlock + 'a,
    {
        let num_spans = self.source.num_skip_spans();
        assert_eq!(self.index.num_docs(), num_spans);
        assert!(num_spans == 0 || self.index.block_size() > 0);
        SkipListStorageIter {
            source: self.source.posting_iter(),
            index: self.index.posting_iter(),
            index_docs: None,
            index_span: 0,
            index_block_size: self.index.block_size(),
            num_spans,
        }
    }
}

pub struct SkipListStorageIter<'a, Source, Index>
where
    Source: PostingSource + 'a,
    Index: PostingSource + 'a,
{
    source: Source::Iterator<'a>,
    index: Index::Iterator<'a>,
    index_docs:
        Option<<<Index::Iterator<'a> as PostingIter<'a>>::Block as PostingBlock>::Iterator<'a>>,
    // Span corresponding to the next unread entry in index_docs.
    index_span: u64,
    index_block_size: u64,
    num_spans: u64,
}

impl<'a, Source, Index> SkipListStorageIter<'a, Source, Index>
where
    Source: PostingSource + 'a,
    Index: PostingSource + 'a,
{
    async fn target_span(&mut self, target: DocId) -> u64 {
        loop {
            if let Some(docs) = &mut self.index_docs {
                let result = docs.advance(target);
                self.index_span += result.skipped;
                if !matches!(result.result, AdvanceDoc::End) {
                    return self.index_span;
                }
            }

            let Some(block) = self.index.advance(target).await else {
                return self.num_spans;
            };
            self.index_span = (self.index.block_position() - 1) * self.index_block_size;
            self.index_docs = Some(block.iter());
        }
    }
}

impl<'a, Source, Index> PostingIter<'a> for SkipListStorageIter<'a, Source, Index>
where
    Source: PostingSourceSkipSpans<'a>,
    Source::Iterator<'a>: PostingSourceSkipSpansIter<'a>,
    Index: PostingSourceFixedBlock + 'a,
{
    type Block = <Source::Iterator<'a> as PostingIter<'a>>::Block;

    fn block_position(&self) -> u64 {
        self.source.block_position()
    }

    async fn next_block(&mut self) -> Option<&'a Self::Block> {
        self.source.next_block().await
    }

    async fn advance(&mut self, target: DocId) -> Option<&'a Self::Block> {
        let current_span = self.source.span_position();
        if current_span >= self.num_spans {
            return None;
        }
        let target_span = self.target_span(target).await;
        self.source
            .skip_spans(target_span.saturating_sub(current_span));
        self.source.advance_in_span(target).await
    }
}

impl<'a, Source, Index> PostingSourceSkipSpansIter<'a> for SkipListStorageIter<'a, Source, Index>
where
    Source: PostingSourceSkipSpans<'a>,
    Source::Iterator<'a>: PostingSourceSkipSpansIter<'a>,
    Index: PostingSourceFixedBlock + 'a,
{
    fn span_position(&self) -> u64 {
        self.source.span_position()
    }

    fn skip_spans(&mut self, num: u64) {
        self.source.skip_spans(num);
    }

    async fn advance_in_span(&mut self, target: DocId) -> Option<&'a Self::Block> {
        self.source.advance_in_span(target).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        pin::pin,
        task::{Context, Poll, Waker},
    };

    struct TestSource<'d> {
        blocks: Vec<&'d [DocId]>,
        span_ends: Vec<usize>,
        block_size: u64,
        seek: bool,
    }

    struct TestIter<'a, 'd> {
        source: &'a TestSource<'d>,
        position: usize,
    }

    impl<'d> PostingSource for TestSource<'d> {
        type Iterator<'a>
            = TestIter<'a, 'd>
        where
            Self: 'a;

        fn posting_iter(&self) -> Self::Iterator<'_> {
            TestIter {
                source: self,
                position: 0,
            }
        }

        fn num_docs(&self) -> u64 {
            self.blocks.iter().map(|block| block.len() as u64).sum()
        }

        fn num_blocks(&self) -> u64 {
            self.blocks.len() as u64
        }
    }

    impl PostingSourceFixedBlock for TestSource<'_> {
        fn block_size(&self) -> u64 {
            self.block_size
        }
    }

    impl<'a, 'd: 'a> PostingSourceSkipSpans<'a> for TestSource<'d> {
        fn num_skip_spans(&self) -> u64 {
            self.span_ends.len() as u64
        }
    }

    impl<'a, 'd: 'a> PostingIter<'a> for TestIter<'a, 'd> {
        type Block = &'d [DocId];

        fn block_position(&self) -> u64 {
            self.position as u64
        }

        async fn next_block(&mut self) -> Option<&'a Self::Block> {
            let block = self.source.blocks.get(self.position)?;
            self.position += 1;
            Some(block)
        }

        async fn advance(&mut self, target: DocId) -> Option<&'a Self::Block> {
            if self.source.seek {
                while let Some(block) = self.source.blocks.get(self.position) {
                    if PostingBlock::last(block) >= target {
                        break;
                    }
                    self.position += 1;
                }
            }
            self.next_block().await
        }
    }

    impl<'a, 'd: 'a> PostingSourceSkipSpansIter<'a> for TestIter<'a, 'd> {
        fn span_position(&self) -> u64 {
            self.source
                .span_ends
                .partition_point(|&end| end <= self.position) as u64
        }

        fn skip_spans(&mut self, num: u64) {
            if num > 0 {
                let end = self
                    .span_position()
                    .saturating_add(num)
                    .min(self.source.span_ends.len() as u64);
                if end > 0 {
                    self.position = self.source.span_ends[end as usize - 1];
                }
            }
        }

        async fn advance_in_span(&mut self, target: DocId) -> Option<&'a Self::Block> {
            let end = *self.source.span_ends.get(self.span_position() as usize)?;
            while self.position + 1 < end
                && PostingBlock::last(&self.source.blocks[self.position]) < target
            {
                self.position += 1;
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

    fn sample_source() -> TestSource<'static> {
        TestSource {
            blocks: vec![
                &[1, 3],
                &[5, 7],
                &[10, 13],
                &[16, 18],
                &[20, 23],
                &[27, 29],
                &[32, 35],
                &[39, 41],
            ],
            span_ends: vec![2, 3, 5, 6, 8],
            block_size: 2,
            seek: true,
        }
    }

    fn index<'d>(ends: &'d [DocId], seek: bool) -> TestSource<'d> {
        let blocks: Vec<_> = ends.chunks(2).collect();
        TestSource {
            span_ends: (1..=blocks.len()).collect(),
            blocks,
            block_size: 2,
            seek,
        }
    }

    #[test]
    fn span_end_boundaries_work_after_sequential_reads_and_repeated_seeks() {
        let source = sample_source();
        let ends: Vec<_> = source
            .span_ends
            .iter()
            .map(|&end| PostingBlock::last(&source.blocks[end - 1]))
            .collect();
        // Exercise both an index that skips whole blocks and one that returns
        // blocks below the target, including a short final index block.
        for seek in [false, true] {
            let storage = SkipListStorage::new(&source, index(&ends, seek));
            for prefix in 0..=storage.source.blocks.len() {
                for target in 0..=44 {
                    let mut iter = storage.posting_iter();
                    for _ in 0..prefix {
                        ready(iter.next_block()).unwrap();
                    }
                    // Repeat and decrease targets as well as moving forwards.
                    for target in [target, target, target / 2, 44] {
                        let start = iter.block_position() as usize;
                        let expected = (start..storage.source.blocks.len())
                            .find(|&i| PostingBlock::last(&storage.source.blocks[i]) >= target);
                        let block = ready(iter.advance(target));
                        assert_eq!(block.copied(), expected.map(|i| storage.source.blocks[i]));
                        let position = expected.map_or(storage.source.blocks.len(), |i| i + 1);
                        assert_eq!(iter.block_position(), position as u64);
                        assert_eq!(
                            iter.span_position(),
                            storage
                                .source
                                .span_ends
                                .partition_point(|&end| end <= position)
                                as u64
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn positions_and_borrowed_blocks_survive_mixed_operations() {
        let source = sample_source();
        let ends: Vec<_> = source
            .span_ends
            .iter()
            .map(|&end| PostingBlock::last(&source.blocks[end - 1]))
            .collect();
        let storage = SkipListStorage::new(&source, index(&ends, true));
        let returned = {
            let mut iter = storage.posting_iter();
            let first = ready(iter.next_block()).unwrap();
            assert_eq!((iter.block_position(), iter.span_position()), (1, 0));
            iter.skip_spans(0);
            assert_eq!((iter.block_position(), iter.span_position()), (1, 0));
            iter.skip_spans(1);
            assert_eq!((iter.block_position(), iter.span_position()), (2, 1));
            let found = ready(iter.advance(18)).unwrap();
            assert_eq!(*found, &[16, 18]);
            assert_eq!((iter.block_position(), iter.span_position()), (4, 2));
            // Even a target beyond this span must return its final block.
            assert_eq!(*ready(iter.advance_in_span(100)).unwrap(), &[20, 23]);
            assert_eq!((iter.block_position(), iter.span_position()), (5, 3));
            assert_eq!(*ready(iter.next_block()).unwrap(), &[27, 29]);
            assert_eq!((iter.block_position(), iter.span_position()), (6, 4));
            assert_eq!(*ready(iter.advance(0)).unwrap(), &[32, 35]);
            assert_eq!((iter.block_position(), iter.span_position()), (7, 4));
            iter.skip_spans(u64::MAX);
            assert_eq!((iter.block_position(), iter.span_position()), (8, 5));
            assert!(ready(iter.next_block()).is_none());
            assert!(ready(iter.advance(0)).is_none());
            assert!(ready(iter.advance_in_span(0)).is_none());
            assert_eq!((iter.block_position(), iter.span_position()), (8, 5));
            (first, found)
        };
        assert_eq!(*returned.0, &[1, 3]);
        assert_eq!(*returned.1, &[16, 18]);
    }

    #[test]
    fn empty_source_is_exhausted() {
        let source = index(&[], true);
        let storage = SkipListStorage::new(&source, index(&[], true));
        let mut iter = storage.posting_iter();
        assert!(ready(iter.advance(0)).is_none());
        assert!(ready(iter.next_block()).is_none());
        iter.skip_spans(u64::MAX);
        assert_eq!((iter.block_position(), iter.span_position()), (0, 0));
    }
}
