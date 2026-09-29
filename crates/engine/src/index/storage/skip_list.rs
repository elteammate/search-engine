use crate::{
    core::DocId,
    index::iter::{
        DocStep, PostingBlock, PostingBlockIter, PostingIter, PostingSource,
        PostingSourceFixedBlock, PostingSourceSkipSpans, PostingSourceSkipSpansIter,
    },
};

/// A skip-list layer whose index contains the first document of every source
/// skip span, in order. Documents and span boundaries must be strictly ordered.
/// Every index block except the final block has `index.block_size()` entries.
pub struct SkipListStorage<Source, Index> {
    source: Source,
    index: Index,
}

impl<Source, Index> SkipListStorage<Source, Index> {
    pub fn new(source: Source, index: Index) -> Self {
        Self { source, index }
    }

    pub fn posting_iter<'a>(&'a self) -> SkipListStorageIter<'a, Source, Index>
    where
        Source: PostingSourceSkipSpans<'a>,
        Source::Iterator<'a>: PostingSourceSkipSpansIter,
        Index: PostingSourceFixedBlock + 'a,
    {
        let num_spans = self.source.num_skip_spans();
        assert_eq!(self.index.num_docs(), num_spans);
        assert!(num_spans == 0 || self.index.block_size() > 0);
        SkipListStorageIter {
            source: self.source.posting_iter(),
            index: self.index.posting_iter(),
            index_docs: Vec::new(),
            index_block_start: 0,
            index_blocks_consumed: 0,
            index_block_size: self.index.block_size(),
            index_exhausted: num_spans == 0,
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
    // Own only the current index block's IDs. A borrowing block iterator cannot
    // be stored beside the posting iterator that owns its block.
    index_docs: Vec<DocId>,
    index_block_start: u64,
    index_blocks_consumed: u64,
    index_block_size: u64,
    index_exhausted: bool,
    num_spans: u64,
}

impl<'a, Source, Index> SkipListStorageIter<'a, Source, Index>
where
    Source: PostingSource + 'a,
    Index: PostingSource + 'a,
{
    async fn target_span(&mut self, target: DocId) -> u64 {
        loop {
            let upper = self.index_docs.partition_point(|&doc| doc <= target);
            if !self.index_docs.is_empty() {
                if upper == 0 {
                    // The target lies before this block, so retain the previous
                    // span: it may contain the target even across index blocks.
                    return self.index_block_start.saturating_sub(1);
                }
                if upper < self.index_docs.len()
                    || self.index_docs[upper - 1] == target
                    || self.index_exhausted
                {
                    return self.index_block_start + upper as u64 - 1;
                }
            }
            if self.index_exhausted {
                return self.num_spans.saturating_sub(1);
            }

            let (consumed, block) = self.index.advance(target).await;
            self.index_blocks_consumed += consumed;
            let Some(block) = block else {
                self.index_exhausted = true;
                // The index may have consumed its remaining blocks without
                // returning one. All their entries precede the target.
                return self.num_spans.saturating_sub(1);
            };
            assert!(
                consumed > 0,
                "index advance must consume its returned block"
            );
            self.index_block_start = (self.index_blocks_consumed - 1) * self.index_block_size;
            self.index_docs.clear();
            let mut iter = block.iter();
            while let Some(doc) = iter.next() {
                self.index_docs.push(doc.doc());
            }
        }
    }
}

impl<'a, Source, Index> PostingIter for SkipListStorageIter<'a, Source, Index>
where
    Source: PostingSourceSkipSpans<'a>,
    Source::Iterator<'a>: PostingSourceSkipSpansIter,
    Index: PostingSourceFixedBlock + 'a,
{
    type Block = <Source::Iterator<'a> as PostingIter>::Block;

    async fn next_block(&mut self) -> Option<&Self::Block> {
        self.source.next_block().await
    }

    async fn advance(&mut self, target: DocId) -> (u64, Option<&Self::Block>) {
        let current_span = self.source.span_position();
        if current_span >= self.num_spans {
            return (0, None);
        }
        let target_span = self.target_span(target).await;
        let skipped = self
            .source
            .skip_spans(target_span.saturating_sub(current_span));
        let (consumed, block) = self.source.advance_in_span(target).await;
        (skipped + consumed, block)
    }
}
