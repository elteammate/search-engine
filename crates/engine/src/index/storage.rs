use crate::{core::DocId, index::block_iter::DocStep};

pub mod ram;
pub mod skip_list;

/// A trait that represents a document stored somewhere with its additional
/// metadata in that same place. This generalizes the way inverted index stores
/// documents to support additional structures like coordinates.
pub trait StoredDoc: Send + Sync {
    type D: DocStep;

    fn doc(&self) -> DocId;

    fn into_step(&self) -> Self::D;
}

impl StoredDoc for DocId {
    type D = DocId;

    fn doc(&self) -> DocId {
        *self
    }

    fn into_step(&self) -> Self::D {
        *self
    }
}
