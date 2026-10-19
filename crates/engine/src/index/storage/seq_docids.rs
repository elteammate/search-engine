//! Runtime access to sequential, uncompressed document-ID blocks.
//! File creation and directory loading belong to `index::builder` and `index::loader`.

use crate::index::format::{BLOCK_SIZE, DOCS_PER_BLOCK, logical_blocks};
use crate::index::{block::PostingBlockHandle, storage::ram::UncompressedSliceIter};
use crate::{
    core::DocId,
    index::source::{
        PostingIter, PostingIterSkipSpans, PostingSource, PostingSourceFixedBlock,
        PostingSourceSkipSpans,
    },
};
use monoio::{buf::IoBufMut, fs::File};
use std::{cell::RefCell, io, rc::Rc, sync::Arc};

const MAX_READ_BLOCKS: usize = 16;
const MAX_POOLED_BLOCKS: usize = 2;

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
            bytes: Vec::new(),
            window_start: 0,
            window_blocks: 0,
            demand: 1,
            pool: Rc::new(RefCell::new(Vec::new())),
            #[cfg(test)]
            reads: 0,
            #[cfg(test)]
            allocations: 0,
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

/// Immutable block maxima shared by all cursors, held entirely in RAM.
pub struct RamSkipIndex(Arc<[DocId]>);
impl crate::index::block::PostingBlock for RamSkipIndex {
    type D = DocId;
    type Iterator<'a> = UncompressedSliceIter<DocId, &'a [DocId]>;
    fn iter(&self) -> Self::Iterator<'_> {
        UncompressedSliceIter::new(self.0.as_ref())
    }
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
}

/// Sequential postings with a RAM-backed skip list; no per-cursor index copies.
pub struct IndexedSeqDocIdsSource {
    source: SeqDocIdsSource,
    index: RamSkipIndex,
}
impl IndexedSeqDocIdsSource {
    pub fn new(source: SeqDocIdsSource, maxima: Vec<DocId>) -> io::Result<Self> {
        Self::new_shared(source, maxima.into())
    }
    /// Bind immutable, shared block maxima to a runtime-local posting source.
    pub fn new_shared(source: SeqDocIdsSource, maxima: Arc<[DocId]>) -> io::Result<Self> {
        if maxima.len() as u64 != source.blocks || maxima.windows(2).any(|w| w[0] >= w[1]) {
            return Err(invalid("invalid skip index count or ordering"));
        }
        Ok(Self {
            source,
            index: RamSkipIndex(maxima),
        })
    }
}
impl PostingSource for IndexedSeqDocIdsSource {
    type D = DocId;
    type Iterator<'a> = super::skip_list::SkipListStorageIter<'a, SeqDocIdsSource, RamSkipIndex>;
    fn posting_iter(&self) -> Self::Iterator<'_> {
        super::skip_list::SkipListStorageIter::new(&self.source, &self.index)
    }
    fn num_docs(&self) -> u64 {
        self.source.docs
    }
    fn num_blocks(&self) -> u64 {
        self.source.blocks
    }
}

pub struct SeqDocIdsIter<'a> {
    source: &'a SeqDocIdsSource,
    position: u64,
    previous: Option<DocId>,
    bytes: Vec<u8>,
    window_start: u64,
    window_blocks: u64,
    demand: usize,
    pool: Rc<RefCell<Vec<Vec<DocId>>>>,
    #[cfg(test)]
    reads: usize,
    #[cfg(test)]
    allocations: usize,
}

/// An owned block lease. Storage returns to a bounded, iterator-local pool only
/// when the last owner (the block or its consuming cursor) drops it.
#[derive(Debug)]
pub struct SeqDocIdsBlock {
    docs: Vec<DocId>,
    pool: Rc<RefCell<Vec<Vec<DocId>>>>,
}
impl AsRef<[DocId]> for SeqDocIdsBlock {
    fn as_ref(&self) -> &[DocId] {
        &self.docs
    }
}
impl std::ops::Deref for SeqDocIdsBlock {
    type Target = [DocId];
    fn deref(&self) -> &Self::Target {
        &self.docs
    }
}
impl Drop for SeqDocIdsBlock {
    fn drop(&mut self) {
        let mut pool = self.pool.borrow_mut();
        if pool.len() < MAX_POOLED_BLOCKS {
            let mut docs = std::mem::take(&mut self.docs);
            docs.clear();
            pool.push(docs);
        }
    }
}
impl PostingBlockHandle for SeqDocIdsBlock {
    type D = DocId;
    type Iterator = UncompressedSliceIter<DocId, Self>;
    fn into_iter(self) -> Self::Iterator {
        UncompressedSliceIter::new(self)
    }
}

