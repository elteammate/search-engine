//! Document cursor operators: intersection, union, and limiting results.
//!
//! Children remain positioned during `advance`; `next` consumes their steps.
//! Neither input nor output steps need `Clone`. Generic operators use the Cursor
//! batch defaults; the DocId executor uses `BatchedAnd` and `BatchedOr` with
//! reusable buffers. Pinned and dynamic children work through `Pin<Box<_>>` handles.
//!
//! ```
//! use engine::core::DocId;
//! use engine::index::{
//!     block::PostingBlockHandle,
//!     cursor::{BlockCursor, CursorExt},
//!     operators::{And, Or},
//! };
//! # async fn example() -> std::io::Result<()> {
//! let block = |docs: Vec<u32>| {
//!     let docs: Vec<_> = docs.into_iter().map(|id| DocId::new(id).unwrap()).collect();
//!     BlockCursor::new(PostingBlockHandle::into_iter(docs))
//! };
//! let mut cursor = And::new(
//!     Or::new(block(vec![1, 3]), block(vec![2, 3])),
//!     block(vec![3, 4]),
//! );
//! assert_eq!(cursor.next().await?, DocId::new(3));
//! assert_eq!(cursor.next().await?, None);
//! # Ok(())
//! # }
//! ```

mod batched_or;
pub use batched_or::BatchedOr;

mod batched_and;
pub use batched_and::BatchedAnd;

mod and_not;
pub use and_not::AndNot;

mod limit;
pub use limit::Limit;

use crate::{
    core::DocId,
    index::{
        block::{AdvanceDoc, DocStep},
        cursor::Cursor,
    },
};
use std::{
    io,
    pin::Pin,
    task::{Context, Poll, ready},
};

/// Combine equal-ID steps for a document union. Preserve the document ID.
pub trait Union<D: DocStep>: DocStep {
    type Output: DocStep;
    fn union(self, other: D) -> Self::Output;
}

/// Combine equal-ID steps for a document intersection. Preserve the document ID.
pub trait Intersect<D: DocStep>: DocStep {
    type Output: DocStep;
    fn intersect(self, other: D) -> Self::Output;
}

impl Union<DocId> for DocId {
    type Output = DocId;
    fn union(self, _other: DocId) -> DocId {
        self
    }
}

impl Intersect<DocId> for DocId {
    type Output = DocId;
    fn intersect(self, _other: DocId) -> DocId {
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Next,
    Peek,
    Advance(DocId),
}

impl Operation {
    fn target(self) -> DocId {
        match self {
            Self::Next | Self::Peek => DocId::MIN,
            Self::Advance(id) => id,
        }
    }
}

struct Child<C: Cursor> {
    cursor: C,
    position: Option<DocId>,
    ended: bool,
    seeking: Option<DocId>,
    value: Option<C::D>,
    read: bool,
}

impl<C: Cursor + Unpin> Child<C> {
    fn new(cursor: C) -> Self {
        Self {
            cursor,
            position: None,
            ended: false,
            seeking: None,
            value: None,
            read: false,
        }
    }

    // Cache only the position and any owned value supplied by advance. A
    // suspended seek keeps its original target even if alignment restarts.
    fn seek(&mut self, cx: &mut Context<'_>, target: DocId) -> Poll<io::Result<()>> {
        if self.ended || (self.seeking.is_none() && self.position.is_some_and(|id| id >= target)) {
            return Poll::Ready(Ok(()));
        }

        let target = *self.seeking.get_or_insert(target);
        let result = ready!(Pin::new(&mut self.cursor).poll_advance(cx, target))?;
        self.seeking = None;
        self.value = None;
        self.position = match result {
            AdvanceDoc::Found(value) => {
                let id = value.doc();
                self.value = Some(value);
                Some(id)
            }
            AdvanceDoc::NotFound(id) => Some(id),
            AdvanceDoc::End => {
                self.ended = true;
                None
            }
        };
        Poll::Ready(Ok(()))
    }

