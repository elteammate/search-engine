//! Versions 1 and 2 uncompressed, immutable posting files on a Monoio runtime.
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
//! Version 1 remains readable without inline maxima.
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
