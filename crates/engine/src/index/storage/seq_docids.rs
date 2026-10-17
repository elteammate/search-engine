//! Runtime access to sequential, uncompressed document-ID blocks.
//! File creation and directory loading belong to `index::builder` and `index::loader`.

use crate::index::format::{BLOCK_SIZE, DOCS_PER_BLOCK, logical_blocks};
use crate::{
    core::DocId,
    index::source::{
        PostingIter, PostingIterSkipSpans, PostingSource, PostingSourceFixedBlock,
        PostingSourceSkipSpans,
    },
};
use monoio::fs::File;
use std::{io, rc::Rc};

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Uncompressed sequential source. Reads happen only when iterated, on the
/// Monoio runtime that opened the file. Sources and cursors are not Send.
pub struct SeqDocIdsSource {
    file: Rc<File>,
    offset: u64,
    docs: u64,
    blocks: u64,
}

impl SeqDocIdsSource {
    /// Construct a list source from an already-open file and directory entry.
    /// This performs no I/O. The loader must validate the allocation against
    /// the file's data region and keep the file immutable while in use.
    pub fn new(file: Rc<File>, offset: u64, docs: u64) -> io::Result<Self> {
        let blocks = logical_blocks(docs);
        let end = blocks
            .max(1)
            .checked_mul(BLOCK_SIZE as u64)
            .and_then(|bytes| offset.checked_add(bytes));
        if offset < BLOCK_SIZE as u64 || !offset.is_multiple_of(BLOCK_SIZE as u64) || end.is_none()
        {
            return Err(invalid("invalid sequential document-ID allocation"));
        }
        Ok(Self {
            file,
            offset,
            docs,
            blocks,
        })
    }
}

impl PostingSource for SeqDocIdsSource {
    type D = DocId;
    type Iterator<'a> = SeqDocIdsIter<'a>;
    fn posting_iter(&self) -> Self::Iterator<'_> {
        SeqDocIdsIter {
            source: self,
            position: 0,
            previous: None,
        }
    }
    fn num_docs(&self) -> u64 {
        self.docs
    }
    fn num_blocks(&self) -> u64 {
        self.blocks
    }
}
impl PostingSourceFixedBlock for SeqDocIdsSource {
    fn block_size(&self) -> u64 {
        DOCS_PER_BLOCK as u64
    }
}

impl<'a> PostingSourceSkipSpans<'a> for SeqDocIdsSource {
    fn num_skip_spans(&self) -> u64 {
        // The reserved allocation of an empty list is not a logical span.
        self.blocks
    }
}

pub struct SeqDocIdsIter<'a> {
    source: &'a SeqDocIdsSource,
    position: u64,
    previous: Option<DocId>,
}

impl<'a> PostingIter<'a> for SeqDocIdsIter<'a> {
    type Block = Vec<DocId>;
    fn block_position(&self) -> u64 {
        self.position
    }
    async fn next_block(&mut self) -> io::Result<Option<Self::Block>> {
        if self.position == self.source.blocks {
            return Ok(None);
        }
        let offset = self.source.offset + self.position * BLOCK_SIZE as u64;
        let (result, bytes) = self
            .source
            .file
            .read_exact_at(vec![0u8; BLOCK_SIZE], offset)
            .await;
        result?;
        let count = (self.source.docs - self.position * DOCS_PER_BLOCK as u64)
            .min(DOCS_PER_BLOCK as u64) as usize;
        let mut docs = Vec::with_capacity(count);
        let mut previous = self.previous;
        for chunk in bytes[..count * 8].chunks_exact(8) {
            let doc = u64::from_le_bytes(chunk.try_into().unwrap());
            if previous.is_some_and(|p| p >= doc) {
                return Err(invalid("unordered or duplicate document IDs"));
            }
            docs.push(doc);
            previous = Some(doc);
        }
        if bytes[count * 8..].iter().any(|&b| b != 0) {
            return Err(invalid("nonzero posting padding"));
        }
        // Commit progress only after the read and validation succeed.
        self.previous = previous;
        self.position += 1;
        Ok(Some(docs))
    }
    async fn advance(&mut self, _: DocId) -> io::Result<Option<Self::Block>> {
        // Conservative sequential candidate: SourceCursor resolves the seek.
        self.next_block().await
    }
}

/// Each logical block is one span, including a partially filled final block.
/// Skipped blocks are neither read nor validated. Ordering checks still compare
/// subsequently read IDs against the last ID actually read by this iterator.
impl<'a> PostingIterSkipSpans<'a> for SeqDocIdsIter<'a> {
    fn span_position(&self) -> u64 {
        self.position
    }

    fn skip_spans(&mut self, num: u64) {
        self.position += num.min(self.source.blocks - self.position);
    }

    async fn advance_in_span(&mut self, _: DocId) -> io::Result<Option<Self::Block>> {
        // This span contains exactly one candidate block, regardless of target.
        self.next_block().await
    }
}