    // Keep the first child's completed value while the second is Pending.
    fn materialize(&mut self, cx: &mut Context<'_>, consume: bool) -> Poll<io::Result<()>> {
        if consume {
            if !self.read {
                self.value = ready!(Pin::new(&mut self.cursor).poll_next(cx))?;
                assert!(
                    self.value.is_some(),
                    "positioned child unexpectedly exhausted"
                );
                self.read = true;
            }
        } else if self.value.is_none() {
            self.value = ready!(Pin::new(&mut self.cursor).poll_peek(cx))?;
            assert!(
                self.value.is_some(),
                "positioned child unexpectedly exhausted"
            );
        }
        Poll::Ready(Ok(()))
    }

    fn take(&mut self, consume: bool) -> C::D {
        let value = self.value.take().unwrap();
        if consume {
            self.position = None;
            self.read = false;
        }
        value
    }
}

struct Inputs<L: Cursor, R: Cursor> {
    lhs: Child<L>,
    rhs: Child<R>,
    operation: Option<Operation>,
    selected: Option<DocId>,
    ended: bool,
    failure: Option<(io::ErrorKind, String)>,
}

impl<L: Cursor + Unpin, R: Cursor + Unpin> Inputs<L, R> {
    fn new(lhs: L, rhs: R) -> Self {
        Self {
            lhs: Child::new(lhs),
            rhs: Child::new(rhs),
            operation: None,
            selected: None,
            ended: false,
            failure: None,
        }
    }

    fn begin(&mut self, operation: Operation) -> io::Result<()> {
        if let Some((kind, message)) = &self.failure {
            return Err(io::Error::new(*kind, message.clone()));
        }

        if let Some(pending) = self.operation {
            assert_eq!(
                pending, operation,
                "resume the pending operator operation and target"
            );
        }
        self.operation = Some(operation);
        Ok(())
    }

    fn finish<D>(&mut self, result: &Poll<io::Result<AdvanceDoc<D>>>) {
        if let Poll::Ready(result) = result {
            self.operation = None;
            self.selected = None;

            match result {
                Ok(AdvanceDoc::End) => self.ended = true,
                Err(error) => self.failure = Some((error.kind(), error.to_string())),
                _ => {}
            }
        }
    }
}

/// How `And` positions its children before comparing their document IDs.
/// Every strategy advances the smaller ID to the larger one when they differ.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AndStrategy {
    /// Seek both children to the requested target, then align their IDs.
    #[default]
    Leapfrog,
    /// Position the left child first, then seek the right to its candidate.
    LeftFirst,
    /// Position the right child first, then seek the left to its candidate.
    RightFirst,
}

/// Document intersection.
pub struct And<L: Cursor, R: Cursor> {
    inputs: Inputs<L, R>,
    strategy: AndStrategy,
}

// Buffered steps are not structurally pinned; only the child handles matter.
impl<L: Cursor + Unpin, R: Cursor + Unpin> Unpin for And<L, R> {}
impl<L: Cursor + Unpin, R: Cursor + Unpin> And<L, R> {
    pub fn new(lhs: L, rhs: R) -> Self {
        Self::with_strategy(lhs, rhs, AndStrategy::default())
    }

    /// Choose a strategy at construction. Prefer the known shorter or cheaper
    /// child as the first candidate source; no cost estimates are inferred.
    pub fn with_strategy(lhs: L, rhs: R, strategy: AndStrategy) -> Self {
        Self {
            inputs: Inputs::new(lhs, rhs),
            strategy,
        }
    }

    pub fn strategy(&self) -> AndStrategy {
        self.strategy
    }
}

