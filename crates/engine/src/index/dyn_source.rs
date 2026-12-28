//! Type erasure at the source-to-execution boundary.
//!
//! Any `PostingSource` can be used as `dyn DynPostingSource<D = ...>` via the
//! blanket implementation. Storage iterators and block handles remain concrete
//! inside each `SourceCursor`; only the document cursor is erased. This does
//! not expose storage-specific capabilities such as skipping spans.

use std::pin::Pin;

use super::{
    block::DocStep,
    cursor::Cursor,
    source::{PostingIter, PostingSource},
};

/// Dyn-compatible view of a posting source. Heterogeneous sources must share
/// one document-step type; metadata is preserved rather than erased to DocId.
///
/// Each call to `cursor` creates an independent traversal borrowing the source.
/// The source itself may contain non-static references. Boxed trait objects
/// containing such sources must use an explicit object lifetime (`+ 'a`).
/// Add `Send + Sync` to the source trait object if sharing it between threads
/// is required; returned cursors are thread-local and do not require `Send`.
pub trait DynPostingSource {
    type D: DocStep;

    fn cursor(&self) -> Pin<Box<dyn Cursor<D = Self::D> + '_>>;

    fn num_docs(&self) -> u64;

    fn num_blocks(&self) -> u64;
}

impl<S: PostingSource + ?Sized> DynPostingSource for S {
    type D = S::D;

    fn cursor(&self) -> Pin<Box<dyn Cursor<D = Self::D> + '_>> {
        Box::pin(self.posting_iter().into_cursor())
    }

    fn num_docs(&self) -> u64 {
        PostingSource::num_docs(self)
    }

    fn num_blocks(&self) -> u64 {
        PostingSource::num_blocks(self)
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
    use crate::{
        core::DocId,
        index::{block::AdvanceDoc, cursor::CursorExt},
    };
    use std::io;
    use std::{
        sync::Arc,
        task::{Context, Poll, Waker},
    };

    // A source with owned block handles, unlike the borrowed single-block source.
    struct SharedBlocks(Vec<Arc<[DocId]>>);
    struct SharedIter<'a> {
        source: &'a SharedBlocks,
        position: usize,
    }

    impl PostingSource for SharedBlocks {
        type D = DocId;
        type Iterator<'a> = SharedIter<'a>;
        fn posting_iter(&self) -> Self::Iterator<'_> {
            SharedIter {
                source: self,
                position: 0,
            }
        }

        fn num_docs(&self) -> u64 {
            self.0.iter().map(|b| b.len() as u64).sum()
        }

        fn num_blocks(&self) -> u64 {
            self.0.len() as u64
        }
    }

    impl<'a> PostingIter<'a> for SharedIter<'a> {
        type Block = Arc<[DocId]>;
        fn block_position(&self) -> u64 {
            self.position as u64
        }

        async fn next_block(&mut self) -> io::Result<Option<Self::Block>> {
            let Some(block) = self.source.0.get(self.position).cloned() else {
                return Ok(None);
            };
            self.position += 1;
            Ok(Some(block))
        }

        async fn advance(&mut self, _: DocId) -> io::Result<Option<Self::Block>> {
            self.next_block().await
        }
    }

    fn ready<T, F: Future<Output = io::Result<T>>>(future: F) -> T {
        match std::pin::pin!(future)
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(value) => value.unwrap(),
            Poll::Pending => panic!("in-memory test source suspended"),
        }
    }

    #[test]
    fn mixed_sources_preserve_counts_borrows_and_independent_seekable_cursors() {
        let docs: Vec<DocId> = vec![d(1), d(3), d(5)];
        let sources: Vec<Box<dyn DynPostingSource<D = DocId> + '_>> = vec![
            Box::new(docs.as_slice()),
            Box::new(SharedBlocks(vec![
                Arc::from([d(1), d(3)]),
                Arc::from([d(5)]),
            ])),
            Box::new(SharedBlocks(vec![])),
        ];
        for (i, source) in sources[..2].iter().enumerate() {
            assert_eq!(source.num_docs(), 3);
            assert_eq!(source.num_blocks(), i as u64 + 1);
            let mut first = source.cursor();
            let mut second = source.cursor();
            assert!(
                matches!(ready(first.advance(d(4))), AdvanceDoc::NotFound(doc0) if doc0.get() == d(5).get())
            );
            assert_eq!(ready(second.next()), Some(d(1)));
            assert!(
                matches!(ready(first.advance(d(5))), AdvanceDoc::Found(doc0) if doc0.get() == d(5).get())
            );
            assert_eq!(ready(first.next()), Some(d(5)));
            assert_eq!(ready(first.next()), None);
            assert!(matches!(ready(first.advance(d(1))), AdvanceDoc::End));
            assert_eq!(ready(second.next()), Some(d(3)));
            assert_eq!(ready(second.next()), Some(d(5)));
            assert_eq!(ready(second.next()), None);
            assert_eq!(ready(source.cursor().next()), Some(d(1)));
        }
        assert_eq!((sources[2].num_docs(), sources[2].num_blocks()), (0, 0));
        let mut empty = sources[2].cursor();
        assert_eq!(ready(empty.next()), None);
        assert!(matches!(ready(empty.advance(d(1))), AdvanceDoc::End));
    }

    #[test]
    fn dropping_erased_cursor_releases_its_loaded_handle() {
        let block: Arc<[DocId]> = Arc::from([d(1), d(3)]);
        let source: Box<dyn DynPostingSource<D = DocId> + Send + Sync> =
            Box::new(SharedBlocks(vec![block.clone()]));
        assert_eq!(Arc::strong_count(&block), 2);
        let mut cursor = source.cursor();
        assert_eq!(ready(cursor.next()), Some(d(1)));
        assert_eq!(Arc::strong_count(&block), 3);
        drop(cursor);
        assert_eq!(Arc::strong_count(&block), 2);
        drop(source);
        assert_eq!(Arc::strong_count(&block), 1);
    }
}
