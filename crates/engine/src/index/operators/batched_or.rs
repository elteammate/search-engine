//! Buffered DocId union. Generic metadata-bearing `Or` keeps its scalar semantics.
use crate::{
    core::DocId,
    index::{block::AdvanceDoc, cursor::Cursor},
};
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};
const CAPACITY: usize = 256;
struct Input<C> {
    cursor: C,
    buffer: Vec<Option<DocId>>,
    head: usize,
    len: usize,
    ended: bool,
    reading: bool,
    seeking: Option<DocId>,
}
impl<C: Cursor<D = DocId> + Unpin> Input<C> {
    fn new(cursor: C) -> Self {
        Self {
            cursor,
            buffer: vec![None; CAPACITY],
            head: 0,
            len: 0,
            ended: false,
            reading: false,
            seeking: None,
        }
    }
    fn peek(&self) -> Option<DocId> {
        if self.head < self.len {
            self.buffer[self.head]
        } else {
            None
        }
    }
    fn copy_to(&mut self, out: &mut [Option<DocId>]) -> usize {
        let n = out.len().min(self.len - self.head);
        out[..n].copy_from_slice(&self.buffer[self.head..self.head + n]);
        self.head += n;
        n
    }
    fn fill(&mut self, cx: &mut Context<'_>, demand: usize) -> Poll<io::Result<()>> {
        if self.head < self.len || self.ended {
            return Poll::Ready(Ok(()));
        }
        let size = demand.clamp(1, CAPACITY);
        self.reading = true;
        let n = std::task::ready!(
            Pin::new(&mut self.cursor).poll_next_n(cx, &mut self.buffer[..size])
        )?;
        self.head = 0;
        self.len = n;
        self.ended = n == 0;
        self.reading = n > 0 && n < size;
        Poll::Ready(Ok(()))
    }
    fn seek(&mut self, cx: &mut Context<'_>, target: DocId) -> Poll<io::Result<()>> {
        loop {
            self.head += self.buffer[self.head..self.len].partition_point(|v| v.unwrap() < target);
            if self.head < self.len || self.ended {
                return Poll::Ready(Ok(()));
            }
            // A short child read may have left I/O pending: finish that read
            // before changing its operation, even when our caller now seeks.
            if !self.reading {
                let target = *self.seeking.get_or_insert(target);
                let result =
                    std::task::ready!(Pin::new(&mut self.cursor).poll_advance(cx, target))?;
                self.seeking = None;
                if matches!(result, AdvanceDoc::End) {
                    self.ended = true;
                    return Poll::Ready(Ok(()));
                }
            }
            std::task::ready!(self.fill(cx, 1))?;
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Next,
    Peek,
    Advance(DocId),
}
/// Bounded, reusable input buffers; seeking leaves the selected DocId unread.
/// Children may be dynamic or suspend midway through a batch.
pub struct BatchedOr<L, R> {
    lhs: Input<L>,
    rhs: Input<R>,
    operation: Option<Operation>,
    failure: Option<(io::ErrorKind, String)>,
}
impl<L: Cursor<D = DocId> + Unpin, R: Cursor<D = DocId> + Unpin> BatchedOr<L, R> {
    pub fn new(lhs: L, rhs: R) -> Self {
        Self {
            lhs: Input::new(lhs),
            rhs: Input::new(rhs),
            operation: None,
            failure: None,
        }
    }
    fn begin(&mut self, op: Operation) -> io::Result<()> {
        if let Some((kind, message)) = &self.failure {
            return Err(io::Error::new(*kind, message.clone()));
        }
        if let Some(pending) = self.operation {
            assert_eq!(pending, op, "resume the pending union operation");
        }
        self.operation = Some(op);
        Ok(())
    }
    fn finish<T>(&mut self, result: &Poll<io::Result<T>>) {
        if let Poll::Ready(value) = result {
            self.operation = None;
            if let Err(e) = value {
                self.failure = Some((e.kind(), e.to_string()));
            }
        }
    }
    fn fill(&mut self, cx: &mut Context<'_>, demand: usize) -> Poll<io::Result<()>> {
        std::task::ready!(self.lhs.fill(cx, demand))?;
        self.rhs.fill(cx, demand)
    }
    fn first(&self) -> Option<DocId> {
        match (self.lhs.peek(), self.rhs.peek()) {
            (Some(l), Some(r)) => Some(l.min(r)),
            (l, r) => l.or(r),
        }
    }
    fn read(&mut self, cx: &mut Context<'_>, out: &mut [Option<DocId>]) -> Poll<io::Result<usize>> {
        let mut written = 0;
        while written < out.len() {
            let tail = &mut out[written..];
            if self.fill(cx, tail.len())?.is_pending() {
                if written == 0 {
                    return Poll::Pending;
                }
                break;
            }
            // Merge until one buffer needs refilling. Once either input ends,
            // copy whole prefixes from the other without comparing every ID.
            match (self.lhs.ended, self.rhs.ended) {
                (true, true) => break,
                (true, false) => written += self.rhs.copy_to(tail),
                (false, true) => written += self.lhs.copy_to(tail),
                (false, false) => {
                    for slot in tail {
                        let (Some(l), Some(r)) = (self.lhs.peek(), self.rhs.peek()) else {
                            break;
                        };
                        *slot = Some(l.min(r));
                        if l <= r {
                            self.lhs.head += 1;
                        }
                        if r <= l {
                            self.rhs.head += 1;
                        }
                        written += 1;
                    }
                }
            }
        }
        Poll::Ready(Ok(written))
    }
}
impl<L: Cursor<D = DocId> + Unpin, R: Cursor<D = DocId> + Unpin> Cursor for BatchedOr<L, R> {
    type D = DocId;
    fn poll_peek(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<Self::D>>> {
        let this = self.get_mut();
        this.begin(Operation::Peek)?;
        let result = this.fill(cx, 1).map_ok(|()| this.first());
        this.finish(&result);
        result
    }
    fn poll_next_n(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut [Option<DocId>],
    ) -> Poll<io::Result<usize>> {
        if out.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let this = self.get_mut();
        this.begin(Operation::Next)?;
        let result = this.read(cx, out);
        this.finish(&result);
        result
    }
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        let mut out = [None];
        std::task::ready!(self.poll_next_n(cx, &mut out))?;
        Poll::Ready(Ok(out[0]))
    }
    fn poll_advance(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        target: DocId,
    ) -> Poll<io::Result<AdvanceDoc<DocId>>> {
        let this = self.get_mut();
        this.begin(Operation::Advance(target))?;
        let result = (|| {
            std::task::ready!(this.lhs.seek(cx, target))?;
            std::task::ready!(this.rhs.seek(cx, target))?;
            Poll::Ready(Ok(match this.first() {
                Some(id) if id == target => AdvanceDoc::Found(id),
                Some(id) => AdvanceDoc::NotFound(id),
                None => AdvanceDoc::End,
            }))
        })();
        this.finish(&result);
        result
    }
}
