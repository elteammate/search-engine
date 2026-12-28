//! Runtime access to sequential, uncompressed document-ID blocks.
//! File creation and directory loading belong to `index::builder` and `index::loader`.

use super::{pages::PageWindow, s_tree::STree};
use crate::index::format::{BLOCK_SIZE, DOCS_PER_BLOCK, logical_blocks};
use crate::index::{block::PostingBlockHandle, storage::ram::UncompressedSliceIter};
use crate::{
    core::DocId,
    index::source::{PostingIter, PostingIterSkipSpans, PostingSource, PostingSourceSkipSpans},
};
use monoio::fs::File;
use std::{cell::RefCell, io, rc::Rc, sync::Arc};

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
    maxima: Option<Arc<STree>>,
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
            maxima: None,
        })
    }

    /// Supply one maximum per logical block, in order, from the same file.
    pub fn with_maxima(mut self, maxima: Option<Arc<STree>>) -> io::Result<Self> {
        if maxima
            .as_ref()
            .is_some_and(|tree| tree.len() as u64 != self.blocks)
        {
            return Err(invalid("invalid skip index count"));
        }
        self.maxima = maxima;
        Ok(self)
    }
}

impl PostingSource for SeqDocIdsSource {
    type D = DocId;
    type Iterator<'a> = SeqDocIdsIter<'a>;
    fn posting_iter(&self) -> Self::Iterator<'_> {
        SeqDocIdsIter {
            source: self,
            position: 0,
            window: PageWindow::default(),
            pool: Rc::new(RefCell::new(Vec::new())),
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

impl<'a> PostingSourceSkipSpans<'a> for SeqDocIdsSource {
    fn num_skip_spans(&self) -> u64 {
        // The reserved allocation of an empty list is not a logical span.
        self.blocks
    }
}

pub struct SeqDocIdsIter<'a> {
    source: &'a SeqDocIdsSource,
    position: u64,
    window: PageWindow,
    pool: Rc<RefCell<Vec<Vec<DocId>>>>,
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
            pool.push(std::mem::take(&mut self.docs));
        }
    }
}

impl PostingBlockHandle for SeqDocIdsBlock {
    type D = DocId;
    type Iterator = UncompressedSliceIter<Self>;
    fn into_iter(self) -> Self::Iterator {
        UncompressedSliceIter::new(self)
    }
}

impl<'a> PostingIter<'a> for SeqDocIdsIter<'a> {
    type Block = SeqDocIdsBlock;
    fn set_batch_hint(&mut self, documents: usize) {
        self.window.demand = documents;
    }

    fn block_position(&self) -> u64 {
        self.position
    }

    async fn next_block(&mut self) -> io::Result<Option<Self::Block>> {
        if self.position == self.source.blocks {
            return Ok(None);
        }

        let bytes = self
            .window
            .page(
                &self.source.file,
                self.source.offset,
                self.position,
                self.source.blocks,
                DOCS_PER_BLOCK,
            )
            .await?;
        let count = (self.source.docs - self.position * DOCS_PER_BLOCK as u64)
            .min(DOCS_PER_BLOCK as u64) as usize;
        let pooled = self.pool.borrow_mut().pop();
        #[cfg(test)]
        {
            if pooled.is_none() {
                self.allocations += 1;
            }
        }

        // A recycled full page already has the right length. Only expose
        // it once every slot has been overwritten and checked.
        let mut docs = pooled.unwrap_or_default();
        docs.resize(count, DocId::MIN);
        let words = &bytes.as_chunks::<4>().0[..count];

        for (doc, &word) in docs.iter_mut().zip(words) {
            *doc =
                DocId::new(u32::from_le_bytes(word)).ok_or_else(|| invalid("zero posting ID"))?;
        }
        self.position += 1;
        Ok(Some(SeqDocIdsBlock {
            docs,
            pool: self.pool.clone(),
        }))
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

    async fn advance(&mut self, target: DocId) -> io::Result<Option<Self::Block>> {
        if let Some(maxima) = &self.source.maxima {
            maxima.skip_before(self, target);
        }
        self.next_block().await
    }
}

