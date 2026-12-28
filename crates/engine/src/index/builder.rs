//! Incremental construction; a failed/cancelled append poisons the writer.
use crate::Term;
use crate::{
    core::DocId,
    index::{
        format::*,
        storage::learned::{Block, Codec, MAX_PAGE_DOCS, SHORT_LIST, words},
    },
};
use monoio::fs::{File, OpenOptions};
use std::{collections::HashSet, io, path::Path};

fn invalid(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
const WRITE_BUFFER: usize = 64 * 1024;

struct Entry {
    key: Term,
    disk: DirectoryEntry,
    maxima: Vec<DocId>,
}

pub struct DiskIndexWriter {
    file: File,
    offset: u64,
    entries: Vec<Entry>,
    keys: HashSet<Term>,
    directory_len: usize,
    maxima_len: usize,
    poisoned: bool,
    codec: Option<Codec>,
    pending: Vec<u8>,
}

impl DiskIndexWriter {
    /// Raw u32 baseline. Compressed production callers use create_compressed.
    pub async fn create(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::create_inner(path, None).await
    }

    pub async fn create_compressed(path: impl AsRef<Path>, codec: Codec) -> io::Result<Self> {
        Self::create_inner(path, Some(codec)).await
    }

    async fn create_inner(path: impl AsRef<Path>, codec: Option<Codec>) -> io::Result<Self> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(crate::publication::destination(path.as_ref())?)
            .await?;
        file.write_all_at(vec![0; BLOCK_SIZE], 0).await.0?;
        Ok(Self {
            file,
            offset: BLOCK_SIZE as u64,
            entries: Vec::new(),
            keys: HashSet::new(),
            directory_len: 0,
            maxima_len: 0,
            poisoned: false,
            codec,
            pending: Vec::with_capacity(WRITE_BUFFER),
        })
    }

    async fn write(&mut self, bytes: Vec<u8>) -> io::Result<()> {
        let end = self
            .offset
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| invalid("offset overflow"))?;
        if self.pending.len() + bytes.len() > WRITE_BUFFER {
            self.flush().await?;
        }

        if bytes.len() >= WRITE_BUFFER {
            self.file.write_all_at(bytes, self.offset).await.0?;
        } else {
            self.pending.extend_from_slice(&bytes);
        }

        self.offset = end;
        Ok(())
    }

    async fn flush(&mut self) -> io::Result<()> {
        if !self.pending.is_empty() {
            let bytes = std::mem::take(&mut self.pending);
            let start = self.offset - bytes.len() as u64;

            // write_all_at uses initialized length, retaining the allocation for reuse.
            let (result, mut bytes) = self.file.write_all_at(bytes, start).await;
            result?;
            bytes.clear();
            self.pending = bytes;
        }

        Ok(())
    }

    async fn align(&mut self) -> io::Result<()> {
        let pad = (BLOCK_SIZE as u64 - self.offset % BLOCK_SIZE as u64) % BLOCK_SIZE as u64;
        self.write(vec![0; pad as usize]).await
    }

    /// Append one materialized, strictly increasing list. The corpus merge
    /// already groups IDs by term and reuses its buffer between calls.
    pub async fn append(
        &mut self,
        key: impl Into<Term>,
        docs: impl AsRef<[DocId]>,
    ) -> io::Result<()> {
        if self.poisoned {
            return Err(invalid("writer has an unfinished append"));
        }

        let key = key.into();
        if key.len() > MAX_KEY || self.directory_len + ENTRY_SIZE + key.len() > MAX_DIRECTORY {
            return Err(invalid("directory resource limit exceeded"));
        }

        if self.keys.contains(&key) {
            return Err(invalid("duplicate posting key"));
        }
        self.poisoned = true;
        let ids = docs.as_ref();

        if ids.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(invalid("document IDs must be strictly increasing"));
        }

        let mut maxima = Vec::new();
        let start;
        let codec;
        let blocks;

        if self.codec.is_some() && ids.len() <= SHORT_LIST {
            start = self.offset;
            codec = SHORT_U32_CODEC;
            blocks = u64::from(!ids.is_empty());
            self.write(words(ids)).await?;
        } else {
            self.align().await?;
            start = self.offset;

            if let Some(selected) = self.codec {
                codec = match selected {
                    Codec::Learned => LEARNED_CODEC,
                    Codec::Delta => DELTA_CODEC,
                };

                // Preserve the original v4 encoder's lookahead boundaries.
                for chunk in ids.chunks(MAX_PAGE_DOCS) {
                    for page in Block::pages(chunk, selected) {
                        maxima.push(page.max);
                        self.check_maxima(maxima.len())?;
                        self.write(page.data).await?;
                    }
                }
            } else {
                codec = RAW_U32_CODEC;
                for chunk in ids.chunks(DOCS_PER_BLOCK) {
                    maxima.push(*chunk.last().unwrap());
                    self.check_maxima(maxima.len())?;
                    let mut page = words(chunk);
                    page.resize(BLOCK_SIZE, 0);
                    self.write(page).await?;
                }

                if ids.is_empty() {
                    // The raw format reserves a page even for an empty list.
                    self.write(vec![0; BLOCK_SIZE]).await?;
                }
            }
            blocks = maxima.len() as u64;
        }

        if maxima.len() <= 1 {
            maxima.clear();
        }

        let maxima_offset = self.maxima_len as u64;
        self.maxima_len += maxima.len() * 4;
        self.directory_len += ENTRY_SIZE + key.len();
        self.keys.insert(key.clone());
        self.entries.push(Entry {
            disk: DirectoryEntry {
                key_len: key.len() as u32,
                posting_kind: DOC_ID_KIND,
                codec,
                offset: start,
                docs: ids.len() as u64,
                blocks,
                bytes: self.offset - start,
                maxima_offset,
            },
            key,
            maxima,
        });
        self.poisoned = false;
        Ok(())
    }

    fn check_maxima(&self, n: usize) -> io::Result<()> {
        if self.maxima_len + n * 4 > MAX_MAXIMA {
            Err(invalid("maxima resource limit exceeded"))
        } else {
            Ok(())
        }
    }

    pub async fn finish(mut self) -> io::Result<()> {
        if self.poisoned {
            return Err(invalid("cannot finish an incomplete index"));
        }

        let maxima_offset = self.offset;
        let mut maxima = Vec::with_capacity(self.maxima_len);
        let mut directory = Vec::with_capacity(self.directory_len);

        for entry in &self.entries {
            entry.disk.encode_into(&mut directory);
            directory.extend_from_slice(entry.key.as_bytes());

            for id in &entry.maxima {
                maxima.extend_from_slice(&id.get().to_le_bytes());
            }
        }
        self.write(maxima).await?;
        let directory_offset = self.offset;
        self.write(directory).await?;
        self.flush().await?;
        self.file.sync_all().await?;
        let header = Header {
            directory_offset,
            directory_len: self.directory_len as u64,
            entry_count: self.entries.len() as u64,
            maxima_offset,
            maxima_len: self.maxima_len as u64,
        }
        .encode();
        self.file.write_all_at(header, 0).await.0?;
        self.file.sync_all().await?;
        self.file.close().await
    }
}
