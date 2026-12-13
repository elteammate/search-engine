use crate::{
    core::DocId,
    index::{
        block::AdvanceDoc,
        source::{
            PostingIter, PostingIterSkipSpans, PostingSource, PostingSourceFixedBlock,
            PostingSourceSkipSpans,
        },
        source_cursor::SourceCursor,
    },
};
use std::io;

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
        Source::Iterator<'a>: PostingIterSkipSpans<'a>,
        Index: PostingSourceFixedBlock + 'a,
    {
        SkipListStorageIter::new(self.source, &self.index)
    }
}

pub struct SkipListStorageIter<'a, Source, Index>
where
    Source: PostingSource + 'a,
    Index: PostingSource + 'a,
{
    source: Source::Iterator<'a>,
    index: SourceCursor<'a, Index::Iterator<'a>>,
    index_block_size: u64,
    num_spans: u64,
}

impl<'a, Source, Index> SkipListStorageIter<'a, Source, Index>
where
    Source: PostingSourceSkipSpans<'a>,
    Source::Iterator<'a>: PostingIterSkipSpans<'a>,
    Index: PostingSourceFixedBlock + 'a,
{
    pub fn new(source: &'a Source, index: &'a Index) -> Self {
        let num_spans = source.num_skip_spans();
        assert_eq!(index.num_docs(), num_spans);
        assert!(num_spans == 0 || index.block_size() > 0);
        SkipListStorageIter {
            source: source.posting_iter(),
            index: SourceCursor::new(index.posting_iter()),
            index_block_size: index.block_size(),
            num_spans,
        }
    }
}

impl<'a, Source, Index> SkipListStorageIter<'a, Source, Index>
where
    Source: PostingSource + 'a,
    Index: PostingSource + 'a,
{
    fn target_span(&mut self, target: DocId) -> impl Future<Output = io::Result<u64>> + '_ {
        std::future::poll_fn(move |cx| {
            use crate::index::cursor::Cursor;
            std::pin::Pin::new(&mut self.index)
                .poll_advance(cx, target)
                .map(|result| {
                    result.map(|result| match result {
                        AdvanceDoc::End => self.num_spans,
                        AdvanceDoc::Found(_) | AdvanceDoc::NotFound(_) => {
                            self.index.block_position() * self.index_block_size
                                + self.index.block_document_offset()
                        }
                    })
                })
        })
    }
}

impl<'a, Source, Index> PostingIter<'a> for SkipListStorageIter<'a, Source, Index>
where
    Source: PostingSourceSkipSpans<'a>,
    Source::Iterator<'a>: PostingIterSkipSpans<'a>,
    Index: PostingSourceFixedBlock + 'a,
{
    type Block = <Source::Iterator<'a> as PostingIter<'a>>::Block;

    fn block_position(&self) -> u64 {
        self.source.block_position()
    }

    fn set_batch_hint(&mut self, documents: usize) {
        self.source.set_batch_hint(documents);
    }

    async fn next_block(&mut self) -> io::Result<Option<Self::Block>> {
        self.source.next_block().await
    }

    async fn advance(&mut self, target: DocId) -> io::Result<Option<Self::Block>> {
        let current_span = self.source.span_position();
        if current_span >= self.num_spans {
            return Ok(None);
        }
        let target_span = self.target_span(target).await?;
        self.source
            .skip_spans(target_span.saturating_sub(current_span));
        self.source.advance_in_span(target).await
    }
}