impl<L: Cursor + Unpin, R: Cursor + Unpin> And<L, R>
where
    L::D: Intersect<R::D>,
{
    fn poll_step(
        &mut self,
        cx: &mut Context<'_>,
        operation: Operation,
    ) -> Poll<io::Result<AdvanceDoc<<L::D as Intersect<R::D>>::Output>>> {
        let inputs = &mut self.inputs;
        if inputs.ended {
            return Poll::Ready(Ok(AdvanceDoc::End));
        }

        if inputs.selected.is_none() {
            loop {
                match self.strategy {
                    AndStrategy::Leapfrog | AndStrategy::LeftFirst => {
                        ready!(inputs.lhs.seek(cx, operation.target()))?;
                        let Some(left) = inputs.lhs.position else {
                            return Poll::Ready(Ok(AdvanceDoc::End));
                        };

                        let target = if self.strategy == AndStrategy::LeftFirst {
                            left
                        } else {
                            operation.target()
                        };
                        ready!(inputs.rhs.seek(cx, target))?;
                    }
                    AndStrategy::RightFirst => {
                        ready!(inputs.rhs.seek(cx, operation.target()))?;
                        let Some(right) = inputs.rhs.position else {
                            return Poll::Ready(Ok(AdvanceDoc::End));
                        };
                        ready!(inputs.lhs.seek(cx, right))?;
                    }
                }

                let (Some(l), Some(r)) = (inputs.lhs.position, inputs.rhs.position) else {
                    return Poll::Ready(Ok(AdvanceDoc::End));
                };

                if l < r {
                    ready!(inputs.lhs.seek(cx, r))?;
                } else if r < l {
                    ready!(inputs.rhs.seek(cx, l))?;
                } else {
                    inputs.selected = Some(l);
                    break;
                }
            }
        }

        let id = inputs.selected.unwrap();
        if let Operation::Advance(target) = operation {
            if id != target {
                return Poll::Ready(Ok(AdvanceDoc::NotFound(id)));
            }
        }

        let consume = operation == Operation::Next;
        ready!(inputs.lhs.materialize(cx, consume))?;
        ready!(inputs.rhs.materialize(cx, consume))?;
        let step = inputs.lhs.take(consume).intersect(inputs.rhs.take(consume));
        assert_eq!(
            step.doc(),
            id,
            "step combination must preserve the document ID"
        );
        Poll::Ready(Ok(AdvanceDoc::Found(step)))
    }
}