/// Each logical block is one span, including a partially filled final block.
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
        {
            assert!(value <= u32::MAX as u64);
            crate::core::DocId::new(value as u32).unwrap()
        }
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
            .append(
                "term",
                (1..=(DOCS_PER_BLOCK * 40 + 3) as u64)
                    .map(d)
                    .collect::<Vec<_>>(),
            )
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
    fn corrupt_reused_page_returns_an_error_without_advancing() {
        use std::io::{Seek, SeekFrom, Write};
        let path = Temp::new();
        monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
            .build()
            .unwrap()
            .block_on(async {
                let source = fixture(&path.0).await;
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .open(&path.0)
                    .unwrap();
                file.seek(SeekFrom::Start((BLOCK_SIZE * 2 + 4) as u64))
                    .unwrap();
                file.write_all(&0u32.to_le_bytes()).unwrap();

                let mut iter = source.posting_iter();
                iter.set_batch_hint(2 * DOCS_PER_BLOCK);
                drop(iter.next_block().await.unwrap().unwrap());

                for _ in 0..2 {
                    let error = iter.next_block().await.unwrap_err();
                    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                    assert_eq!(iter.block_position(), 1);
                }
                assert_eq!(iter.window.reads, 1);
            });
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
                assert_eq!(scalar.window.reads, 8);
                assert_eq!(scalar.allocations, 1);
                let mut batched = source.posting_iter();
                batched.set_batch_hint(8 * DOCS_PER_BLOCK);

                for i in 0..8 {
                    let block = batched.next_block().await.unwrap().unwrap();
                    assert_eq!(block[0], d(i * DOCS_PER_BLOCK as u64 + 1));
                    drop(block);
                }
                assert_eq!(batched.window.reads, 1);
                assert_eq!(batched.allocations, 1);
                let raw_capacity = batched.window.bytes.capacity();
                batched.set_batch_hint(usize::MAX);
                drop(batched.next_block().await.unwrap());
                assert_eq!(batched.window.blocks, 16);
                assert!(batched.window.bytes.capacity() >= raw_capacity);
                assert_eq!(batched.position, 9); // Physical read-ahead never consumes logical blocks.
                // Reuse the large allocation for a short final window at EOF.
                batched.skip_spans(31);
                batched.set_batch_hint(8 * DOCS_PER_BLOCK);
                let tail = batched.next_block().await.unwrap().unwrap();
                assert_eq!(tail.as_ref(), &const { [d(40961), d(40962), d(40963)] });
                assert_eq!(batched.window.blocks, 1);
                assert!(batched.next_block().await.unwrap().is_none());
                let mut small = source.posting_iter();
                small.set_batch_hint(10);
                drop(small.next_block().await.unwrap());
                assert_eq!(small.window.blocks, 1);
                let mut held = source.posting_iter();
                let mut blocks = [None, None, None];
                held.next_n(&mut blocks).await.unwrap();
                assert_eq!(held.window.reads, 1);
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
    fn query_reads_trust_payload_ordering() {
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
                file.write_all_at(&1u32.to_le_bytes(), 2 * BLOCK_SIZE as u64 + 4)
                    .unwrap();
                let mut iter = source.posting_iter();
                iter.set_batch_hint(8 * DOCS_PER_BLOCK);
                drop(iter.next_block().await.unwrap());
                assert_eq!(iter.window.reads, 1);
                let block = iter.next_block().await.unwrap().unwrap();
                assert_eq!(block[1], d(1)); // Deliberately unordered payload is trusted.
                assert_eq!(iter.position, 2);
                assert_eq!(iter.next_block().await.unwrap().unwrap()[0], d(2049));
                assert_eq!(iter.window.reads, 1);

                // A small limit does not consume the next block.
                let mut limited = Limit::new(source.posting_iter().into_cursor(), 10);
                let mut out = [None; 4096];
                assert_eq!(limited.next_n(&mut out).await.unwrap(), 10);
                assert_eq!(limited.next_n(&mut out).await.unwrap(), 0);
                assert!(out[10..].iter().all(Option::is_none));
            });
    }
}
