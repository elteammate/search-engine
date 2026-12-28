//! Version 4 posting files: header, posting data, separate block-maxima region,
//! then a key directory. All integers use explicit little-endian encoding.
//! Raw and SIMD pages are aligned to 4 KiB. Short lists pack four-byte IDs
//! consecutively without reserving a page. Directory entries only reference
//! maxima; the loader transforms those arrays into shared RAM S+ trees.
//! Completed files are immutable. The valid header is published last.

pub const BLOCK_SIZE: usize = 4096;
pub const DOCS_PER_BLOCK: usize = BLOCK_SIZE / 4;
pub const MAGIC: &[u8; 8] = b"SEIDX001";
pub const ENTRY_SIZE: usize = 56;

// Explicit directory resource limits, checked by both reader and writer.
pub const MAX_DIRECTORY: usize = 256 * 1024 * 1024;
pub const MAX_KEY: usize = 1024 * 1024;

pub const VERSION: u32 = 4;

/// Number of logical blocks in an uncompressed document-ID list.
pub fn logical_blocks(docs: u64) -> u64 {
    docs.div_ceil(DOCS_PER_BLOCK as u64)
}

use std::io::{self, Cursor, Read};

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn read_array<const N: usize>(input: &mut Cursor<&[u8]>) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn read_u32(input: &mut Cursor<&[u8]>) -> io::Result<u32> {
    Ok(u32::from_le_bytes(read_array(input)?))
}

fn read_u64(input: &mut Cursor<&[u8]>) -> io::Result<u64> {
    Ok(u64::from_le_bytes(read_array(input)?))
}

/// Fixed-size header. Encoding is explicit little endian, independent of Rust layout.
#[derive(Debug, PartialEq, Eq)]
pub struct Header {
    pub maxima_offset: u64,
    pub maxima_len: u64,
    pub directory_offset: u64,
    pub directory_len: u64,
    pub entry_count: u64,
}

impl Header {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(BLOCK_SIZE);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&(BLOCK_SIZE as u32).to_le_bytes());

        for value in [
            self.directory_offset,
            self.directory_len,
            self.entry_count,
            self.maxima_offset,
            self.maxima_len,
        ] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.resize(BLOCK_SIZE, 0);
        out
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() != BLOCK_SIZE {
            return Err(invalid("invalid header length"));
        }

        let mut input = Cursor::new(bytes);
        if &read_array::<8>(&mut input)? != MAGIC
            || read_u32(&mut input)? != VERSION
            || read_u32(&mut input)? != BLOCK_SIZE as u32
        {
            return Err(invalid("unsupported or incomplete index header"));
        }

        let header = Self {
            directory_offset: read_u64(&mut input)?,
            directory_len: read_u64(&mut input)?,
            entry_count: read_u64(&mut input)?,
            maxima_offset: read_u64(&mut input)?,
            maxima_len: read_u64(&mut input)?,
        };

        if bytes[input.position() as usize..].iter().any(|&b| b != 0) {
            return Err(invalid("nonzero reserved header bytes"));
        }

        Ok(header)
    }
}

pub const DOC_ID_KIND: u32 = 0;
pub const RAW_U32_CODEC: u32 = 0;
pub const SHORT_U32_CODEC: u32 = 1;
pub const LEARNED_CODEC: u32 = 2;
pub const DELTA_CODEC: u32 = 3;
pub const MAX_MAXIMA: usize = 256 * 1024 * 1024;

/// Fixed prefix of one directory entry; only UTF-8 key bytes follow. Maxima offset is relative to the maxima region.
#[derive(Debug, PartialEq, Eq)]
pub struct DirectoryEntry {
    pub key_len: u32,
    pub posting_kind: u32,
    pub codec: u32,
    pub offset: u64,
    pub bytes: u64,
    pub maxima_offset: u64,
    pub docs: u64,
    pub blocks: u64,
}

impl DirectoryEntry {
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        let reserved = 0u32;
        for value in [self.key_len, self.posting_kind, self.codec, reserved] {
            out.extend_from_slice(&value.to_le_bytes());
        }

        for value in [
            self.offset,
            self.docs,
            self.blocks,
            self.bytes,
            self.maxima_offset,
        ] {
            out.extend_from_slice(&value.to_le_bytes());
        }
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() != ENTRY_SIZE {
            return Err(invalid("invalid directory entry length"));
        }

        let mut input = Cursor::new(bytes);
        let key_len = read_u32(&mut input)?;
        let posting_kind = read_u32(&mut input)?;
        let codec = read_u32(&mut input)?;
        let reserved = read_u32(&mut input)?;

        if posting_kind != DOC_ID_KIND || codec > DELTA_CODEC || reserved != 0 {
            return Err(invalid("unsupported posting kind/codec or reserved field"));
        }

        Ok(Self {
            key_len,
            posting_kind,
            codec,
            offset: read_u64(&mut input)?,
            docs: read_u64(&mut input)?,
            blocks: read_u64(&mut input)?,
            bytes: read_u64(&mut input)?,
            maxima_offset: read_u64(&mut input)?,
        })
    }
}
