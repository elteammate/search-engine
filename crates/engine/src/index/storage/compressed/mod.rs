//! Lazy Monoio reads of four-byte short lists and SIMD model/delta pages.
use crate::{
    core::DocId,
    index::{
        block::PostingBlockHandle,
        format::BLOCK_SIZE,
        source::{PostingIter, PostingIterSkipSpans, PostingSource, PostingSourceSkipSpans},
        storage::{
            learned::{Block, BlockIter},
            s_tree::STree,
        },
    },
};
use monoio::{buf::IoBufMut, fs::File};
use std::{io, rc::Rc, sync::Arc};
pub struct CompressedSource {
    file: Rc<File>,
    offset: u64,
    docs: u64,
    blocks: u64,
    short: bool,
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
    bytes: Vec<u8>,
    window_start: u64,
    window_blocks: u64,
    demand: usize,
}
impl PostingSource for CompressedSource {
    type D = DocId;
    type Iterator<'a> = Iter<'a>;
    fn posting_iter(&self) -> Iter<'_> {
        Iter {
            source: self,
            position: 0,
            bytes: Vec::new(),
            window_start: 0,
            window_blocks: 0,
            demand: 1,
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
        self.demand = documents.max(1);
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
            if self.position < self.window_start
                || self.position >= self.window_start + self.window_blocks
            {
                let average = (self.source.docs / self.source.blocks).max(1) as usize;
                let blocks = self
                    .demand
                    .div_ceil(average)
                    .clamp(1, 16)
                    .min((self.source.blocks - self.position) as usize);
                let mut bytes = std::mem::take(&mut self.bytes);
                bytes.resize(blocks * BLOCK_SIZE, 0);
                self.window_blocks = 0;
                let (result, bytes) = self
                    .source
                    .file
                    .read_exact_at(
                        bytes.slice_mut(..blocks * BLOCK_SIZE),
                        self.source.offset + self.position * BLOCK_SIZE as u64,
                    )
                    .await;
                self.bytes = bytes.into_inner();
                result?;
                self.window_start = self.position;
                self.window_blocks = blocks as u64;
            }
            let start = (self.position - self.window_start) as usize * BLOCK_SIZE;
            Block::decode(&self.bytes[start..start + BLOCK_SIZE])
        };
        self.demand = 1;
        self.position += 1;
        Ok(Some(OwnedBlock(Rc::new(page))))
    }
    async fn advance(&mut self, target: DocId) -> io::Result<Option<OwnedBlock>> {
        if let Some(index) = &self.source.maxima {
            let next = self.position.max(index.lower_bound(target.get()) as u64);
            self.position = next;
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
