//! UI document hydration, independent of posting execution and query sessions.
use engine::{Document, core::DocId};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::Path,
    sync::Mutex,
};
fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
#[derive(Deserialize, Serialize)]
pub struct ResultRow {
    pub id: String,
    pub title: String,
    pub url: String,
    pub snippet: String,
}
pub enum Documents {
    Memory(HashMap<DocId, Document>),
    Disk(DiskDocuments),
}
pub struct DiskDocuments {
    reader: Mutex<Reader>,
    entries: Vec<(u64, u64, u64)>,
}
struct Reader {
    file: File,
    buffer: Vec<u8>,
}
impl Documents {
    pub(super) fn open(directory: &Path, count: usize) -> io::Result<Self> {
        let file = File::open(directory.join("documents.jsonl"))?;
        let length = file.metadata()?.len();
        let mut index = BufReader::new(File::open(directory.join("documents.idx"))?);
        if index.get_ref().metadata()?.len()
            != (count as u64)
                .checked_mul(24)
                .ok_or_else(|| invalid("document directory count overflow"))?
        {
            return Err(invalid("document directory size mismatch"));
        }
        let mut entries = Vec::with_capacity(count);
        let mut previous = None;
        for _ in 0..count {
            let mut record = [0; 24];
            index.read_exact(&mut record)?;
            let id = u64::from_le_bytes(record[..8].try_into().unwrap());
            let offset = u64::from_le_bytes(record[8..16].try_into().unwrap());
            let len = u64::from_le_bytes(record[16..].try_into().unwrap());
            if previous.is_some_and(|p| p >= id)
                || len > 16 * 1024 * 1024
                || offset.checked_add(len).is_none_or(|end| end > length)
            {
                return Err(invalid("invalid document directory entry"));
            }
            previous = Some(id);
            entries.push((id, offset, len));
        }
        Ok(Self::Disk(DiskDocuments {
            reader: Mutex::new(Reader {
                file,
                buffer: Vec::new(),
            }),
            entries,
        }))
    }
    pub fn row(&self, id: DocId) -> io::Result<ResultRow> {
        match self {
            Self::Memory(docs) => {
                let doc = docs.get(&id).ok_or_else(|| invalid("missing document"))?;
                Ok(ResultRow {
                    id: id.to_string(),
                    title: doc.title.clone(),
                    url: doc.url.clone(),
                    snippet: doc.text.chars().take(260).collect(),
                })
            }
            Self::Disk(docs) => docs.read(id.get()),
        }
    }
    pub fn rows(&self, ids: &[DocId]) -> io::Result<Vec<ResultRow>> {
        ids.iter().map(|id| self.row(*id)).collect()
    }
}
impl DiskDocuments {
    fn read(&self, id: u64) -> io::Result<ResultRow> {
        let i = self
            .entries
            .binary_search_by_key(&id, |e| e.0)
            .map_err(|_| invalid("posting refers to missing document"))?;
        let (_, offset, len) = self.entries[i];
        let mut reader = self
            .reader
            .lock()
            .map_err(|_| io::Error::other("document reader lock poisoned"))?;
        let Reader { file, buffer } = &mut *reader;
        buffer.resize(len as usize, 0);
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(buffer)?;
        let row: ResultRow = serde_json::from_slice(buffer).map_err(io::Error::other)?;
        if row.id != id.to_string() {
            return Err(invalid("document ID mismatch"));
        }
        Ok(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offset_lookup_reads_exact_rows_without_scanning_json_lines() {
        let root = std::env::temp_dir().join(format!("document-offset-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let bad = b"deliberately invalid JSON\n";
        let row = ResultRow {
            id: u64::MAX.to_string(),
            title: "Exact row".into(),
            url: String::new(),
            snippet: String::new(),
        };
        let good = serde_json::to_vec(&row).unwrap();
        let mut data = bad.to_vec();
        data.extend_from_slice(&good);
        data.push(b'\n');
        std::fs::write(root.join("documents.jsonl"), data).unwrap();
        let mut directory = Vec::new();
        for record in [
            [0, 0, (bad.len() - 1) as u64],
            [u64::MAX, bad.len() as u64, good.len() as u64],
        ] {
            for n in record {
                directory.extend_from_slice(&n.to_le_bytes());
            }
        }
        std::fs::write(root.join("documents.idx"), directory).unwrap();
        let docs = Documents::open(&root, 2).unwrap();
        assert_eq!(docs.rows(&[DocId::MAX]).unwrap()[0].title, "Exact row");
        assert!(docs.row(DocId::MIN).is_err());
        assert_eq!(docs.row(DocId::MAX).unwrap().id, u64::MAX.to_string());
        drop(docs);
        std::fs::remove_dir_all(root).unwrap();
    }
}