impl<'a> PostingIter<'a> for SeqDocIdsIter<'a> {
    type Block = SeqDocIdsBlock;
    fn set_batch_hint(&mut self, documents: usize) {
        self.demand = documents.max(1);
    }
    fn block_position(&self) -> u64 {
        self.position
    }
    async fn next_block(&mut self) -> io::Result<Option<Self::Block>> {
        if self.position == self.source.blocks {
            return Ok(None);
        }
        if self.position < self.window_start
            || self.position >= self.window_start + self.window_blocks
        {
            let blocks = self
                .demand
                .div_ceil(DOCS_PER_BLOCK)
                .clamp(1, MAX_READ_BLOCKS)
                .min((self.source.blocks - self.position) as usize);
            let offset = self.source.offset + self.position * BLOCK_SIZE as u64;
            let mut bytes = std::mem::take(&mut self.bytes);
            bytes.resize(blocks * BLOCK_SIZE, 0);
            // Cancellation or errors leave no usable read window. Position is
            // committed only after the requested logical block validates.
            self.window_blocks = 0;
            #[cfg(test)]
            {
                self.reads += 1;
            }
            // Monoio uses Vec capacity, not length. Bound the owned slice so a
            // reused larger buffer cannot read beyond this window/list.
            let (result, bytes) = self
                .source
                .file
                .read_exact_at(bytes.slice_mut(..blocks * BLOCK_SIZE), offset)
                .await;
            self.bytes = bytes.into_inner();
            result?;
            self.window_start = self.position;
            self.window_blocks = blocks as u64;
        }
        self.demand = 1;
        let begin = (self.position - self.window_start) as usize * BLOCK_SIZE;
        let bytes = &self.bytes[begin..begin + BLOCK_SIZE];
        let count = (self.source.docs - self.position * DOCS_PER_BLOCK as u64)
            .min(DOCS_PER_BLOCK as u64) as usize;
        let pooled = self.pool.borrow_mut().pop();
        #[cfg(test)]
        {
            if pooled.is_none() {
                self.allocations += 1;
            }
        }
        let mut docs = SeqDocIdsBlock {
            docs: pooled.unwrap_or_else(|| Vec::with_capacity(DOCS_PER_BLOCK)),
            pool: self.pool.clone(),
        };
        let mut previous = self.previous;
        for chunk in bytes[..count * 8].chunks_exact(8) {
            let doc = DocId::new(u64::from_le_bytes(chunk.try_into().unwrap()))
                .ok_or_else(|| invalid("zero document ID"))?;
            if previous.is_some_and(|p| p >= doc) {
                return Err(invalid("unordered or duplicate document IDs"));
            }
            docs.docs.push(doc);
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
    async fn next_n(&mut self, out: &mut [Option<Self::Block>]) -> io::Result<usize> {
        for i in 0..out.len() {
            self.set_batch_hint(out.len().saturating_sub(i).saturating_mul(DOCS_PER_BLOCK));
            let Some(block) = self.next_block().await? else {
                return Ok(i);
            };
            out[i] = Some(block);
        }
        Ok(out.len())
    }
    async fn advance(&mut self, _: DocId) -> io::Result<Option<Self::Block>> {
        // Conservative sequential candidate: SourceCursor resolves the seek.
        self.next_block().await
    }
}

/// Each logical block is one span, including a partially filled final block.
/// Skipped blocks are not validated; a preceding batch read may have prefetched their bytes. Ordering checks still compare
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

#[cfg(test)]
mod tests {
    const fn d(value: u64) -> crate::core::DocId {
        crate::core::DocId::new(value).unwrap()
    }

    use super::*;
    use crate::index::{builder::DiskIndexWriter, cursor::CursorExt, operators::Limit};
    use std::sync::atomic::{AtomicU64, Ordering};
    struct Temp(std::path::PathBuf);
    impl Temp {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let p = std::env::temp_dir().join(format!(
                "seq-batch-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            Self(p)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    async fn fixture(path: &std::path::Path) -> SeqDocIdsSource {
        let mut writer = DiskIndexWriter::create(path).await.unwrap();
        writer
            .append("term", (1..=(DOCS_PER_BLOCK * 40 + 3) as u64).map(d))
            .await
            .unwrap();
        writer.finish().await.unwrap();
        SeqDocIdsSource::new(
            Rc::new(File::open(path).await.unwrap()),
            BLOCK_SIZE as u64,
            (DOCS_PER_BLOCK * 40 + 3) as u64,
        )
        .unwrap()
    }
    #[test]
    fn demand_coalesces_reads_and_recycles_owned_blocks() {
        let path = Temp::new();
        monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
            .build()
            .unwrap()
            .block_on(async {
                let source = fixture(&path.0).await;
                let mut scalar = source.posting_iter();
                for _ in 0..8 {
                    drop(scalar.next_block().await.unwrap().unwrap());
                }
                assert_eq!(scalar.reads, 8);
                assert_eq!(scalar.allocations, 1);
                let mut batched = source.posting_iter();
                batched.set_batch_hint(4096);
                for i in 0..8 {
                    let block = batched.next_block().await.unwrap().unwrap();
                    assert_eq!(block[0], d(i * 512 + 1));
                    drop(block);
                }
                assert_eq!(batched.reads, 1);
                assert_eq!(batched.allocations, 1);
                let raw_capacity = batched.bytes.capacity();
                batched.set_batch_hint(usize::MAX);
                drop(batched.next_block().await.unwrap());
                assert_eq!(batched.window_blocks, 16);
                assert!(batched.bytes.capacity() >= raw_capacity);
                assert_eq!(batched.position, 9); // Physical read-ahead never consumes logical blocks.
                // Reuse the large allocation for a short final window at EOF.
                batched.skip_spans(31);
                batched.set_batch_hint(4096);
                let tail = batched.next_block().await.unwrap().unwrap();
                assert_eq!(tail.as_ref(), &const { [d(20481), d(20482), d(20483)] });
                assert_eq!(batched.window_blocks, 1);
                assert!(batched.next_block().await.unwrap().is_none());
                let mut small = source.posting_iter();
                small.set_batch_hint(10);
                drop(small.next_block().await.unwrap());
                assert_eq!(small.window_blocks, 1);
                let mut held = source.posting_iter();
                let mut blocks = [None, None, None];
                held.next_n(&mut blocks).await.unwrap();
                assert_eq!(held.reads, 1);
                assert_eq!(held.allocations, 3);
                let block = blocks[0].take().unwrap();
                drop(held);
                assert_eq!(block[0], d(1)); // Independent ownership.
                let pool = block.pool.clone();
                drop(block);
                drop(blocks);
                assert_eq!(pool.borrow().len(), MAX_POOLED_BLOCKS);
            });
    }
    #[test]
    fn prefetched_corrupt_blocks_are_validated_only_when_consumed() {
        let path = Temp::new();
        monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
            .build()
            .unwrap()
            .block_on(async {
                let source = fixture(&path.0).await;
                use std::os::unix::fs::FileExt;
                let file = std::fs::OpenOptions::new()
                    .write(true)
                    .open(&path.0)
                    .unwrap();
                file.write_all_at(&[0; 8], 2 * BLOCK_SIZE as u64 + 8)
                    .unwrap();
                let mut iter = source.posting_iter();
                iter.set_batch_hint(4096);
                drop(iter.next_block().await.unwrap());
                assert_eq!(iter.reads, 1);
                assert!(iter.next_block().await.is_err());
                assert_eq!(iter.position, 1);
                iter.skip_spans(1);
                assert_eq!(iter.next_block().await.unwrap().unwrap()[0], d(1025));
                assert_eq!(iter.reads, 1);
                // A small limit must not validate or consume the corrupt next block.
                let mut limited = Limit::new(source.posting_iter().into_cursor(), 10);
                let mut out = [None; 4096];
                assert_eq!(limited.next_n(&mut out).await.unwrap(), 10);
                assert_eq!(limited.next_n(&mut out).await.unwrap(), 0);
                assert!(out[10..].iter().all(Option::is_none));
            });
    }
}
