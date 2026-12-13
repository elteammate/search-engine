//! Optional shallow directory over immutable v2 posting payloads.
//! A block covers the same 64 article rows in each list. Its masks also
//! let us preserve the API's exact admission and row-pruning counts.
mod store;

use crate::Term;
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
    part: usize,
    start: u64,
    blocks: Vec<Block>,
}

impl List {
    pub fn bytes(&self) -> u32 {
        self.blocks.last().unwrap().end
    }
}

pub(super) type Directory = HashMap<Term, Arc<List>>;

#[derive(Serialize, Debug)]
pub struct BlockInfo {
    pub terms: usize,
    pub smallest_df: u32,
    pub postings: u64,
    pub original_payload_bytes: u64,
    pub block_rows: usize,
    pub table_bytes: u64,
    pub file_bytes: u64,
}
