//! Open a complete index once, validate its directory, and construct runtime sources.

use crate::index::format::{
    BLOCK_SIZE, ENTRY_SIZE, MAGIC, MAX_DIRECTORY, MAX_KEY, VERSION, logical_blocks,
};
use crate::index::{
    ii::{InvertedIndex, PostingList, PostingSource as TypedSource},
    storage::seq_docids::SeqDocIdsSource,
};
use monoio::fs::File;
use std::{io, path::Path, rc::Rc};

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}
fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

/// Open the whole index and load all directory entries once. Lists retain shared
/// ownership of the Monoio file; constructing individual iterators does no I/O.
/// Individual iterators use positional reads and independent block positions.
pub async fn open(path: impl AsRef<Path>) -> io::Result<InvertedIndex<'static, String>> {
    let file = Rc::new(File::open(path).await?);
    let file_len = file.metadata().await?.len();
    let (result, header) = file.read_exact_at(vec![0u8; BLOCK_SIZE], 0).await;
    result?;
    if &header[..8] != MAGIC
        || u32_at(&header, 8) != VERSION
        || u32_at(&header, 12) != BLOCK_SIZE as u32
        || header[40..].iter().any(|&b| b != 0)
    {
        return Err(invalid("unsupported or incomplete index header"));
    }
    let offset = u64_at(&header, 16);
    let length = u64_at(&header, 24);
    let count = u64_at(&header, 32);
    if offset < BLOCK_SIZE as u64
        || !offset.is_multiple_of(BLOCK_SIZE as u64)
        || offset.checked_add(length) != Some(file_len)
        || length > MAX_DIRECTORY as u64
        || count > length / ENTRY_SIZE as u64
    {
        return Err(invalid("invalid directory bounds"));
    }
    let (result, directory) = file.read_exact_at(vec![0u8; length as usize], offset).await;
    result?;
    let mut index = InvertedIndex::default();
    let mut pos = 0usize;
    let mut data_end = BLOCK_SIZE as u64;
    for _ in 0..count {
        let entry = directory
            .get(pos..pos + ENTRY_SIZE)
            .ok_or_else(|| invalid("truncated directory entry"))?;
        let key_len = u32_at(entry, 0) as usize;
        if key_len > MAX_KEY || entry[4..16].iter().any(|&b| b != 0) {
            return Err(invalid("unsupported posting kind/codec or key length"));
        }
        let start = u64_at(entry, 16);
        let docs = u64_at(entry, 24);
        let blocks = u64_at(entry, 32);
        let allocated = blocks
            .max(1)
            .checked_mul(BLOCK_SIZE as u64)
            .ok_or_else(|| invalid("posting allocation overflow"))?;
        let end = start
            .checked_add(allocated)
            .ok_or_else(|| invalid("posting offset overflow"))?;
        if start != data_end || blocks != logical_blocks(docs) || end > offset {
            return Err(invalid("invalid posting range or counts"));
        }
        data_end = end;
        pos += ENTRY_SIZE;
        let bytes = directory
            .get(pos..pos + key_len)
            .ok_or_else(|| invalid("truncated key"))?;
        let key = std::str::from_utf8(bytes)
            .map_err(|_| invalid("invalid UTF-8 key"))?
            .to_owned();
        pos += key_len;
        if index.get(&key).is_some() {
            return Err(invalid("duplicate posting key"));
        }
        index.insert(PostingList::new(
            key,
            TypedSource::DocId(Box::new(SeqDocIdsSource::new(file.clone(), start, docs)?)),
        ));
    }
    if pos != directory.len() || data_end != offset {
        return Err(invalid("unaccounted directory or data bytes"));
    }
    Ok(index)
}