impl<'a, Source, Index> PostingIterSkipSpans<'a> for SkipListStorageIter<'a, Source, Index>
where
    Source: PostingSourceSkipSpans<'a>,
    Source::Iterator<'a>: PostingIterSkipSpans<'a>,
    Index: PostingSourceFixedBlock + 'a,
{
    fn span_position(&self) -> u64 {
        self.source.span_position()
    }

    fn skip_spans(&mut self, num: u64) {
        self.source.skip_spans(num);
    }

    async fn advance_in_span(&mut self, target: DocId) -> io::Result<Option<Self::Block>> {
        self.source.advance_in_span(target).await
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
    use crate::index::block::PostingBlock;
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
        type D = DocId;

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
        type Block = &'a &'d [DocId];

        fn block_position(&self) -> u64 {
            self.position as u64
        }

        async fn next_block(&mut self) -> io::Result<Option<Self::Block>> {
            let Some(block) = self.source.blocks.get(self.position) else {
                return Ok(None);
            };
            self.position += 1;
            Ok(Some(block))
        }

        async fn advance(&mut self, target: DocId) -> io::Result<Option<Self::Block>> {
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

    impl<'a, 'd: 'a> PostingIterSkipSpans<'a> for TestIter<'a, 'd> {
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

        async fn advance_in_span(&mut self, target: DocId) -> io::Result<Option<Self::Block>> {
            let Some(&end) = self.source.span_ends.get(self.span_position() as usize) else {
                return Ok(None);
            };
            while self.position + 1 < end
                && PostingBlock::last(&self.source.blocks[self.position]) < target
            {
                self.position += 1;
            }
            self.next_block().await
        }
    }

    fn ready<T, F: Future<Output = io::Result<T>>>(future: F) -> T {
        match pin!(future)
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(value) => value.unwrap(),
            Poll::Pending => panic!("in-memory iterator should be ready immediately"),
        }
    }

    fn sample_source() -> TestSource<'static> {
        TestSource {
            blocks: vec![
                &const { [d(1), d(3)] },
                &const { [d(5), d(7)] },
                &const { [d(10), d(13)] },
                &const { [d(16), d(18)] },
                &const { [d(20), d(23)] },
                &const { [d(27), d(29)] },
                &const { [d(32), d(35)] },
                &const { [d(39), d(41)] },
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
                for target in 1..=44 {
                    let mut iter = storage.posting_iter();
                    for _ in 0..prefix {
                        ready(iter.next_block()).unwrap();
                    }
                    // Repeat and decrease targets as well as moving forwards.
                    for target in [target, target, (target / 2).max(1), 44] {
                        let start = iter.block_position() as usize;
                        let expected = (start..storage.source.blocks.len())
                            .find(|&i| PostingBlock::last(&storage.source.blocks[i]) >= d(target));
                        let block = ready(iter.advance(d(target)));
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
            let found = ready(iter.advance(d(18))).unwrap();
            assert_eq!(*found, &const { [d(16), d(18)] });
            assert_eq!((iter.block_position(), iter.span_position()), (4, 2));
            // Even a target beyond this span must return its final block.
            assert_eq!(
                *ready(iter.advance_in_span(d(100))).unwrap(),
                &const { [d(20), d(23)] }
            );
            assert_eq!((iter.block_position(), iter.span_position()), (5, 3));
            assert_eq!(
                *ready(iter.next_block()).unwrap(),
                &const { [d(27), d(29)] }
            );
            assert_eq!((iter.block_position(), iter.span_position()), (6, 4));
            assert_eq!(
                *ready(iter.advance(d(1))).unwrap(),
                &const { [d(32), d(35)] }
            );
            assert_eq!((iter.block_position(), iter.span_position()), (7, 4));
            iter.skip_spans(u64::MAX);
            assert_eq!((iter.block_position(), iter.span_position()), (8, 5));
            assert!(ready(iter.next_block()).is_none());
            assert!(ready(iter.advance(d(1))).is_none());
            assert!(ready(iter.advance_in_span(d(1))).is_none());
            assert_eq!((iter.block_position(), iter.span_position()), (8, 5));
            (first, found)
        };
        assert_eq!(*returned.0, &const { [d(1), d(3)] });
        assert_eq!(*returned.1, &const { [d(16), d(18)] });
    }

    #[test]
    fn empty_source_is_exhausted() {
        let source = index(&[], true);
        let storage = SkipListStorage::new(&source, index(&[], true));
        let mut iter = storage.posting_iter();
        assert!(ready(iter.advance(d(1))).is_none());
        assert!(ready(iter.next_block()).is_none());
        iter.skip_spans(u64::MAX);
        assert_eq!((iter.block_position(), iter.span_position()), (0, 0));
    }
}
