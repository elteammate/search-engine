//! Synchronous document access, independent of runtime-local posting cursors.
use crate::{Document, Index, core::DocId};
use std::{
    borrow::Cow,
    collections::HashMap,
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::Path,
    sync::Mutex,
};

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Share this handle with readers outside the Monoio worker. Disk reads block.
pub struct Documents(Store);

enum Store {
    Memory {
        index: Index,
        positions: HashMap<DocId, usize>,
    },
    Disk(DiskDocuments),
}

const DATA_MAGIC: &[u8; 8] = b"DOCZST01";
const INDEX_MAGIC: &[u8; 8] = b"DOCIDX01";
const BLOCK_TARGET: usize = 256 * 1024;
const MAX_DOCUMENT: usize = 16 * 1024 * 1024;
const ENTRY_BYTES: u64 = 28;

#[derive(Clone, Copy)]
struct Entry {
    id: u32,
    block: u64,
    compressed: u32,
    decoded: u32,
    start: u32,
    len: u32,
}

struct DiskDocuments {
    reader: Mutex<Reader>,
    entries: Vec<Entry>,
}

struct Reader {
    file: File,
    compressed: Vec<u8>,
    decoded: Vec<u8>,
    cached: Option<u64>,
}

/// Bounded raw-document buffer; complete original JSON records are retained.
/// Each independent zstd frame groups documents up to 256 KiB. Oversized
/// documents occupy a frame of their own, bounded by MAX_DOCUMENT.
pub(super) struct DocumentWriter {
    file: std::io::BufWriter<File>,
    buffer: Vec<u8>,
    entries: Vec<Entry>,
    pending: usize,
    offset: u64,
}

impl DocumentWriter {
    pub fn create(directory: &Path) -> io::Result<Self> {
        use std::io::Write;
        let mut file = std::io::BufWriter::new(File::create_new(directory.join("documents.zst"))?);
        file.write_all(DATA_MAGIC)?;
        Ok(Self {
            file,
            buffer: Vec::with_capacity(BLOCK_TARGET),
            entries: Vec::new(),
            pending: 0,
            offset: 8,
        })
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn push(&mut self, id: u32, raw: &[u8]) -> io::Result<()> {
        if raw.len() > MAX_DOCUMENT {
            return Err(invalid("document exceeds 16 MiB"));
        }

        if !self.buffer.is_empty() && self.buffer.len() + raw.len() > BLOCK_TARGET {
            self.flush_block()?;
        }
        self.entries.push(Entry {
            id,
            block: self.offset,
            compressed: 0,
            decoded: 0,
            start: self.buffer.len() as u32,
            len: raw.len() as u32,
        });
        self.buffer.extend_from_slice(raw);

        if self.buffer.len() >= BLOCK_TARGET {
            self.flush_block()?;
        }

        Ok(())
    }

    fn flush_block(&mut self) -> io::Result<()> {
        use std::io::Write;
        if self.buffer.is_empty() {
            return Ok(());
        }

        let compressed = zstd::bulk::compress(&self.buffer, 3)?;
        self.file.write_all(&compressed)?;

        for entry in &mut self.entries[self.pending..] {
            entry.compressed = compressed.len() as u32;
            entry.decoded = self.buffer.len() as u32;
        }
        self.offset += compressed.len() as u64;
        self.pending = self.entries.len();
        self.buffer.clear();
        Ok(())
    }

    pub fn finish(mut self, directory: &Path) -> io::Result<()> {
        use std::io::Write;
        self.flush_block()?;
        self.file.flush()?;
        self.file.get_ref().sync_all()?;
        self.entries.sort_unstable_by_key(|e| e.id);

        if self.entries.windows(2).any(|w| w[0].id == w[1].id) {
            return Err(invalid("duplicate document ID"));
        }

        let mut index = std::io::BufWriter::new(File::create_new(directory.join("documents.idx"))?);
        index.write_all(INDEX_MAGIC)?;
        index.write_all(&(self.entries.len() as u64).to_le_bytes())?;

        for e in self.entries {
            index.write_all(&e.id.to_le_bytes())?;
            index.write_all(&e.block.to_le_bytes())?;

            for n in [e.compressed, e.decoded, e.start, e.len] {
                index.write_all(&n.to_le_bytes())?;
            }
        }
        index.flush()?;
        index.get_ref().sync_all()
    }
}

impl Documents {
    pub(super) fn memory(index: Index, positions: HashMap<DocId, usize>) -> Self {
        Self(Store::Memory { index, positions })
    }

