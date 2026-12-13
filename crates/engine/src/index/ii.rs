use std::{borrow::Borrow, collections::HashMap, hash::Hash};

use crate::{core::DocId, index::dyn_source::DynPostingSource};

/// The document/metadata shape requested by a query. This is independent of
/// the codec or storage medium used for the posting list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostingKind {
    DocId,
}

/// A source whose variant preserves its concrete document-step type.
/// Future variants can carry sources with richer steps without making the
/// entire inverted index generic over one step type.
pub enum PostingSource<'a> {
    DocId(Box<dyn DynPostingSource<D = DocId> + 'a>),
}

impl PostingSource<'_> {
    pub fn kind(&self) -> PostingKind {
        match self {
            Self::DocId(_) => PostingKind::DocId,
        }
    }
}

/// Logical list metadata; physical offsets and codec details belong to the
/// eventual file format. Counts are captured when the list is constructed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostingListMetadata<K> {
    pub key: K,
    pub num_docs: u64,
    pub num_blocks: u64,
}

/// A posting source together with metadata describing its immutable snapshot.
/// Replace the entry when publishing an updated list.
pub struct PostingList<'a, K> {
    metadata: PostingListMetadata<K>,
    source: PostingSource<'a>,
}

impl<'a, K> PostingList<'a, K> {
    pub fn new(key: K, source: PostingSource<'a>) -> Self {
        let metadata = match &source {
            PostingSource::DocId(source) => PostingListMetadata {
                key,
                num_docs: source.num_docs(),
                num_blocks: source.num_blocks(),
            },
        };
        Self { metadata, source }
    }

    pub fn metadata(&self) -> &PostingListMetadata<K> {
        &self.metadata
    }

    /// Request a specific step shape. An unsupported kind returns `None`;
    /// matching the returned variant exposes the correctly typed source.
    pub fn source(&self, kind: PostingKind) -> Option<&PostingSource<'a>> {
        (self.source.kind() == kind).then_some(&self.source)
    }
}

pub struct InvertedIndex<'a, K> {
    atom_map: HashMap<K, usize>,
    posting_lists: Vec<PostingList<'a, K>>,
}

impl<K> Default for InvertedIndex<'_, K> {
    fn default() -> Self {
        Self {
            atom_map: HashMap::new(),
            posting_lists: Vec::new(),
        }
    }
}

impl<'a, K: Eq + Hash + Clone> InvertedIndex<'a, K> {
    /// Add a list, or replace an existing token's list without changing its slot.
    pub fn insert(&mut self, list: PostingList<'a, K>) -> Option<PostingList<'a, K>> {
        if let Some(&slot) = self.atom_map.get(&list.metadata.key) {
            return Some(std::mem::replace(&mut self.posting_lists[slot], list));
        }
        self.atom_map
            .insert(list.metadata.key.clone(), self.posting_lists.len());
        self.posting_lists.push(list);
        None
    }

    pub fn get<Q: Eq + Hash + ?Sized>(&self, token: &Q) -> Option<&PostingList<'a, K>>
    where
        K: Borrow<Q>,
    {
        self.atom_map
            .get(token)
            .map(|&slot| &self.posting_lists[slot])
    }

    pub fn source<Q: Eq + Hash + ?Sized>(
        &self,
        token: &Q,
        kind: PostingKind,
    ) -> Option<&PostingSource<'a>>
    where
        K: Borrow<Q>,
    {
        self.get(token)?.source(kind)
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
    fn typed_lookup_preserves_owned_and_borrowed_sources_and_metadata() {
        let docs: Vec<DocId> = vec![d(2), d(4)];
        let mut index = InvertedIndex::default();
        index.insert(PostingList::new(
            "owned".to_string(),
            PostingSource::DocId(Box::new(OwnedBlock(vec![d(1), d(3), d(5)]))),
        ));
        index.insert(PostingList::new(
            "borrowed".to_string(),
            PostingSource::DocId(Box::new(docs.as_slice())),
        ));
        assert_eq!(
            *index.get("owned").unwrap().metadata(),
            PostingListMetadata {
                key: "owned".to_string(),
                num_docs: 3,
                num_blocks: 1
            }
        );
        assert_eq!(index.get("borrowed").unwrap().metadata().num_docs, 2);
        assert!(index.source("missing", PostingKind::DocId).is_none());
        let PostingSource::DocId(source) = index.source("borrowed", PostingKind::DocId).unwrap();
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
    fn replacement_updates_source_and_metadata_without_leaking_slots() {
        let mut index = InvertedIndex::default();
        let list =
            |docs| PostingList::new("token", PostingSource::DocId(Box::new(OwnedBlock(docs))));
        assert!(index.insert(list(vec![d(1)])).is_none());
        let previous = index.insert(list(vec![d(2), d(4)])).unwrap();
        assert_eq!(previous.metadata().num_docs, 1);
        assert_eq!(index.get("token").unwrap().metadata().num_docs, 2);
        assert_eq!(index.posting_lists.len(), 1);
        assert_eq!(index.atom_map["token"], 0);
    }
}
