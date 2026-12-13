//! Open a complete index once, validate its directory, and construct runtime sources.

use crate::Term;
use crate::core::DocId;
use crate::index::format::*;
use crate::index::storage::{compressed::CompressedSource, s_tree::STree};
use crate::index::{
    ii::{InvertedIndex, PostingList, PostingSource as TypedSource},
    storage::seq_docids::{IndexedSeqDocIdsSource, SeqDocIdsSource},
};
use fst::Streamer;
use monoio::fs::File;
use std::{io, path::Path, rc::Rc, sync::Arc};

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Open the whole index and load all directory entries once. Lists retain shared
/// ownership of the Monoio file; constructing individual iterators does no I/O.
/// Individual iterators use positional reads and independent block positions.
pub async fn open(path: impl AsRef<Path>) -> io::Result<InvertedIndex<'static, Term>> {
    let mut index = InvertedIndex::default();
    open_into(path, &mut index).await?;
    Ok(index)
}

/// Validated immutable directory and skip metadata for one file. Share this
/// object between worker threads; bind file handles inside each worker runtime.
/// The retained OS file pins the opened inode even if its path is replaced.
/// As with ordinary disk sources, the underlying file must not be modified.
pub struct SharedShard {
    file: std::fs::File,
    terms: fst::Map<Vec<u8>>,
    entries: Box<[SharedPosting]>,
}
struct SharedPosting {
    offset: u64,
    docs: u64,
    blocks: u64,
    codec: u32,
    maxima: Option<Arc<STree>>,
}
/// A local Monoio handle with a reference to the shared immutable directory.
/// Sources constructed from it have independent cursors and iterator buffers.
pub struct BoundShard {
    shared: Arc<SharedShard>,
    file: Rc<File>,
}
impl SharedShard {
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn contains_key(&self, key: &str) -> bool {
        self.terms.contains_key(key)
    }
    /// Call on the worker's Monoio runtime. This duplicates an already-open
    /// descriptor, not the directory or skip arrays; positional reads are independent.
    pub fn bind(self: &Arc<Self>) -> io::Result<BoundShard> {
        Ok(BoundShard {
            shared: self.clone(),
            file: Rc::new(File::from_std(self.file.try_clone()?)?),
        })
    }
}
impl BoundShard {
    /// Bind a posting for a plan without cloning its skip array.
    pub fn get(&self, key: &str) -> io::Result<Option<PostingList<'static, Term>>> {
        let Some(slot) = self.shared.terms.get(key) else {
            return Ok(None);
        };
        let entry = &self.shared.entries[slot as usize];
        let source = if entry.codec == RAW_U32_CODEC {
            let raw = SeqDocIdsSource::new(self.file.clone(), entry.offset, entry.docs)?;
            match &entry.maxima {
                Some(maxima) => TypedSource::DocId(Box::new(IndexedSeqDocIdsSource::new_shared(
                    raw,
                    maxima.clone(),
                )?)),
                None => TypedSource::DocId(Box::new(raw)),
            }
        } else {
            TypedSource::DocId(Box::new(CompressedSource::new(
                self.file.clone(),
                entry.offset,
                entry.docs,
                entry.blocks,
                entry.codec == SHORT_U32_CODEC,
                entry.maxima.clone(),
            )))
        };
        Ok(Some(PostingList::new(Term::new(key), source)))
    }
}

/// Compatibility path for a single-runtime index; uses the same validated loader.
pub async fn open_into(
    path: impl AsRef<Path>,
    index: &mut InvertedIndex<'static, Term>,
) -> io::Result<()> {
    let shared = open_shared(path).await?;
    let bound = shared.bind()?;
    let mut stream = shared.terms.stream();
    while let Some((bytes, _)) = stream.next() {
        let key = std::str::from_utf8(bytes).map_err(|_| invalid("invalid UTF-8 key"))?;
        if index.get(key).is_some() {
            return Err(invalid("duplicate posting key"));
        }
        index.insert(bound.get(key)?.unwrap());
    }
    Ok(())
}