    /// The classic ranked index exists only for an in-memory corpus.
    pub fn classic_index(&self) -> Option<&Index> {
        match &self.0 {
            Store::Memory { index, .. } => Some(index),
            Store::Disk(_) => None,
        }
    }

    /// Borrow a RAM document or decode its complete record from a zstd frame.
    pub fn get(&self, id: DocId) -> io::Result<Cow<'_, Document>> {
        match &self.0 {
            Store::Memory { index, positions } => positions
                .get(&id)
                .map(|&position| Cow::Borrowed(&index.documents[position]))
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Document not found")),
            Store::Disk(docs) => {
                let doc: Document =
                    serde_json::from_slice(&docs.raw(id.get())?).map_err(io::Error::other)?;
                if doc.id != id.get() {
                    return Err(invalid("document ID differs from directory entry"));
                }

                Ok(Cow::Owned(doc))
            }
        }
    }

    /// Read the original article text without applying display truncation.
    pub fn text(&self, id: DocId) -> io::Result<String> {
        Ok(match self.get(id)? {
            Cow::Borrowed(doc) => doc.text.clone(),
            Cow::Owned(doc) => doc.text,
        })
    }

    /// Actual live IDs from the already loaded directory, without reading bodies.
    pub(super) fn live_ids(&self, max_bytes: usize) -> io::Result<Vec<DocId>> {
        let count = match &self.0 {
            Store::Memory { positions, .. } => positions.len(),
            Store::Disk(docs) => docs.entries.len(),
        };

        if count
            .checked_mul(size_of::<DocId>())
            .is_none_or(|bytes| bytes > max_bytes)
        {
            return Err(invalid(
                "live document universe exceeds SEARCH_AUX_MEMORY_MIB",
            ));
        }

        let mut ids = Vec::with_capacity(count);
        match &self.0 {
            Store::Memory { positions, .. } => {
                ids.extend(positions.keys().copied());
                ids.sort_unstable();
            }
            Store::Disk(docs) => ids.extend(
                docs.entries
                    .iter()
                    .map(|entry| DocId::new(entry.id).unwrap()),
            ),
        }

        Ok(ids)
    }

    /// Plan bounded article runs without decompressing or copying all the bodies.
    pub(crate) fn disk_records(&self) -> io::Result<impl Iterator<Item = (u32, u32)> + '_> {
        let Store::Disk(docs) = &self.0 else {
            return Err(invalid("article construction requires a disk store"));
        };

        Ok(docs.entries.iter().map(|entry| (entry.id, entry.len)))
    }

    pub(crate) fn open(directory: &Path, count: usize) -> io::Result<Self> {
        let mut file = File::open(directory.join("documents.zst"))?;
        let length = file.metadata()?.len();
        let mut magic = [0; 8];
        file.read_exact(&mut magic)?;

        if &magic != DATA_MAGIC {
            return Err(invalid("unsupported document store"));
        }

        let mut index = BufReader::new(File::open(directory.join("documents.idx"))?);
        if count > u32::MAX as usize
            || index.get_ref().metadata()?.len() != 16 + count as u64 * ENTRY_BYTES
        {
            return Err(invalid("document directory size mismatch"));
        }
        index.read_exact(&mut magic)?;
        if &magic != INDEX_MAGIC {
            return Err(invalid("unsupported document directory"));
        }

        let mut n = [0; 8];
        index.read_exact(&mut n)?;

        if u64::from_le_bytes(n) != count as u64 {
            return Err(invalid("document count mismatch"));
        }

        let mut entries = Vec::with_capacity(count);
        let mut previous = 0;

        for _ in 0..count {
            let mut record = [0; ENTRY_BYTES as usize];
            index.read_exact(&mut record)?;
            let u32_at = |i| u32::from_le_bytes(record[i..i + 4].try_into().unwrap());
            let e = Entry {
                id: u32_at(0),
                block: u64::from_le_bytes(record[4..12].try_into().unwrap()),
                compressed: u32_at(12),
                decoded: u32_at(16),
                start: u32_at(20),
                len: u32_at(24),
            };

            if e.id <= previous
                || e.block < 8
                || e.compressed == 0
                || e.decoded as usize > MAX_DOCUMENT
                || e.block
                    .checked_add(e.compressed as u64)
                    .is_none_or(|end| end > length)
                || e.start.checked_add(e.len).is_none_or(|end| end > e.decoded)
            {
                return Err(invalid("invalid document directory entry"));
            }
            previous = e.id;
            entries.push(e);
        }

        Ok(Self(Store::Disk(DiskDocuments {
            reader: Mutex::new(Reader {
                file,
                compressed: Vec::new(),
                decoded: Vec::new(),
                cached: None,
            }),
            entries,
        })))
    }
}

