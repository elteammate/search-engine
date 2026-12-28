//! Optional shallow directory over immutable v2 posting payloads.
//! A block covers the same 64 article rows in each list. Its masks also
//! let us preserve the API's exact admission and row-pruning counts.
mod scan;
mod store;

use crate::{Term, article::filters::MetaBlock};
use serde::Serialize;
use std::{collections::HashMap, sync::Arc};

const WIDTH: usize = u64::BITS as usize;

#[derive(Default, Clone, Copy)]
struct Block {
    present: u64,
    titles: u64,
    // Cumulative end in the original payload, after the run skip table.
    end: u32,
    // Saturated maxima. The sentinel means "unbounded", never 65535.
    max_tf: [u16; 2],
}

pub(super) struct List {
    pub df: u32,
    pub english: u32,
    nonempty: u32,
    part: usize,
    start: u64,
    blocks: Vec<Block>,
}

impl List {
    pub fn bytes(&self) -> u32 {
        self.blocks.last().unwrap().end
    }
}

pub(super) struct Directory {
    pub terms: HashMap<Term, Arc<List>>,
    filters: Vec<MetaBlock>,
}

/// Counts of *coordinate payload* spans, excluding run headers, dictionaries
/// and the metadata loaded once at open. No estimate of OS cache misses.
#[derive(Default, Serialize, Debug)]
pub struct BlockWork {
    pub available: u64,
    pub read: u64,
    pub read_runs: u64,
    pub postings: u64,
    pub decoded: u64,
    pub bytes: u64,
    pub bytes_read: u64,
    pub rows_bypassed: u32,
}

/// Offline trace of the complete ordered lexical pool just before L2.
#[derive(Default, Serialize, Debug)]
pub struct SearchAudit {
    pub df: Vec<u32>,
    pub payload_bytes: u64,
    pub blocks: BlockWork,
    pub lexical: Vec<(u32, f64)>,
}

#[derive(Serialize, Debug)]
pub struct BlockInfo {
    pub terms: usize,
    pub smallest_df: u32,
    pub postings: u64,
    pub original_payload_bytes: u64,
    pub block_rows: usize,
    pub table_bytes: u64,
    pub filter_memory_bytes: u64,
    pub file_bytes: u64,
}