/// Read and validate the full directory and skips once, independently of worker
/// runtimes. No posting payloads are read or cached here.
pub async fn open_shared(path: impl AsRef<Path>) -> io::Result<Arc<SharedShard>> {
    let path = path.as_ref();
    let retained_file = std::fs::File::open(path)?;
    let file = File::from_std(retained_file.try_clone()?)?;
    let file_len = file.metadata().await?.len();
    let (result, header) = file.read_exact_at(vec![0u8; BLOCK_SIZE], 0).await;
    result?;
    let Header {
        directory_offset: offset,
        directory_len: length,
        entry_count: count,
        maxima_offset,
        maxima_len,
    } = Header::decode(&header)?;
    if offset < BLOCK_SIZE as u64
        || maxima_offset < BLOCK_SIZE as u64
        || maxima_offset.checked_add(maxima_len) != Some(offset)
        || maxima_len > MAX_MAXIMA as u64
        || offset.checked_add(length) != Some(file_len)
        || length > MAX_DIRECTORY as u64
        || count > length / ENTRY_SIZE as u64
    {
        return Err(invalid("invalid directory bounds"));
    }
    let (result, directory) = file.read_exact_at(vec![0u8; length as usize], offset).await;
    result?;
    let (result, maxima_bytes) = file
        .read_exact_at(vec![0; maxima_len as usize], maxima_offset)
        .await;
    result?;
    let mut entries = Vec::with_capacity(count as usize);
    let mut keys = Vec::with_capacity(count as usize);
    let mut maxima_pos = 0usize;
    let mut pos = 0usize;
    let mut data_end = BLOCK_SIZE as u64;
    for _ in 0..count {
        let entry = directory
            .get(pos..pos + ENTRY_SIZE)
            .ok_or_else(|| invalid("truncated directory entry"))?;
        let entry = DirectoryEntry::decode(entry)?;
        let key_len = entry.key_len as usize;
        if key_len > MAX_KEY {
            return Err(invalid("key length exceeds limit"));
        }
        let start = entry.offset;
        let docs = entry.docs;
        let blocks = entry.blocks;
        let expected_start = if entry.codec == SHORT_U32_CODEC {
            data_end
        } else {
            data_end
                .checked_add(BLOCK_SIZE as u64 - 1)
                .ok_or_else(|| invalid("offset overflow"))?
                / BLOCK_SIZE as u64
                * BLOCK_SIZE as u64
        };
        let end = start
            .checked_add(entry.bytes)
            .ok_or_else(|| invalid("posting offset overflow"))?;
        let valid = match entry.codec {
            RAW_U32_CODEC => {
                blocks == logical_blocks(docs)
                    && blocks.max(1).checked_mul(BLOCK_SIZE as u64) == Some(entry.bytes)
            }
            SHORT_U32_CODEC => {
                docs <= crate::index::storage::learned::SHORT_LIST as u64
                    && blocks == u64::from(docs != 0)
                    && entry.bytes == docs * 4
            }
            LEARNED_CODEC | DELTA_CODEC => {
                docs > crate::index::storage::learned::SHORT_LIST as u64
                    && blocks > 0
                    && blocks <= docs
                    && docs
                        <= blocks
                            .saturating_mul(crate::index::storage::learned::MAX_PAGE_DOCS as u64)
                    && blocks.checked_mul(BLOCK_SIZE as u64) == Some(entry.bytes)
            }
            _ => false,
        };
        if !valid || start != expected_start || end > maxima_offset {
            return Err(invalid("invalid posting range or counts"));
        }
        data_end = end;
        pos += ENTRY_SIZE;
        let bytes = directory
            .get(pos..pos + key_len)
            .ok_or_else(|| invalid("truncated key"))?;
        let key = std::str::from_utf8(bytes).map_err(|_| invalid("invalid UTF-8 key"))?;
        pos += key_len;
        keys.push((key, entries.len() as u64));

        if entry.maxima_offset != maxima_pos as u64 {
            return Err(invalid("noncontiguous maxima range"));
        }
        let maxima = if blocks > 1 {
            let size = usize::try_from(blocks)
                .ok()
                .and_then(|n| n.checked_mul(4))
                .ok_or_else(|| invalid("maxima count overflow"))?;
            let end = maxima_pos
                .checked_add(size)
                .ok_or_else(|| invalid("maxima offset overflow"))?;
            let bytes = maxima_bytes
                .get(maxima_pos..end)
                .ok_or_else(|| invalid("truncated maxima region"))?;
            maxima_pos = end;
            let keys = bytes
                .chunks_exact(4)
                .map(|b| {
                    DocId::new(u32::from_le_bytes(b.try_into().unwrap()))
                        .ok_or_else(|| invalid("zero maximum"))
                })
                .collect::<io::Result<Vec<_>>>()?;
            if keys.windows(2).any(|w| w[0] >= w[1]) {
                return Err(invalid("unordered maxima"));
            }
            Some(Arc::new(STree::new(&keys)))
        } else {
            None
        };
        entries.push(SharedPosting {
            offset: start,
            docs,
            blocks,
            codec: entry.codec,
            maxima,
        });
    }
    if pos != directory.len() || data_end != maxima_offset || maxima_pos != maxima_bytes.len() {
        return Err(invalid("unaccounted directory or data bytes"));
    }
    // Borrow keys from the input directory while building; retain no per-key strings.
    // Writers may append in arbitrary order, so sort only these temporary references.
    keys.sort_unstable_by(|a, b| a.0.cmp(b.0));
    let mut terms = fst::MapBuilder::memory();
    for (key, slot) in keys {
        terms
            .insert(key, slot)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    }
    Ok(Arc::new(SharedShard {
        file: retained_file,
        terms: terms.into_map(),
        entries: entries.into_boxed_slice(),
    }))
}