impl DiskDocuments {
    fn raw(&self, id: u32) -> io::Result<Vec<u8>> {
        let i = self
            .entries
            .binary_search_by_key(&id, |e| e.id)
            .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "Document not found"))?;
        let e = self.entries[i];
        let mut reader = self
            .reader
            .lock()
            .map_err(|_| io::Error::other("document reader lock poisoned"))?;
        let Reader {
            file,
            compressed,
            decoded,
            cached,
        } = &mut *reader;
        if *cached != Some(e.block) {
            *cached = None;
            compressed.resize(e.compressed as usize, 0);
            file.seek(SeekFrom::Start(e.block))?;
            file.read_exact(compressed)?;
            *decoded = zstd::bulk::decompress(compressed, e.decoded as usize)?;
            *cached = Some(e.block);
        }

        // Entries are bounds-checked against the declared frame size on open.
        // Check that size against the actual frame, including on cache hits.
        if decoded.len() != e.decoded as usize {
            return Err(invalid("document frame size mismatch"));
        }

        Ok(decoded[e.start as usize..(e.start + e.len) as usize].to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compressed_blocks_preserve_full_documents_and_random_access() {
        let root = std::env::temp_dir().join(format!("document-zstd-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let mut writer = DocumentWriter::create(&root).unwrap();
        let mut expected = Vec::new();

        for id in [u32::MAX, 1, 300, 301] {
            let raw = serde_json::to_vec(&serde_json::json!({"id":id,"title":"Café","url":"wiki","text":"λ repeated text ".repeat(if id==1 {30000} else {10}),"metadata":{"revision_id":123}})).unwrap();
            writer.push(id, &raw).unwrap();
            expected.push((id, raw));
        }
        writer.finish(&root).unwrap();
        let docs = Documents::open(&root, 4).unwrap();
        let Store::Disk(ref disk) = docs.0 else {
            unreachable!()
        };

        for (id, raw) in expected.iter().rev().chain(expected.iter()) {
            assert_eq!(disk.raw(*id).unwrap(), *raw);
            let original: Document = serde_json::from_slice(raw).unwrap();
            assert_eq!(docs.text(DocId::new(*id).unwrap()).unwrap(), original.text);
            assert_eq!(docs.get(DocId::new(*id).unwrap()).unwrap().title, "Café");
        }
        assert!(
            std::fs::metadata(root.join("documents.zst")).unwrap().len()
                < expected.iter().map(|(_, v)| v.len() as u64).sum::<u64>() / 10
        );
        assert!(disk.raw(2).is_err());
        drop(docs);
        assert!(Documents::open(&root, usize::MAX).is_err());
        let mut index = std::fs::read(root.join("documents.idx")).unwrap();

        // A sorted but incorrect directory key must not return another article.
        index[16..20].copy_from_slice(&2_u32.to_le_bytes());
        std::fs::write(root.join("documents.idx"), &index).unwrap();
        let docs = Documents::open(&root, 4).unwrap();
        let error = docs.get(DocId::new(2).unwrap()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        drop(docs);
        index[16..20].copy_from_slice(&1_u32.to_le_bytes());
        let decoded = u32::from_le_bytes(index[32..36].try_into().unwrap());
        index[32..36].copy_from_slice(&(decoded + 1).to_le_bytes());
        std::fs::write(root.join("documents.idx"), &index).unwrap();
        let docs = Documents::open(&root, 4).unwrap();
        let error = docs.get(DocId::new(1).unwrap()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        drop(docs);
        index[16..20].fill(0);
        std::fs::write(root.join("documents.idx"), index).unwrap();
        assert!(Documents::open(&root, 4).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
