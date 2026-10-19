//! Build immutable index files, without depending on query execution.

use crate::core::DocId;
use crate::index::format::{
    BLOCK_SIZE, DOC_ID_KIND, DOCS_PER_BLOCK, DirectoryEntry, ENTRY_SIZE, Header, MAX_DIRECTORY,
    MAX_KEY, RAW_U64_CODEC, logical_blocks,
};
use monoio::fs::{File, OpenOptions};
use std::{collections::HashSet, io, path::Path};

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

struct Entry {
    key: String,
    offset: u64,
    docs: u64,
    blocks: u64,
    maxima: Vec<DocId>,
}

/// Incremental sequential writer. A failed or cancelled append poisons the
/// writer: discard the unfinished file rather than finishing a partial list.
pub struct DiskIndexWriter {
    file: File,
    offset: u64,
    entries: Vec<Entry>,
    keys: HashSet<String>,
    directory_len: usize,
    poisoned: bool,
}

impl DiskIndexWriter {
    /// Refuses to overwrite an existing file.
    pub async fn create(path: impl AsRef<Path>) -> io::Result<Self> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .await?;
        file.write_all_at(vec![0u8; BLOCK_SIZE], 0).await.0?;
        Ok(Self {
            file,
            offset: BLOCK_SIZE as u64,
            entries: Vec::new(),
            keys: HashSet::new(),
            directory_len: 0,
            poisoned: false,
        })
    }

    /// Stream strictly increasing IDs into one contiguous list allocation.
    /// Document IDs are nonzero; u64::MAX is valid. No full-list buffer is required.
    pub async fn append(
        &mut self,
        key: impl Into<String>,
        docs: impl IntoIterator<Item = DocId>,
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
        let start = self.offset;
        let mut count = 0u64;
        let mut previous = None;
        let mut maxima = Vec::new();
        let mut block = vec![0u8; BLOCK_SIZE];
        for doc in docs {
            if previous.is_some_and(|p| p >= doc) {
                return Err(invalid("document IDs must be strictly increasing"));
            }
            let position = (count % DOCS_PER_BLOCK as u64) as usize * 8;
            block[position..position + 8].copy_from_slice(&doc.get().to_le_bytes());
            count = count
                .checked_add(1)
                .ok_or_else(|| invalid("document count overflow"))?;
            previous = Some(doc);
            if count.is_multiple_of(DOCS_PER_BLOCK as u64) {
                maxima.push(doc);
                if self.directory_len + ENTRY_SIZE + key.len() + maxima.len() * 8 > MAX_DIRECTORY {
                    return Err(invalid("skip directory resource limit exceeded"));
                }
                let next = self
                    .offset
                    .checked_add(BLOCK_SIZE as u64)
                    .ok_or_else(|| invalid("file offset overflow"))?;
                let (result, returned) = self.file.write_all_at(block, self.offset).await;
                result?;
                block = returned;
                block.fill(0);
                self.offset = next;
            }
        }
        if count == 0 || !count.is_multiple_of(DOCS_PER_BLOCK as u64) {
            let next = self
                .offset
                .checked_add(BLOCK_SIZE as u64)
                .ok_or_else(|| invalid("file offset overflow"))?;
            self.file.write_all_at(block, self.offset).await.0?;
            self.offset = next;
        }
        if !count.is_multiple_of(DOCS_PER_BLOCK as u64) {
            maxima.push(previous.unwrap());
        }
        if maxima.len() <= 1 {
            maxima.clear();
        }
        let entry_len = ENTRY_SIZE + key.len() + maxima.len() * 8;
        if self.directory_len + entry_len > MAX_DIRECTORY {
            return Err(invalid("skip directory resource limit exceeded"));
        }
        self.directory_len += entry_len;
        self.keys.insert(key.clone());
        self.entries.push(Entry {
            key,
            offset: start,
            docs: count,
            blocks: logical_blocks(count),
            maxima,
        });
        self.poisoned = false;
        Ok(())
    }

    /// Append the directory, sync it and the data, then write/sync the header.
    /// A successful return means the file is complete; publication is separate.
    pub async fn finish(self) -> io::Result<()> {
        if self.poisoned {
            return Err(invalid("cannot finish an incomplete index"));
        }
        let mut directory = Vec::with_capacity(self.directory_len);
        for entry in &self.entries {
            DirectoryEntry {
                key_len: entry.key.len() as u32,
                posting_kind: DOC_ID_KIND,
                codec: RAW_U64_CODEC,
                offset: entry.offset,
                docs: entry.docs,
                blocks: entry.blocks,
            }
            .encode_into(&mut directory);
            directory.extend_from_slice(entry.key.as_bytes());
            for maximum in &entry.maxima {
                directory.extend_from_slice(&maximum.get().to_le_bytes());
            }
        }
        self.file.write_all_at(directory, self.offset).await.0?;
        self.file.sync_all().await?;
        let header = Header {
            directory_offset: self.offset,
            directory_len: self.directory_len as u64,
            entry_count: self.entries.len() as u64,
        }
        .encode();
        self.file.write_all_at(header, 0).await.0?;
        self.file.sync_all().await?;
        self.file.close().await
    }
}
