use std::collections::HashMap;

use crate::index::source::PostingSource;

struct InvertedIndex<K, I: PostingSource> {
    atom_map: HashMap<K, usize>,
    posting_lists: Vec<I>,
}
