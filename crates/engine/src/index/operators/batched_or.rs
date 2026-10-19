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
    fn read(&mut self, cx: &mut Context<'_>, out: &mut [Option<DocId>]) -> Poll<io::Result<usize>> {
        let mut written = 0;
        while written < out.len() {
            let filled = (|| {
                std::task::ready!(self.lhs.fill(cx, out.len() - written))?;
                std::task::ready!(self.rhs.fill(cx, out.len() - written))?;
                Poll::Ready(Ok(()))
            })();
            match filled {
                Poll::Pending => {
                    return if written == 0 {
                        Poll::Pending
                    } else {
                        Poll::Ready(Ok(written))
                    };
                }
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Ready(Ok(())) => {}
            }
            // Merge resident prefixes without calling either child per document.
            while written < out.len() {
                let (l, r) = (self.lhs.peek(), self.rhs.peek());
                let id = match (l, r) {
                    (Some(l), Some(r)) => l.min(r),
                    (Some(l), None) if self.rhs.ended => l,
                    (None, Some(r)) if self.lhs.ended => r,
                    (None, None) if self.lhs.ended && self.rhs.ended => {
                        return Poll::Ready(Ok(written));
                    }
                    _ => break,
                };
                if l == Some(id) {
                    self.lhs.head += 1;
                }
                if r == Some(id) {
                    self.rhs.head += 1;
                }
                out[written] = Some(id);
                written += 1;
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
        let result = (|| {
            std::task::ready!(this.lhs.fill(cx, 1))?;
            std::task::ready!(this.rhs.fill(cx, 1))?;
            Poll::Ready(Ok(match (this.lhs.peek(), this.rhs.peek()) {
                (Some(l), Some(r)) => Some(l.min(r)),
                (l, r) => l.or(r),
            }))
        })();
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
            let id = match (this.lhs.peek(), this.rhs.peek()) {
                (Some(l), Some(r)) => Some(l.min(r)),
                (l, r) => l.or(r),
            };
            Poll::Ready(Ok(match id {
                Some(id) if id == target => AdvanceDoc::Found(id),
                Some(id) => AdvanceDoc::NotFound(id),
                None => AdvanceDoc::End,
            }))
        })();
        this.finish(&result);
        result
    }
}
