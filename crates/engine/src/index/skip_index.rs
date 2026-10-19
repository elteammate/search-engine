//! Optional RAM skip-index sidecars for immutable legacy (version 1) files.
//! Build once, before opening the index. Postings are never rewritten.
use super::format::{BLOCK_SIZE, DOCS_PER_BLOCK, ENTRY_SIZE, MAGIC, MAX_DIRECTORY};
use std::{
    collections::HashMap,
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};
const SKIP_MAGIC: &[u8; 8] = b"SESKIP01";
fn invalid(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
fn u64_at(b: &[u8], n: usize) -> u64 {
    u64::from_le_bytes(b[n..n + 8].try_into().unwrap())
}
fn fingerprint(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |hash, b| {
        (hash ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    })
}
fn stamp(meta: &std::fs::Metadata) -> io::Result<u64> {
    Ok(meta
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_err(|_| invalid("invalid modification time"))?
        .as_nanos() as u64)
}
pub fn sidecar_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".skips");
    name.into()
}

pub(crate) fn load(
    path: &Path,
    meta: &std::fs::Metadata,
    directory: &[u8],
) -> io::Result<HashMap<u64, (u64, Vec<u64>)>> {
    let file = match File::open(sidecar_path(path)) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(e) => return Err(e),
    };
    if file.metadata()?.len() > MAX_DIRECTORY as u64 {
        return Err(invalid("skip sidecar too large"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_DIRECTORY as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() < 40
        || &bytes[..8] != SKIP_MAGIC
        || u64_at(&bytes, 8) != meta.len()
        || u64_at(&bytes, 16) != stamp(meta)?
        || u64_at(&bytes, 24) != fingerprint(directory)
    {
        return Err(invalid("stale or invalid skip sidecar; rebuild it"));
    }
    let mut pos = 40;
    let mut entries = HashMap::new();
    for _ in 0..u64_at(&bytes, 32) {
        let entry = bytes
            .get(pos..pos + 24)
            .ok_or_else(|| invalid("truncated skip sidecar"))?;
        let (offset, docs, count) = (u64_at(entry, 0), u64_at(entry, 8), u64_at(entry, 16));
        pos += 24;
        if count != super::format::logical_blocks(docs) || count <= 1 {
            return Err(invalid("invalid skip count"));
        }
        let size = usize::try_from(count)
            .ok()
            .and_then(|n| n.checked_mul(8))
            .ok_or_else(|| invalid("skip size overflow"))?;
        let end = pos
            .checked_add(size)
            .ok_or_else(|| invalid("skip size overflow"))?;
        let maxima = bytes
            .get(pos..end)
            .ok_or_else(|| invalid("truncated maxima"))?
            .chunks_exact(8)
            .map(|b| u64_at(b, 0))
            .collect::<Vec<_>>();
        pos = end;
        if maxima.windows(2).any(|w| w[0] >= w[1])
            || entries.insert(offset, (docs, maxima)).is_some()
        {
            return Err(invalid("invalid skip maxima or duplicate offset"));
        }
    }
    if pos != bytes.len() {
        return Err(invalid("trailing skip bytes"));
    }
    Ok(entries)
}

/// Build an optional sidecar for an existing v1 file. Refuses to overwrite a
/// published sidecar. Returns the number of indexed posting blocks. Uses a
/// bounded read buffer and stores only block maxima, not posting lists.
pub fn build(path: impl AsRef<Path>) -> io::Result<u64> {
    let path = path.as_ref();
    let mut file = BufReader::with_capacity(1024 * 1024, File::open(path)?);
    let meta = file.get_ref().metadata()?;
    let mut header = [0; BLOCK_SIZE];
    file.read_exact(&mut header)?;
    let version = u32::from_le_bytes(header[8..12].try_into().unwrap());
    if &header[..8] != MAGIC || ![1, 2].contains(&version) {
        return Err(invalid("unsupported index"));
    }
    if version == 2 {
        return Ok(0);
    }
    let (offset, len, count) = (
        u64_at(&header, 16),
        u64_at(&header, 24),
        u64_at(&header, 32),
    );
    if len > MAX_DIRECTORY as u64 || offset.checked_add(len) != Some(meta.len()) {
        return Err(invalid("invalid directory bounds"));
    }
    let mut directory = vec![0; len as usize];
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(&mut directory)?;
    let mut output = Vec::from(SKIP_MAGIC.as_slice());
    for value in [meta.len(), stamp(&meta)?, fingerprint(&directory), 0] {
        output.extend_from_slice(&value.to_le_bytes());
    }
    let mut read_position = offset + len;
    let mut pos = 0;
    let mut entries = 0u64;
    let mut total = 0;
    let mut data_end = BLOCK_SIZE as u64;
    for _ in 0..count {
        let entry = directory
            .get(pos..pos + ENTRY_SIZE)
            .ok_or_else(|| invalid("truncated directory"))?;
        let key_len = u32::from_le_bytes(entry[..4].try_into().unwrap()) as usize;
        let (start, docs, blocks) = (u64_at(entry, 16), u64_at(entry, 24), u64_at(entry, 32));
        pos = pos
            .checked_add(ENTRY_SIZE + key_len)
            .filter(|&n| n <= directory.len())
            .ok_or_else(|| invalid("truncated key"))?;
        let end = start
            .checked_add(
                blocks
                    .max(1)
                    .checked_mul(BLOCK_SIZE as u64)
                    .ok_or_else(|| invalid("allocation overflow"))?,
            )
            .ok_or_else(|| invalid("allocation overflow"))?;
        if start != data_end
            || blocks != super::format::logical_blocks(docs)
            || end > offset
            || entry[4..16].iter().any(|&b| b != 0)
        {
            return Err(invalid("invalid posting allocation"));
        }
        data_end = end;
        if blocks <= 1 {
            continue;
        }
        if blocks > (MAX_DIRECTORY.saturating_sub(output.len() + 24) / 8) as u64 {
            return Err(invalid("skip sidecar too large"));
        }
        for v in [start, docs, blocks] {
            output.extend_from_slice(&v.to_le_bytes());
        }
        let mut previous = None;
        for block in 0..blocks {
            let last = ((block + 1) * DOCS_PER_BLOCK as u64).min(docs) - 1;
            let target = start + last * 8;
            let delta = i64::try_from(i128::from(target) - i128::from(read_position))
                .map_err(|_| invalid("skip seek overflow"))?;
            file.seek_relative(delta)?;
            read_position = target + 8;
            let mut bytes = [0; 8];
            file.read_exact(&mut bytes)?;
            let value = u64::from_le_bytes(bytes);
            if previous.is_some_and(|p| p >= value) {
                return Err(invalid("unordered block maxima"));
            }
            previous = Some(value);
            output.extend_from_slice(&bytes);
        }
        entries += 1;
        total += blocks;
    }
    if pos != directory.len() || data_end != offset {
        return Err(invalid("unaccounted index bytes"));
    }
    output[32..40].copy_from_slice(&entries.to_le_bytes());
    if file.get_ref().metadata()?.len() != meta.len()
        || stamp(&file.get_ref().metadata()?)? != stamp(&meta)?
    {
        return Err(invalid("index changed while building skips"));
    }
    let destination = sidecar_path(path);
    let mut tmp = destination.as_os_str().to_os_string();
    tmp.push(format!(".{}.part", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(&output)?;
        f.sync_all()?;
        // Atomic publication without replacing an existing file.
        std::fs::hard_link(&tmp, &destination)?;
        Ok(total)
    })();
    let _ = std::fs::remove_file(tmp);
    result
}
