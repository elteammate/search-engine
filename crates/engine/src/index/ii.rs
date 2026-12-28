//! Runtime-local term bindings. Each immutable source supplies its own
//! counts and can create independent document cursors.
use super::{
    block::PostingBlockHandle,
    cursor::{BlockCursor, Cursor},
    dyn_source::DynPostingSource,
};
use crate::{Term, core::DocId};
use std::{collections::HashMap, pin::Pin};

pub type PostingList<'a> = dyn DynPostingSource<D = DocId> + 'a;

pub type InvertedIndex<'a> = HashMap<Term, Box<PostingList<'a>>>;

/// RAM postings and prepared complements both borrow an immutable slice.
impl DynPostingSource for Box<[DocId]> {
    type D = DocId;
    fn num_docs(&self) -> u64 {
        self.len() as u64
    }

    fn num_blocks(&self) -> u64 {
        u64::from(!self.is_empty())
    }

    fn cursor(&self) -> Pin<Box<dyn Cursor<D = DocId> + '_>> {
        Box::pin(BlockCursor::new(PostingBlockHandle::into_iter(
            self.as_ref(),
        )))
    }
}

#[cfg(test)]
const fn d(value: u64) -> crate::core::DocId {
    assert!(value <= u32::MAX as u64);
    crate::core::DocId::new(value as u32).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{block::tests::OwnedBlock, cursor::CursorExt};
    use std::task::{Context, Poll, Waker};

    #[test]
    fn lookup_preserves_owned_and_borrowed_sources_and_counts() {
        let docs = [d(2), d(4)];
        let mut index = InvertedIndex::default();
        index.insert("owned".into(), Box::new(OwnedBlock(vec![d(1), d(3), d(5)])));
        index.insert("borrowed".into(), Box::new(docs.as_slice()));
        let (key, owned) = index.get_key_value("owned").unwrap();
        assert_eq!(key, "owned");
        assert_eq!((owned.num_docs(), owned.num_blocks()), (3, 1));
        assert!(!index.contains_key("missing"));
        let source = &index["borrowed"];
        assert_eq!(source.num_docs(), 2);
        let mut cursor = source.cursor();
        let mut out = [None; 3];
        let future = cursor.next_n(&mut out);
        assert!(matches!(
            std::pin::pin!(future)
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop())),
            Poll::Ready(Ok(2))
        ));
        assert_eq!(out, [Some(d(2)), Some(d(4)), None]);
    }

    #[test]
    fn replacement_updates_source_and_counts() {
        let mut index = InvertedIndex::default();
        assert!(
            index
                .insert("token".into(), Box::new(OwnedBlock(vec![d(1)])))
                .is_none()
        );
        let previous = index
            .insert("token".into(), Box::new(OwnedBlock(vec![d(2), d(4)])))
            .unwrap();
        assert_eq!(previous.num_docs(), 1);
        assert_eq!(index["token"].num_docs(), 2);
        assert_eq!(index.len(), 1);
    }
}
