use std::io;
use std::{
    future::poll_fn,
    pin::Pin,
    task::{Context, Poll},
};

use crate::{
    core::DocId,
    index::{
        block::{AdvanceDoc, AdvanceResult, PostingBlockHandle, PostingBlockIter},
        cursor::{Cursor, CursorExt},
        source::{PostingIter, PostingIterSkipSpans},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Next,
    Peek,
    Advance(DocId),
}

type BlockLoad<'a, S, B> = Pin<Box<dyn Future<Output = (S, io::Result<Option<B>>)> + 'a>>;

/// Document cursor that loads and seeks across posting blocks automatically.
///
/// Resident reads/seeks are synchronous. At a block boundary, one boxed future
/// owns the source iterator until the load finishes, avoiding self-references.
/// Dropping an async wrapper leaves that load in this cursor; resume the same
/// operation or drop the cursor, as specified by `Cursor`. I/O errors are
/// terminal: later reads/seeks report the saved failure instead of exhaustion.
pub struct SourceCursor<'a, S: PostingIter<'a>> {
    source_iter: Option<S>,
    loading: Option<BlockLoad<'a, S, S::Block>>,
    source_position: u64,
    exhausted: bool,
    failure: Option<(io::ErrorKind, String)>,
    operation: Option<Operation>,
    advance_stats: Option<SourceAdvanceStats<<S::Block as PostingBlockHandle>::D>>,
    block_iter: Option<<S::Block as PostingBlockHandle>::Iterator>,
}

// Only the future inside `loading` is pinned (in its own heap allocation).
// Source, block cursor, and step values are never structurally pinned.
impl<'a, S: PostingIter<'a>> Unpin for SourceCursor<'a, S> {}

pub struct SourceAdvanceStats<D> {
    /// Blocks returned by the source during this operation, including loads
    /// completed across multiple polls. Excludes skipped and pre-buffered blocks.
    pub num_blocks_loaded: usize,
    /// Result of the last block-level advance. `skipped` is local to that
    /// attempt, not a total across blocks. If no block was examined, this is
    /// End with zero skipped documents.
    pub last_block_result: AdvanceResult<D>,
}

impl<D> Default for SourceAdvanceStats<D> {
    fn default() -> Self {
        Self {
            num_blocks_loaded: 0,
            last_block_result: AdvanceResult {
                skipped: 0,
                result: AdvanceDoc::End,
            },
        }
    }
}

impl<'a, S> SourceCursor<'a, S>
where
    S: PostingIter<'a> + 'a,
{
    pub fn new(source_iter: S) -> Self {
        let source_position = source_iter.block_position();
        Self {
            source_iter: Some(source_iter),
            loading: None,
            source_position,
            exhausted: false,
            failure: None,
            operation: None,
            advance_stats: None,
            block_iter: None,
        }
    }

    /// Zero-based ordinal of the buffered block, or the source's next unread
    /// block when none is buffered. At exhaustion this is the total block count.
    /// During a pending load, reports the position before that load began.
    /// A drained block remains buffered until the next read or seek.
    pub fn block_position(&self) -> u64 {
        self.source_position - u64::from(self.block_iter.is_some())
    }

    /// Offset of the next unread document in the buffered block. Equals the
    /// block's length when drained, and zero when no block is buffered.
    pub fn block_document_offset(&self) -> u64 {
        self.block_iter
            .as_ref()
            .map_or(0, PostingBlockIter::document_offset)
    }

    fn begin(&mut self, operation: Operation) {
        if let Some(pending) = self.operation {
            assert_eq!(
                pending, operation,
                "resume the pending document operation before starting another"
            );
        } else {
            self.operation = Some(operation);
        }
    }

    /// Poll a block load, retaining both the future and source across Pending.
    fn poll_load(
        &mut self,
        cx: &mut Context<'_>,
        operation: Operation,
        demand: usize,
    ) -> Poll<io::Result<bool>> {
        if self.exhausted {
            return Poll::Ready(Ok(false));
        }

        if self.loading.is_none() {
            let mut source = self
                .source_iter
                .take()
                .expect("source is held by a pending load");
            source.set_batch_hint(demand);
            self.loading = Some(Box::pin(async move {
                let block = match operation {
                    Operation::Next | Operation::Peek => source.next_block().await,
                    Operation::Advance(target) => source.advance(target).await,
                };
                (source, block)
            }));
        }

        let (source, block) = std::task::ready!(self.loading.as_mut().unwrap().as_mut().poll(cx));
        self.loading = None;
        self.source_position = source.block_position();
        self.source_iter = Some(source);
        let block = match block {
            Ok(block) => block,
            Err(error) => {
                self.failure = Some((error.kind(), error.to_string()));
                self.operation = None;
                self.advance_stats = None;

                return Poll::Ready(Err(error));
            }
        };

        match block {
            Some(block) => {
                self.block_iter = Some(block.into_iter());
                Poll::Ready(Ok(true))
            }
            None => {
                self.exhausted = true;
                Poll::Ready(Ok(false))
            }
        }
    }

    pub async fn next(&mut self) -> io::Result<Option<<S::Block as PostingBlockHandle>::D>> {
        CursorExt::next(self).await
    }

    /// Seek without consuming the matching or next greater document.
    /// Retries when the source returns a block below the target. Statistics
    /// survive Pending and dropping/recreating this operation's async wrapper.
    pub async fn advance_details(
        &mut self,
        target: DocId,
    ) -> io::Result<SourceAdvanceStats<<S::Block as PostingBlockHandle>::D>> {
        poll_fn(|cx| Pin::new(&mut *self).poll_advance_details(cx, target)).await
    }

    pub fn poll_advance_details(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        target: DocId,
    ) -> Poll<io::Result<SourceAdvanceStats<<S::Block as PostingBlockHandle>::D>>> {
        let this = self.get_mut();
        if let Some((kind, message)) = &this.failure {
            return Poll::Ready(Err(io::Error::new(*kind, message.clone())));
        }
        this.begin(Operation::Advance(target));
        this.advance_stats.get_or_insert_with(Default::default);

        loop {
            if let Some(block_iter) = this.block_iter.as_mut() {
                let stats = this.advance_stats.as_mut().unwrap();
                stats.last_block_result = block_iter.advance(target);

                if !matches!(stats.last_block_result.result, AdvanceDoc::End) {
                    this.operation = None;
                    return Poll::Ready(Ok(this.advance_stats.take().unwrap()));
                }
            }
            this.block_iter = None;
            if !std::task::ready!(this.poll_load(cx, Operation::Advance(target), 1))? {
                this.operation = None;
                return Poll::Ready(Ok(this.advance_stats.take().unwrap()));
            }
            this.advance_stats.as_mut().unwrap().num_blocks_loaded += 1;
        }
    }

    pub async fn advance(
        &mut self,
        target: DocId,
    ) -> io::Result<AdvanceDoc<<S::Block as PostingBlockHandle>::D>> {
        CursorExt::advance(self, target).await
    }
}

impl<'a, S: PostingIter<'a> + 'a> Cursor for SourceCursor<'a, S> {
    type D = <S::Block as PostingBlockHandle>::D;

    fn poll_peek(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<Self::D>>> {
        let this = self.get_mut();
        if let Some((kind, message)) = &this.failure {
            return Poll::Ready(Err(io::Error::new(*kind, message.clone())));
        }
        this.begin(Operation::Peek);
        loop {
            if let Some(step) = this.block_iter.as_mut().and_then(|block| block.peek()) {
                this.operation = None;
                return Poll::Ready(Ok(Some(step)));
            }
            this.block_iter = None;
            if !std::task::ready!(this.poll_load(cx, Operation::Peek, 1))? {
                this.operation = None;
                return Poll::Ready(Ok(None));
            }
        }
    }

    fn poll_advance_batch(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        targets: &[DocId],
        out: &mut [Option<AdvanceDoc<Self::D>>],
    ) -> Poll<io::Result<usize>> {
        let size = targets.len().min(out.len());
        if size == 0 {
            return Poll::Ready(Ok(0));
        }

        let this = self.get_mut();
        if let Some((kind, message)) = &this.failure {
            return Poll::Ready(Err(io::Error::new(*kind, message.clone())));
        }

        let mut written = 0;

        // A scalar seek may have suspended before its caller switched to the
        // equivalent batch operation. Finish its existing statistics/state first.
        if this.advance_stats.is_some() {
            let result = std::task::ready!(Pin::new(&mut *this).poll_advance(cx, targets[0]))?;
            out[0] = Some(result);
            written = 1;
        }

        while written < size {
            this.begin(Operation::Advance(targets[written]));
            if let Some(block) = this.block_iter.as_mut() {
                written +=
                    block.advance_batch_in_block(&targets[written..size], &mut out[written..size]);
                this.operation = None;
                if written == size {
                    break;
                }
                this.block_iter = None;
            }
            this.begin(Operation::Advance(targets[written]));
            match this.poll_load(cx, Operation::Advance(targets[written]), size - written) {
                Poll::Pending if written == 0 => return Poll::Pending,
                Poll::Pending => return Poll::Ready(Ok(written)),
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Ready(Ok(false)) => {
                    for slot in &mut out[written..size] {
                        *slot = Some(AdvanceDoc::End);
                    }
                    written = size;
                }
                Poll::Ready(Ok(true)) => {}
            }
        }
        this.operation = None;
        Poll::Ready(Ok(written))
    }

    fn poll_next_n(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut [Option<Self::D>],
    ) -> Poll<io::Result<usize>> {
        if out.is_empty() {
            return Poll::Ready(Ok(0));
        }

        let this = self.get_mut();
        if let Some((kind, message)) = &this.failure {
            return Poll::Ready(Err(io::Error::new(*kind, message.clone())));
        }
        this.begin(Operation::Next);
        let mut written = 0;

        loop {
            if let Some(block) = this.block_iter.as_mut() {
                let n = block.next_n(&mut out[written..]);
                written += n;

                if written == out.len() {
                    this.operation = None;
                    return Poll::Ready(Ok(written));
                }
                // A block batch may legitimately be short without exhaustion.
                if n > 0 {
                    continue;
                }
            }
            this.block_iter = None;
            match this.poll_load(cx, Operation::Next, out.len() - written) {
                Poll::Pending if written == 0 => return Poll::Pending,
                Poll::Pending => return Poll::Ready(Ok(written)),
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Ready(Ok(false)) => {
                    this.operation = None;
                    return Poll::Ready(Ok(written));
                }
                Poll::Ready(Ok(true)) => {}
            }
        }
    }

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<Self::D>>> {
        let this = self.get_mut();
        if let Some((kind, message)) = &this.failure {
            return Poll::Ready(Err(io::Error::new(*kind, message.clone())));
        }
        this.begin(Operation::Next);
        loop {
            if let Some(block_iter) = this.block_iter.as_mut() {
                if let Some(doc) = block_iter.next() {
                    this.operation = None;
                    return Poll::Ready(Ok(Some(doc)));
                }
            }
            this.block_iter = None;
            if !std::task::ready!(this.poll_load(cx, Operation::Next, 1))? {
                this.operation = None;
                return Poll::Ready(Ok(None));
            }
        }
    }

    fn poll_advance(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        target: DocId,
    ) -> Poll<io::Result<AdvanceDoc<Self::D>>> {
        self.poll_advance_details(cx, target)
            .map(|stats| stats.map(|stats| stats.last_block_result.result))
    }
}

impl<'a, S> SourceCursor<'a, S>
where
    S: PostingIterSkipSpans<'a> + 'a,
{
    /// Discard the buffered block and skip spans starting at the source's next
    /// unread block. That block may already belong to the following span.
    /// Skipping zero spans leaves both cursors unchanged.
    ///
    /// Panics for a positive skip while a document operation is pending.
    pub fn skip_spans(&mut self, num: u64) {
        if num == 0 {
            return;
        }
        assert!(
            self.operation.is_none(),
            "cannot skip spans during a pending document operation"
        );
        let source = self.source_iter.as_mut().unwrap();
        source.skip_spans(num);
        self.source_position = source.block_position();
        self.block_iter = None;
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
    use crate::index::{
        block::{PostingBlock, tests::OwnedBlock},
        source::PostingSource,
    };
    use std::{
        pin::pin,
        task::{Context, Poll, Waker},
    };

    struct Blocks<'a> {
        blocks: &'a [OwnedBlock],
        position: usize,
        seek: bool,
    }

    impl<'a> PostingIter<'a> for Blocks<'a> {
        type Block = &'a OwnedBlock;

        fn block_position(&self) -> u64 {
            self.position as u64
        }

        async fn next_block(&mut self) -> io::Result<Option<&'a OwnedBlock>> {
            let Some(block) = self.blocks.get(self.position) else {
                return Ok(None);
            };
            self.position += 1;
            Ok(Some(block))
        }

        async fn advance(&mut self, target: DocId) -> io::Result<Option<&'a OwnedBlock>> {
            if self.seek {
                while self
                    .blocks
                    .get(self.position)
                    .is_some_and(|b| b.last() < target)
                {
                    self.position += 1;
                }
            }
            self.next_block().await
        }
    }

    fn ready<T, F: Future<Output = io::Result<T>>>(future: F) -> T {
        match pin!(future)
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(value) => value.unwrap(),
            Poll::Pending => panic!("in-memory iterator should be ready immediately"),
        }
    }

    #[test]
    fn next_crosses_blocks_and_handles_empty_sources() {
        let blocks = [
            OwnedBlock(vec![d(1), d(3)]),
            OwnedBlock(vec![d(5)]),
            OwnedBlock(vec![d(8), d(10)]),
        ];
        let mut iter = SourceCursor::new(Blocks {
            blocks: &blocks,
            position: 0,
            seek: false,
        });
        for doc in [d(1), d(3), d(5), d(8), d(10)] {
            assert_eq!(ready(iter.next()), Some(doc));
        }
        assert_eq!(ready(iter.next()), None);
        assert!(matches!(ready(iter.advance(d(1))), AdvanceDoc::End));
        let mut empty = SourceCursor::new(Blocks {
            blocks: &[],
            position: 0,
            seek: true,
        });
        let stats = ready(empty.advance_details(d(1)));
        assert_eq!(stats.num_blocks_loaded, 0);
        assert_eq!(stats.last_block_result.skipped, 0);
        assert!(matches!(stats.last_block_result.result, AdvanceDoc::End));
        assert_eq!(ready(empty.next()), None);
    }

    #[test]
    fn advance_retries_lower_blocks_and_does_not_consume_the_result() {
        let blocks = [
            OwnedBlock(vec![d(1), d(3)]),
            OwnedBlock(vec![d(5)]),
            OwnedBlock(vec![d(8), d(10)]),
        ];
        for seek in [false, true] {
            let mut iter = SourceCursor::new(Blocks {
                blocks: &blocks,
                position: 0,
                seek,
            });
            let stats = ready(iter.advance_details(d(9)));
            assert_eq!(
                (iter.block_position(), iter.block_document_offset()),
                (2, 1)
            );
            assert_eq!(stats.num_blocks_loaded, if seek { 1 } else { 3 });
            assert_eq!(stats.last_block_result.skipped, 1);
            assert!(matches!(
                stats.last_block_result.result,
                AdvanceDoc::NotFound(doc0) if doc0.get() == d(10).get()));
            let stats = ready(iter.advance_details(d(10)));
            assert_eq!(
                (iter.block_position(), iter.block_document_offset()),
                (2, 1)
            );
            assert_eq!(stats.num_blocks_loaded, 0);
            assert_eq!(stats.last_block_result.skipped, 0);
            assert!(matches!(
                stats.last_block_result.result,
                AdvanceDoc::Found(doc0) if doc0.get() == d(10).get()));
            assert!(
                matches!(ready(iter.advance(d(1))), AdvanceDoc::NotFound(doc0) if doc0.get() == d(10).get())
            );
            assert_eq!(ready(iter.next()), Some(d(10)));
            assert_eq!(
                (iter.block_position(), iter.block_document_offset()),
                (2, 2)
            );
            assert_eq!(ready(iter.next()), None);
            assert_eq!(
                (iter.block_position(), iter.block_document_offset()),
                (3, 0)
            );
        }
    }

    #[test]
    fn advance_details_reports_only_the_last_block_attempt() {
        let blocks = [
            OwnedBlock(vec![d(1), d(3)]),
            OwnedBlock(vec![d(5), d(7), d(9)]),
        ];
        let mut iter = SourceCursor::new(Blocks {
            blocks: &blocks,
            position: 0,
            seek: false,
        });
        assert_eq!(ready(iter.next()), Some(d(1)));
        let stats = ready(iter.advance_details(d(8)));
        assert_eq!(stats.num_blocks_loaded, 1);
        assert_eq!(stats.last_block_result.skipped, 2);
        assert!(matches!(
            stats.last_block_result.result,
            AdvanceDoc::NotFound(doc0) if doc0.get() == d(9).get()));
        let stats = ready(iter.advance_details(d(10)));
        assert_eq!(stats.num_blocks_loaded, 0);
        assert_eq!(stats.last_block_result.skipped, 1);
        assert!(matches!(stats.last_block_result.result, AdvanceDoc::End));
        let stats = ready(iter.advance_details(d(10)));
        assert_eq!(stats.last_block_result.skipped, 0);

        let mut iter = SourceCursor::new(Blocks {
            blocks: &blocks,
            position: 0,
            seek: true,
        });
        let stats = ready(iter.advance_details(d(10)));
        assert_eq!(stats.num_blocks_loaded, 0);
        assert_eq!(stats.last_block_result.skipped, 0);
        assert!(matches!(stats.last_block_result.result, AdvanceDoc::End));
    }

    #[test]
    fn skip_zero_preserves_buffer_and_positive_skip_discards_it() {
        let block = OwnedBlock(vec![d(1), d(3), d(5)]);
        let mut iter = SourceCursor::new(block.posting_iter());
        iter.skip_spans(0);
        assert_eq!(ready(iter.next()), Some(d(1)));
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (0, 1)
        );
        iter.skip_spans(0);
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (0, 1)
        );
        assert_eq!(ready(iter.next()), Some(d(3)));
        iter.skip_spans(1);
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (1, 0)
        );
        assert_eq!(ready(iter.next()), None);
        assert!(matches!(ready(iter.advance(d(1))), AdvanceDoc::End));
    }

    #[test]
    fn positions_follow_reads_seeks_and_block_transitions() {
        let blocks = [
            OwnedBlock(vec![d(1), d(3), d(5), d(7)]),
            OwnedBlock(vec![d(9), d(11)]),
        ];
        let mut iter = SourceCursor::new(Blocks {
            blocks: &blocks,
            position: 0,
            seek: true,
        });
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (0, 0)
        );
        assert_eq!(ready(iter.next()), Some(d(1)));
        assert!(
            matches!(ready(iter.advance(d(5))), AdvanceDoc::Found(doc0) if doc0.get() == d(5).get())
        );
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (0, 2)
        );
        assert!(
            matches!(ready(iter.advance(d(7))), AdvanceDoc::Found(doc0) if doc0.get() == d(7).get())
        );
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (0, 3)
        );
        assert_eq!(ready(iter.next()), Some(d(7)));
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (0, 4)
        );
        assert_eq!(ready(iter.next()), Some(d(9)));
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (1, 1)
        );
        assert!(matches!(ready(iter.advance(d(12))), AdvanceDoc::End));
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (2, 0)
        );

        // Construction can start from an already advanced source cursor.
        let mut iter = SourceCursor::new(Blocks {
            blocks: &blocks,
            position: 1,
            seek: true,
        });
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (1, 0)
        );
        assert!(matches!(ready(iter.advance(d(12))), AdvanceDoc::End));
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (2, 0)
        );
    }

    struct LoadedBlocks<'a> {
        blocks: &'a [&'a [DocId]],
        position: usize,
        loaded: &'a std::sync::Mutex<Vec<std::sync::Weak<[DocId]>>>,
    }

    impl<'a> PostingIter<'a> for LoadedBlocks<'a> {
        type Block = std::sync::Arc<[DocId]>;

        fn block_position(&self) -> u64 {
            self.position as u64
        }

        async fn next_block(&mut self) -> io::Result<Option<Self::Block>> {
            let Some(&docs) = self.blocks.get(self.position) else {
                return Ok(None);
            };

            let block = std::sync::Arc::<[DocId]>::from(docs);
            self.loaded
                .lock()
                .unwrap()
                .push(std::sync::Arc::downgrade(&block));
            self.position += 1;
            Ok(Some(block))
        }

        async fn advance(&mut self, _: DocId) -> io::Result<Option<Self::Block>> {
            self.next_block().await
        }
    }

    #[test]
    fn loaded_blocks_are_released_when_replaced_or_cursor_dropped() {
        let loaded = std::sync::Mutex::new(Vec::new());
        let mut iter = SourceCursor::new(LoadedBlocks {
            blocks: &[&const { [d(1), d(3)] }, &const { [d(5), d(7)] }],
            position: 0,
            loaded: &loaded,
        });
        assert_eq!(ready(iter.next()), Some(d(1)));
        assert!(loaded.lock().unwrap()[0].upgrade().is_some());
        assert!(
            matches!(ready(iter.advance(d(5))), AdvanceDoc::Found(doc0) if doc0.get() == d(5).get())
        );
        assert_eq!(iter.block_position(), 1);
        assert_eq!(iter.block_document_offset(), 0);
        assert!(loaded.lock().unwrap()[0].upgrade().is_none());
        assert!(loaded.lock().unwrap()[1].upgrade().is_some());
        drop(iter);
        assert!(loaded.lock().unwrap()[1].upgrade().is_none());

        let mut iter = SourceCursor::new(LoadedBlocks {
            blocks: &[&const { [d(1)] }, &const { [d(3)] }],
            position: 0,
            loaded: &loaded,
        });
        assert_eq!(ready(iter.next()), Some(d(1)));
        assert_eq!(ready(iter.next()), Some(d(3)));
        assert!(loaded.lock().unwrap()[2].upgrade().is_none());
        assert_eq!(ready(iter.next()), None);
        assert!(loaded.lock().unwrap()[3].upgrade().is_none());
    }

    #[test]
    fn loaded_handle_can_outlive_its_source_iterator() {
        let loaded = std::sync::Mutex::new(Vec::new());
        let handle = {
            let mut source = LoadedBlocks {
                blocks: &[&const { [d(1), d(3)] }],
                position: 0,
                loaded: &loaded,
            };
            ready(source.next_block()).unwrap()
        };

        let mut cursor = PostingBlockHandle::into_iter(handle);
        assert_eq!(cursor.next(), Some(d(1)));
        assert!(loaded.lock().unwrap()[0].upgrade().is_some());
        drop(cursor);
        assert!(loaded.lock().unwrap()[0].upgrade().is_none());
    }
}

