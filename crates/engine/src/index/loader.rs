//! Open a complete index once, validate its directory, and construct runtime sources.

use crate::index::format::{
    BLOCK_SIZE, ENTRY_SIZE, MAGIC, MAX_DIRECTORY, MAX_KEY, VERSION, logical_blocks,
};
use crate::index::{
    ii::{InvertedIndex, PostingList, PostingSource as TypedSource},
    storage::seq_docids::{IndexedSeqDocIdsSource, SeqDocIdsSource},
};
use monoio::fs::File;
use std::{collections::HashMap, io, path::Path, rc::Rc, sync::Arc};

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
    entries: HashMap<String, SharedPosting>,
}
struct SharedPosting {
    offset: u64,
    docs: u64,
    maxima: Option<Arc<[u64]>>,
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
        self.entries.contains_key(key)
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
    pub fn get(&self, key: &str) -> io::Result<Option<PostingList<'static, String>>> {
        let Some(entry) = self.shared.entries.get(key) else {
            return Ok(None);
        };
        let source = SeqDocIdsSource::new(self.file.clone(), entry.offset, entry.docs)?;
        let source = match &entry.maxima {
            Some(maxima) => TypedSource::DocId(Box::new(IndexedSeqDocIdsSource::new_shared(
                source,
                maxima.clone(),
            )?)),
            None => TypedSource::DocId(Box::new(source)),
        };
        Ok(Some(PostingList::new(key.to_owned(), source)))
    }
}

/// Compatibility path for a single-runtime index; uses the same validated loader.
pub async fn open_into(
    path: impl AsRef<Path>,
    index: &mut InvertedIndex<'static, String>,
) -> io::Result<()> {
    let shared = open_shared(path).await?;
    let bound = shared.bind()?;
    for key in shared.entries.keys() {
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
    let mut entries = HashMap::new();
    let file_len = file.metadata().await?.len();
    let (result, header) = file.read_exact_at(vec![0u8; BLOCK_SIZE], 0).await;
    result?;
    if &header[..8] != MAGIC
        || ![1, VERSION].contains(&u32_at(&header, 8))
        || u32_at(&header, 12) != BLOCK_SIZE as u32
        || header[40..].iter().any(|&b| b != 0)
    {
        return Err(invalid("unsupported or incomplete index header"));
    }
    let version = u32_at(&header, 8);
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
    let mut sidecar = if version == 1 {
        super::skip_index::load(path, &retained_file.metadata()?, &directory)?
    } else {
        Default::default()
    };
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
        if entries.contains_key(&key) {
            return Err(invalid("duplicate posting key"));
        }

        let maxima = if version >= 2 && blocks > 1 {
            let size = usize::try_from(blocks)
                .ok()
                .and_then(|n| n.checked_mul(8))
                .ok_or_else(|| invalid("skip index overflow"))?;
            let bytes = directory
                .get(
                    pos..pos
                        .checked_add(size)
                        .ok_or_else(|| invalid("skip index overflow"))?,
                )
                .ok_or_else(|| invalid("truncated skip index"))?;
            pos += size;
            Some(
                bytes
                    .chunks_exact(8)
                    .map(|b| u64_at(b, 0))
                    .collect::<Vec<_>>(),
            )
        } else if let Some((side_docs, maxima)) = sidecar.remove(&start) {
            if side_docs != docs {
                return Err(invalid("skip sidecar posting mismatch"));
            }
            Some(maxima)
        } else {
            None
        };
        if let Some(maxima) = &maxima {
            if maxima.len() as u64 != blocks || maxima.windows(2).any(|w| w[0] >= w[1]) {
                return Err(invalid("invalid skip index count or ordering"));
            }
        }
        entries.insert(
            key,
            SharedPosting {
                offset: start,
                docs,
                maxima: maxima.map(Arc::from),
            },
        );
    }
    if pos != directory.len() || data_end != offset || !sidecar.is_empty() {
        return Err(invalid("unaccounted directory or data bytes"));
    }
    Ok(Arc::new(SharedShard {
        file: retained_file,
        entries,
    }))
}
