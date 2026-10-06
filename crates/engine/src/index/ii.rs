use std::collections::HashMap;

use crate::index::{block::DocStep, dyn_source::DynPostingSource};

struct InvertedIndex<'a, K, D: DocStep> {
    atom_map: HashMap<K, usize>,
    posting_lists: Vec<Box<dyn DynPostingSource<D = D> + 'a>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{core::DocId, index::block::tests::OwnedBlock};

    #[test]
    fn index_holds_different_source_types_including_borrowed_storage() {
        let docs: Vec<DocId> = vec![2, 4];
        let index = InvertedIndex {
            atom_map: HashMap::from([("owned", 0), ("borrowed", 1)]),
            posting_lists: vec![
                Box::new(OwnedBlock(vec![1, 3, 5])),
                Box::new(docs.as_slice()),
            ],
        };
        assert_eq!(index.posting_lists[index.atom_map["owned"]].num_docs(), 3);
        assert_eq!(
            index.posting_lists[index.atom_map["borrowed"]].num_docs(),
            2
        );
    }
}
