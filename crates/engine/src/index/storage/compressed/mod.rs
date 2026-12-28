//! Lazy Monoio reads of four-byte short lists and SIMD model/delta pages.
use crate::{
    core::DocId,
    index::{
        block::PostingBlockHandle,
        source::{PostingIter, PostingIterSkipSpans, PostingSource, PostingSourceSkipSpans},
        storage::{
            learned::{Block, BlockIter},
            pages::PageWindow,
            s_tree::STree,
        },
    },
};
use monoio::fs::File;
use std::{io, rc::Rc, sync::Arc};

pub struct CompressedSource {
    file: Rc<File>,
    offset: u64,
    docs: u64,
    blocks: u64,
    short: bool,
    docs_per_block: usize,
    maxima: Option<Arc<STree>>,
}

impl CompressedSource {
    /// The loader validates physical ranges before binding sources.
    pub(crate) fn new(
        file: Rc<File>,
        offset: u64,
        docs: u64,
        blocks: u64,
        short: bool,
        maxima: Option<Arc<STree>>,
    ) -> Self {
        Self {
            file,
            offset,
            docs,
            blocks,
            short,
            docs_per_block: (docs / blocks.max(1)).max(1) as usize,
            maxima,
        }
    }
}

pub struct OwnedBlock(Rc<Block>);

impl PostingBlockHandle for OwnedBlock {
    type D = DocId;
    type Iterator = BlockIter<Rc<Block>>;
    fn into_iter(self) -> Self::Iterator {
        BlockIter::new(self.0)
    }
}

pub struct Iter<'a> {
    source: &'a CompressedSource,
    position: u64,
    window: PageWindow,
}

impl PostingSource for CompressedSource {
    type D = DocId;
    type Iterator<'a> = Iter<'a>;
    fn posting_iter(&self) -> Iter<'_> {
        Iter {
            source: self,
            position: 0,
            window: PageWindow::default(),
        }
    }

    fn num_docs(&self) -> u64 {
        self.docs
    }

    fn num_blocks(&self) -> u64 {
        self.blocks
    }
}

impl<'a> PostingSourceSkipSpans<'a> for CompressedSource {
    fn num_skip_spans(&self) -> u64 {
        self.blocks
    }
}

impl<'a> PostingIter<'a> for Iter<'a> {
    type Block = OwnedBlock;
    fn block_position(&self) -> u64 {
        self.position
    }

    fn set_batch_hint(&mut self, documents: usize) {
        self.window.demand = documents;
    }

    async fn next_block(&mut self) -> io::Result<Option<OwnedBlock>> {
        if self.position == self.source.blocks {
            return Ok(None);
        }

        let page = if self.source.short {
            let (result, bytes) = self
                .source
                .file
                .read_exact_at(vec![0; self.source.docs as usize * 4], self.source.offset)
                .await;
            result?;
            Block::decode_short(bytes, self.source.docs as usize)
        } else {
            let page = self
                .window
                .page(
                    &self.source.file,
                    self.source.offset,
                    self.position,
                    self.source.blocks,
                    self.source.docs_per_block,
                )
                .await?;
            Block::decode(page)
        };
        self.position += 1;
        Ok(Some(OwnedBlock(Rc::new(page))))
    }

    async fn advance(&mut self, target: DocId) -> io::Result<Option<OwnedBlock>> {
        if let Some(index) = &self.source.maxima {
            index.skip_before(self, target);
        }
        self.next_block().await
    }
}

impl<'a> PostingIterSkipSpans<'a> for Iter<'a> {
    fn span_position(&self) -> u64 {
        self.position
    }

    fn skip_spans(&mut self, n: u64) {
        let skipped = n.min(self.source.blocks - self.position);
        self.position += skipped;
    }

    async fn advance_in_span(&mut self, _target: DocId) -> io::Result<Option<OwnedBlock>> {
        self.next_block().await
    }
}