impl<L: Cursor + Unpin, R: Cursor + Unpin> Cursor for And<L, R>
where
    L::D: Intersect<R::D>,
{
    type D = <L::D as Intersect<R::D>>::Output;
    fn poll_peek(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<Self::D>>> {
        let this = self.get_mut();
        this.inputs.begin(Operation::Peek)?;
        let result = this.poll_step(cx, Operation::Peek);
        this.inputs.finish(&result);
        result.map(|r| {
            r.map(|step| match step {
                AdvanceDoc::Found(step) => Some(step),
                AdvanceDoc::End => None,
                AdvanceDoc::NotFound(_) => unreachable!(),
            })
        })
    }

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<Self::D>>> {
        let this = self.get_mut();
        this.inputs.begin(Operation::Next)?;
        let result = this.poll_step(cx, Operation::Next);
        this.inputs.finish(&result);
        result.map(|r| {
            r.map(|step| match step {
                AdvanceDoc::Found(step) => Some(step),
                AdvanceDoc::End => None,
                AdvanceDoc::NotFound(_) => unreachable!(),
            })
        })
    }

    fn poll_advance(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        target: DocId,
    ) -> Poll<io::Result<AdvanceDoc<Self::D>>> {
        let this = self.get_mut();
        this.inputs.begin(Operation::Advance(target))?;
        let result = this.poll_step(cx, Operation::Advance(target));
        this.inputs.finish(&result);
        result
    }
}

/// Deduplicated document union. One-sided steps convert through `From`.
pub struct Or<L: Cursor, R: Cursor> {
    inputs: Inputs<L, R>,
}

// Buffered steps are not structurally pinned; only the child handles matter.
impl<L: Cursor + Unpin, R: Cursor + Unpin> Unpin for Or<L, R> {}
impl<L: Cursor + Unpin, R: Cursor + Unpin> Or<L, R> {
    pub fn new(lhs: L, rhs: R) -> Self {
        Self {
            inputs: Inputs::new(lhs, rhs),
        }
    }
}

impl<L: Cursor + Unpin, R: Cursor + Unpin> Or<L, R>
where
    L::D: Union<R::D>,
    <L::D as Union<R::D>>::Output: From<L::D> + From<R::D>,
{
    fn poll_step(
        &mut self,
        cx: &mut Context<'_>,
        operation: Operation,
    ) -> Poll<io::Result<AdvanceDoc<<L::D as Union<R::D>>::Output>>> {
        let inputs = &mut self.inputs;
        if inputs.ended {
            return Poll::Ready(Ok(AdvanceDoc::End));
        }

        if inputs.selected.is_none() {
            ready!(inputs.lhs.seek(cx, operation.target()))?;
            ready!(inputs.rhs.seek(cx, operation.target()))?;
            inputs.selected = match (inputs.lhs.position, inputs.rhs.position) {
                (Some(l), Some(r)) => Some(l.min(r)),
                (Some(id), None) | (None, Some(id)) => Some(id),
                (None, None) => return Poll::Ready(Ok(AdvanceDoc::End)),
            };
        }

        let id = inputs.selected.unwrap();
        if let Operation::Advance(target) = operation {
            if id != target {
                return Poll::Ready(Ok(AdvanceDoc::NotFound(id)));
            }
        }

        let consume = operation == Operation::Next;
        let left = inputs.lhs.position == Some(id);
        let right = inputs.rhs.position == Some(id);

        if left {
            ready!(inputs.lhs.materialize(cx, consume))?;
        }

        if right {
            ready!(inputs.rhs.materialize(cx, consume))?;
        }

        let step = match (left, right) {
            (true, true) => inputs.lhs.take(consume).union(inputs.rhs.take(consume)),
            (true, false) => inputs.lhs.take(consume).into(),
            (false, true) => inputs.rhs.take(consume).into(),
            _ => unreachable!(),
        };
        assert_eq!(
            step.doc(),
            id,
            "step combination must preserve the document ID"
        );
        Poll::Ready(Ok(AdvanceDoc::Found(step)))
    }
}

impl<L: Cursor + Unpin, R: Cursor + Unpin> Cursor for Or<L, R>
where
    L::D: Union<R::D>,
    <L::D as Union<R::D>>::Output: From<L::D> + From<R::D>,
{
    type D = <L::D as Union<R::D>>::Output;
    fn poll_peek(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<Self::D>>> {
        let this = self.get_mut();
        this.inputs.begin(Operation::Peek)?;
        let result = this.poll_step(cx, Operation::Peek);
        this.inputs.finish(&result);
        result.map(|r| {
            r.map(|step| match step {
                AdvanceDoc::Found(step) => Some(step),
                AdvanceDoc::End => None,
                AdvanceDoc::NotFound(_) => unreachable!(),
            })
        })
    }

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<Self::D>>> {
        let this = self.get_mut();
        this.inputs.begin(Operation::Next)?;
        let result = this.poll_step(cx, Operation::Next);
        this.inputs.finish(&result);
        result.map(|r| {
            r.map(|step| match step {
                AdvanceDoc::Found(step) => Some(step),
                AdvanceDoc::End => None,
                AdvanceDoc::NotFound(_) => unreachable!(),
            })
        })
    }

    fn poll_advance(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        target: DocId,
    ) -> Poll<io::Result<AdvanceDoc<Self::D>>> {
        let this = self.get_mut();
        this.inputs.begin(Operation::Advance(target))?;
        let result = this.poll_step(cx, Operation::Advance(target));
        this.inputs.finish(&result);
        result
    }
}
