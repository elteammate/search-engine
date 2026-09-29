use std::collections::HashMap;

use crate::index::source::PostingSource;

struct InvertedIndex<K, I> {
    atom_map: HashMap<K, usize>,
    posting_lists: Vec<Box<dyn PostingSource<Iterator = I>>>,
}