#[cfg(test)]
mod pending_tests {
    use super::*;
    use crate::index::block::tests::OwnedBlock;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    use std::task::{Wake, Waker};

    #[derive(Default)]
    struct Gate {
        permitted: AtomicBool,
        waker: Mutex<Option<Waker>>,
        started: AtomicUsize,
        dropped: AtomicUsize,
    }

    impl Gate {
        fn release(&self) {
            self.permitted.store(true, Ordering::SeqCst);
            let waker = self.waker.lock().unwrap().take();

            if let Some(waker) = waker {
                waker.wake();
            }
        }
    }

    struct Delayed<'a> {
        blocks: &'a [OwnedBlock],
        position: usize,
        gate: Arc<Gate>,
    }

    impl Drop for Delayed<'_> {
        fn drop(&mut self) {
            self.gate.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl<'a> PostingIter<'a> for Delayed<'a> {
        type Block = &'a OwnedBlock;
        fn block_position(&self) -> u64 {
            self.position as u64
        }

        async fn next_block(&mut self) -> io::Result<Option<Self::Block>> {
            self.gate.started.fetch_add(1, Ordering::SeqCst);
            poll_fn(|cx| {
                *self.gate.waker.lock().unwrap() = Some(cx.waker().clone());
                if self.gate.permitted.swap(false, Ordering::SeqCst) {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            })
            .await;
            let Some(block) = self.blocks.get(self.position) else {
                return Ok(None);
            };
            self.position += 1;
            Ok(Some(block))
        }

        async fn advance(&mut self, _: DocId) -> io::Result<Option<Self::Block>> {
            // Deliberately conservative: SourceCursor must retry lower blocks.
            self.next_block().await
        }
    }

    #[derive(Default)]
    struct WakeCount(AtomicUsize);
    impl Wake for WakeCount {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn pending_peek_resumes_without_consuming_or_restarting_io() {
        let blocks = [OwnedBlock(vec![d(1), d(3)])];
        let gate = Arc::new(Gate::default());
        let mut cursor = SourceCursor::new(Delayed {
            blocks: &blocks,
            position: 0,
            gate: gate.clone(),
        });
        let cx = &mut Context::from_waker(Waker::noop());
        {
            let mut peek = std::pin::pin!(CursorExt::peek(&mut cursor));
            assert!(peek.as_mut().poll(cx).is_pending());
        }
        assert!(Pin::new(&mut cursor).poll_peek(cx).is_pending());
        assert_eq!(gate.started.load(Ordering::SeqCst), 1);
        gate.release();

        for _ in 0..2 {
            assert!(matches!(Pin::new(&mut cursor).poll_peek(cx),
                Poll::Ready(Ok(Some(id))) if id == d(1)));
            assert_eq!(cursor.block_document_offset(), 0);
        }
        assert!(matches!(Pin::new(&mut cursor).poll_next(cx),
            Poll::Ready(Ok(Some(id))) if id == d(1)));
        assert!(matches!(Pin::new(&mut cursor).poll_peek(cx),
            Poll::Ready(Ok(Some(id))) if id == d(3)));
        assert_eq!(cursor.block_document_offset(), 1);
    }

    #[test]
    fn pending_load_survives_dropped_wrapper_and_uses_latest_waker() {
        let blocks = [OwnedBlock(vec![d(1), d(3)])];
        let gate = Arc::new(Gate::default());
        let mut iter = SourceCursor::new(Delayed {
            blocks: &blocks,
            position: 0,
            gate: gate.clone(),
        });
        let first = Arc::new(WakeCount::default());
        let second = Arc::new(WakeCount::default());
        let first_waker = Waker::from(first.clone());
        let second_waker = Waker::from(second.clone());
        {
            let mut future = std::pin::pin!(iter.next());
            assert!(
                future
                    .as_mut()
                    .poll(&mut Context::from_waker(&first_waker))
                    .is_pending()
            );
        }
        assert_eq!(iter.block_position(), 0);
        assert!(
            Pin::new(&mut iter)
                .poll_next(&mut Context::from_waker(&second_waker))
                .is_pending()
        );
        assert_eq!(gate.started.load(Ordering::SeqCst), 1);
        gate.release();
        assert_eq!(first.0.load(Ordering::SeqCst), 0);
        assert_eq!(second.0.load(Ordering::SeqCst), 1);
        let cx = &mut Context::from_waker(&second_waker);
        assert!(matches!(
            Pin::new(&mut iter).poll_next(cx),
            Poll::Ready(Ok(Some(doc0))) if doc0.get() == d(1).get()));
        assert_eq!(iter.block_document_offset(), 1);
        assert!(matches!(
            Pin::new(&mut iter).poll_next(cx),
            Poll::Ready(Ok(Some(doc0))) if doc0.get() == d(3).get()));
        assert_eq!(gate.started.load(Ordering::SeqCst), 1);
        assert!(Pin::new(&mut iter).poll_next(cx).is_pending());
        assert_eq!(iter.block_position(), 1);
        gate.release();
        assert!(matches!(
            Pin::new(&mut iter).poll_next(cx),
            Poll::Ready(Ok(None))
        ));
        assert!(matches!(
            Pin::new(&mut iter).poll_next(cx),
            Poll::Ready(Ok(None))
        ));
        assert!(matches!(
            Pin::new(&mut iter).poll_advance(cx, d(1)),
            Poll::Ready(Ok(AdvanceDoc::End))
        ));
        assert_eq!(gate.started.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn batch_seek_preserves_prefix_and_can_resume_as_scalar() {
        let blocks = [OwnedBlock(vec![d(1), d(3)]), OwnedBlock(vec![d(5), d(7)])];
        let gate = Arc::new(Gate::default());
        let mut cursor = SourceCursor::new(Delayed {
            blocks: &blocks,
            position: 0,
            gate: gate.clone(),
        });
        let mut cx = Context::from_waker(Waker::noop());
        let mut out = std::array::from_fn::<_, 6, _>(|_| Some(AdvanceDoc::Found(d(99))));
        let targets = [d(1), d(3), d(6), d(5), d(8), d(1)];
        assert!(
            Pin::new(&mut cursor)
                .poll_advance_batch(&mut cx, &targets, &mut out)
                .is_pending()
        );
        assert!(
            out.iter()
                .all(|v| matches!(v, Some(AdvanceDoc::Found(doc0)) if doc0.get() == d(99).get()))
        );
        gate.release();
        assert!(matches!(
            Pin::new(&mut cursor).poll_advance_batch(&mut cx, &targets, &mut out),
            Poll::Ready(Ok(2))
        ));
        assert!(matches!(out[0], Some(AdvanceDoc::Found(doc0)) if doc0.get() == d(1).get()));
        assert!(matches!(out[1], Some(AdvanceDoc::Found(doc0)) if doc0.get() == d(3).get()));
        assert!(
            out[2..]
                .iter()
                .all(|v| matches!(v, Some(AdvanceDoc::Found(doc0)) if doc0.get() == d(99).get()))
        );
        gate.release();
        assert!(matches!(
            Pin::new(&mut cursor).poll_advance(&mut cx, d(6)),
            Poll::Ready(Ok(AdvanceDoc::NotFound(doc0))) if doc0.get() == d(7).get()));
        assert!(matches!(
            Pin::new(&mut cursor).poll_advance_batch(&mut cx, &targets[3..], &mut out),
            Poll::Ready(Ok(1))
        ));
        assert!(matches!(out[0], Some(AdvanceDoc::NotFound(doc0)) if doc0.get() == d(7).get()));
        gate.release();
        assert!(matches!(
            Pin::new(&mut cursor).poll_advance_batch(&mut cx, &targets[4..], &mut out),
            Poll::Ready(Ok(2))
        ));
        assert!(out[..2].iter().all(|v| matches!(v, Some(AdvanceDoc::End))));
    }

    #[test]
    fn pending_seek_retains_statistics_and_does_not_consume_result() {
        let blocks = [
            OwnedBlock(vec![d(1), d(3)]),
            OwnedBlock(vec![d(5)]),
            OwnedBlock(vec![d(8), d(10)]),
        ];
        let gate = Arc::new(Gate::default());
        let mut iter = SourceCursor::new(Delayed {
            blocks: &blocks,
            position: 0,
            gate: gate.clone(),
        });
        let cx = &mut Context::from_waker(Waker::noop());

        for position in 0..3 {
            // Recreate/drop the wrapper on every poll, as cancellation might do.
            {
                let mut future = std::pin::pin!(iter.advance_details(d(9)));
                assert!(future.as_mut().poll(cx).is_pending());
            }
            assert_eq!(iter.block_position(), position);
            assert_eq!(gate.started.load(Ordering::SeqCst), position as usize + 1);
            gate.release();
        }

        let Poll::Ready(Ok(stats)) = Pin::new(&mut iter).poll_advance_details(cx, d(9)) else {
            panic!("last block is ready")
        };
        assert_eq!(stats.num_blocks_loaded, 3);
        assert_eq!(stats.last_block_result.skipped, 1);
        assert!(matches!(
            stats.last_block_result.result,
            AdvanceDoc::NotFound(doc0) if doc0.get() == d(10).get()));
        assert_eq!(
            (iter.block_position(), iter.block_document_offset()),
            (2, 1)
        );
        assert!(matches!(
            Pin::new(&mut iter).poll_advance(cx, d(10)),
            Poll::Ready(Ok(AdvanceDoc::Found(doc0))) if doc0.get() == d(10).get()));
        assert!(matches!(
            Pin::new(&mut iter).poll_next(cx),
            Poll::Ready(Ok(Some(doc0))) if doc0.get() == d(10).get()));
        assert_eq!(gate.started.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn switching_pending_operations_is_rejected_and_dropping_releases_source() {
        let blocks = [OwnedBlock(vec![d(1)])];
        let gate = Arc::new(Gate::default());
        let mut iter = SourceCursor::new(Delayed {
            blocks: &blocks,
            position: 0,
            gate: gate.clone(),
        });
        let cx = &mut Context::from_waker(Waker::noop());
        assert!(Pin::new(&mut iter).poll_advance(cx, d(1)).is_pending());
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = Pin::new(&mut iter).poll_advance(cx, d(2));
            }))
            .is_err()
        );
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = Pin::new(&mut iter).poll_next(cx);
            }))
            .is_err()
        );
        assert_eq!(gate.dropped.load(Ordering::SeqCst), 0);
        drop(iter);
        assert_eq!(gate.dropped.load(Ordering::SeqCst), 1);
    }
}
