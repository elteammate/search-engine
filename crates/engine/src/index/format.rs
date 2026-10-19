//! Version 2 uncompressed, immutable posting files on a Monoio runtime.
//!
//! All integers are little-endian. Block 0 (4096 bytes) contains: magic
//! `SEIDX001` (8 bytes), version u32, block size u32, directory offset u64,
//! directory byte length u64, and entry count u64; the rest is reserved/zero.
//! Data follows in 4096-byte blocks of 512 u64 document IDs. Each list has a
//! contiguous allocation of at least one block; its final block is zero-padded.
//! An empty list reserves a block but exposes zero logical blocks.
//!
//! The trailing directory contains entries in allocation order: key length
//! u32, posting kind u32 (0 = DocId), codec u32 (0 = raw u64), reserved u32,
//! data offset u64, document count u64, logical block count u64, UTF-8 key bytes.
//! Version 2 appends one u64 block maximum per logical block after the key
//! for lists with more than one block. These maxima are loaded into RAM.
//! Directory lengths and counts exclude padding. No Rust memory layouts are
//! serialized. Files must remain immutable while open.
//!
//! The writer creates a new file and writes the valid header only at finish.
//! This is a building block for generation publication, not a WAL or an atomic
//! replacement protocol. Build at a fresh path; publish only after `finish`.

pub const BLOCK_SIZE: usize = 4096;
pub const DOCS_PER_BLOCK: usize = BLOCK_SIZE / 8;
pub const MAGIC: &[u8; 8] = b"SEIDX001";
pub const ENTRY_SIZE: usize = 40;
// Explicit directory resource limits, checked by both reader and writer.
pub const MAX_DIRECTORY: usize = 256 * 1024 * 1024;
pub const MAX_KEY: usize = 1024 * 1024;

pub const VERSION: u32 = 2;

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
        for value in [self.directory_offset, self.directory_len, self.entry_count] {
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
        };
        if bytes[input.position() as usize..].iter().any(|&b| b != 0) {
            return Err(invalid("nonzero reserved header bytes"));
        }
        Ok(header)
    }
}

pub const DOC_ID_KIND: u32 = 0;
pub const RAW_U64_CODEC: u32 = 0;

/// Fixed prefix of one directory entry; UTF-8 key and block maxima follow.
#[derive(Debug, PartialEq, Eq)]
pub struct DirectoryEntry {
    pub key_len: u32,
    pub posting_kind: u32,
    pub codec: u32,
    pub offset: u64,
    pub docs: u64,
    pub blocks: u64,
}
impl DirectoryEntry {
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        let reserved = 0u32;
        for value in [self.key_len, self.posting_kind, self.codec, reserved] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        for value in [self.offset, self.docs, self.blocks] {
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
        if posting_kind != DOC_ID_KIND || codec != RAW_U64_CODEC || reserved != 0 {
            return Err(invalid("unsupported posting kind/codec or reserved field"));
        }
        Ok(Self {
            key_len,
            posting_kind,
            codec,
            offset: read_u64(&mut input)?,
            docs: read_u64(&mut input)?,
            blocks: read_u64(&mut input)?,
        })
    }
}
