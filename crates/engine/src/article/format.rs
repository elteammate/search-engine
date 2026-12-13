//! Publication primitives shared by the range builder, merge and reader.
use super::{POSITION_CAP, invalid};
use crate::tokenizer;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

pub(super) const VERSION: u32 = 2;
pub(super) const RUN: &[u8; 8] = b"ARTRUN02";
pub(super) const PAGES: &[u8; 8] = b"ARTDOC02";
pub(super) const POST: &[u8; 8] = b"ARTPST02";
pub(super) const MIB: u64 = 1 << 20;
pub(super) const MAX_TEXT: usize = 16 * MIB as usize;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Source {
    pub path: PathBuf,
    pub count: u32,
    pub analyzer: String,
    // Bind to the immutable local files, including the metadata describing
    // them. This detects a replaced store without scanning 31 GB on open.
    files: [(u64, u64); 3],
}

impl Source {
    pub fn inspect(path: &Path) -> io::Result<Self> {
        #[derive(Deserialize)]
        struct Original {
            version: u32,
            analyzer: String,
            documents: u32,
        }
        let original: Original = read_json(&path.join("manifest.json"))?;
        if original.version != 5
            || original.analyzer != tokenizer::ANALYZER_ID
            || original.documents == 0
        {
            return Err(invalid(
                "expected a nonempty v5 corpus using the current analyzer",
            ));
        }
        let mut files = [(0, 0); 3];
        for (i, name) in ["manifest.json", "documents.idx", "documents.zst"]
            .into_iter()
            .enumerate()
        {
            let m = fs::metadata(path.join(name))?;
            files[i] = (
                m.len(),
                m.modified()?
                    .duration_since(UNIX_EPOCH)
                    .map_err(io::Error::other)?
                    .as_nanos()
                    .try_into()
                    .map_err(io::Error::other)?,
            );
        }
        Ok(Self {
            path: path.canonicalize()?,
            count: original.documents,
            analyzer: original.analyzer,
            files,
        })
    }

    pub fn check(&self) -> io::Result<()> {
        if &Self::inspect(&self.path)? != self {
            return Err(invalid("original document store has changed"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Plan {
    pub version: u32,
    pub position_cap: usize,
    pub source: Source,
    pub sample_per_decile: u32,
    pub run_mib: u64,
    pub documents: u32,
    pub input_bytes: u64,
    pub runs: u32,
}

impl Plan {
    pub fn check(&self) -> io::Result<()> {
        if self.version != VERSION
            || self.position_cap != POSITION_CAP
            || self.documents == 0
            || self.documents > self.source.count
            || (self.sample_per_decile == 0 && self.documents != self.source.count)
            || self.runs == 0
            || self.runs > self.documents
        {
            return Err(invalid("incompatible or incomplete article snapshot"));
        }
        self.source.check()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Run {
    pub number: u32,
    pub first_row: u32,
    pub first_id: u32,
    pub last_id: u32,
    pub count: u32,
    pub input_bytes: u64,
    pub terms: u32,
    pub postings: u64,
    pub tokens: [u64; 2],
    pub languages: [u32; 2],
    pub undated: u32,
    pub pages_bytes: u64,
    pub run_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Segment {
    pub number: u32,
    pub first: String,
    pub last: String,
    pub terms: u32,
    pub postings: u64,
    pub data_bytes: u64,
    pub fst_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Manifest {
    pub plan: Plan,
    pub runs: Vec<Run>,
    pub segments: Vec<Segment>,
}

pub(super) fn name(root: &Path, kind: &str, number: u32, ext: &str) -> PathBuf {
    root.join(kind).join(format!("{number:05}.{ext}"))
}

pub(super) fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    serde_json::from_reader(BufReader::new(File::open(path)?)).map_err(io::Error::other)
}

pub(super) fn publish(path: &Path, obj: &impl Serialize) -> io::Result<()> {
    let mut writer = writer(&path.with_extension("pending"))?;
    serde_json::to_writer_pretty(&mut writer, obj).map_err(io::Error::other)?;
    writer.write_all(b"\n")?;
    finish(writer)?;
    // A checkpoint is visible only after its immutable payload files are synced.
    sync_dir(path)?;
    fs::rename(path.with_extension("pending"), path)?;
    sync_dir(path)
}

fn sync_dir(path: &Path) -> io::Result<()> {
    File::open(path.parent().unwrap_or(Path::new(".")))?.sync_all()
}

/// Only used for private, unpublished files in the locked sidecar. Do not
/// follow pre-existing links or truncate hard links when recovering a crash.
pub(super) fn writer(path: &Path) -> io::Result<BufWriter<File>> {
    if path.try_exists()? {
        fs::remove_file(path)?;
    }
    Ok(BufWriter::with_capacity(
        MIB as usize,
        File::create_new(path)?,
    ))
}

pub(super) fn finish(mut w: BufWriter<File>) -> io::Result<u64> {
    w.flush()?;
    w.get_ref().sync_all()?;
    Ok(w.get_ref().metadata()?.len())
}

pub(super) fn sized(path: &Path, size: u64) -> io::Result<File> {
    let file = File::open(path)?;
    if file.metadata()?.len() != size {
        return Err(invalid(format!("size mismatch: {}", path.display())));
    }
    Ok(file)
}

pub(super) fn magic(r: &mut impl Read, expected: &[u8; 8]) -> io::Result<()> {
    let mut b = [0; 8];
    r.read_exact(&mut b)?;
    if &b != expected {
        return Err(invalid("incorrect article file type or version"));
    }
    Ok(())
}

pub(super) fn u32_in(input: &mut impl Read) -> io::Result<u32> {
    let mut b = [0; 4];
    input.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

pub(super) fn bytes_out(w: &mut impl Write, s: &str) -> io::Result<()> {
    if s.len() > MAX_TEXT {
        return Err(invalid("oversized article string"));
    }
    w.write_all(&(s.len() as u32).to_le_bytes())?;
    w.write_all(s.as_bytes())
}
