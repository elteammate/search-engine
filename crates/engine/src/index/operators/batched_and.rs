//! DocId intersection using a bounded candidate batch and batched probes.
use super::{And, AndStrategy};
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

/// Batched execution for DocId-only intersections. The generic `And` remains
/// available for non-copyable document steps. Leapfrog uses its scalar path.
/// Scratch buffers are allocated once and reused; inputs have independent cursors.
pub struct BatchedAnd<L: Cursor<D = DocId>, R: Cursor<D = DocId>> {
    scalar: And<L, R>,
    candidates: Vec<Option<DocId>>,
    targets: Vec<DocId>,
    probes: Vec<Option<AdvanceDoc<DocId>>>,
    matches: Vec<DocId>,
    head: usize,
    probed: usize,
    reading: bool,
    floor: DocId,
    seeking: Option<DocId>,
    ended: bool,
    failure: Option<(io::ErrorKind, String)>,
}

impl<L: Cursor<D = DocId> + Unpin, R: Cursor<D = DocId> + Unpin> BatchedAnd<L, R> {
    pub fn with_strategy(lhs: L, rhs: R, strategy: AndStrategy) -> Self {
        Self {
            scalar: And::with_strategy(lhs, rhs, strategy),
            candidates: vec![None; CAPACITY],
            targets: Vec::with_capacity(CAPACITY),
            probes: (0..CAPACITY).map(|_| None).collect(),
            matches: Vec::with_capacity(CAPACITY),
            head: 0,
            probed: 0,
            reading: false,
            floor: DocId::MIN,
            seeking: None,
            ended: false,
            failure: None,
        }
    }

    fn fill(&mut self, cx: &mut Context<'_>, demand: usize) -> Poll<io::Result<()>> {
        if let Some((kind, message)) = &self.failure {
            return Poll::Ready(Err(io::Error::new(*kind, message.clone())));
        }

        let result = self.fill_inner(cx, demand);
        if let Poll::Ready(Err(error)) = &result {
            self.failure = Some((error.kind(), error.to_string()));
        }
        result
    }

    fn fill_inner(&mut self, cx: &mut Context<'_>, demand: usize) -> Poll<io::Result<()>> {
        if self.head < self.matches.len() || self.ended {
            return Poll::Ready(Ok(()));
        }
        self.matches.clear();
        self.head = 0;

        loop {
            if self.targets.is_empty() {
                if !self.reading && (self.floor > DocId::MIN || self.seeking.is_some()) {
                    let target = *self.seeking.get_or_insert(self.floor);
                    let result =
                        match self.scalar.strategy {
                            AndStrategy::LeftFirst => Pin::new(&mut self.scalar.inputs.lhs.cursor)
                                .poll_advance(cx, target),
                            AndStrategy::RightFirst => Pin::new(&mut self.scalar.inputs.rhs.cursor)
                                .poll_advance(cx, target),
                            AndStrategy::Leapfrog => unreachable!(),
                        };
                    let positioned = std::task::ready!(result)?;
                    self.seeking = None;

                    if matches!(positioned, AdvanceDoc::End) {
                        self.ended = true;
                        return Poll::Ready(Ok(()));
                    }
                }
                self.reading = true;
                let out = &mut self.candidates[..demand.clamp(1, CAPACITY)];
                let result = match self.scalar.strategy {
                    AndStrategy::LeftFirst => {
                        Pin::new(&mut self.scalar.inputs.lhs.cursor).poll_next_n(cx, out)
                    }
                    AndStrategy::RightFirst => {
                        Pin::new(&mut self.scalar.inputs.rhs.cursor).poll_next_n(cx, out)
                    }
                    AndStrategy::Leapfrog => unreachable!(),
                };

                let n = std::task::ready!(result)?;
                self.reading = n < out.len();

                if n == 0 {
                    self.ended = true;
                    return Poll::Ready(Ok(()));
                }
                self.targets
                    .extend(self.candidates[..n].iter_mut().map(|v| v.take().unwrap()));
                self.probed = 0;
            }

            while self.probed < self.targets.len() {
                let targets = &self.targets[self.probed..];
                let out = &mut self.probes[self.probed..self.targets.len()];
                let result = match self.scalar.strategy {
                    AndStrategy::LeftFirst => Pin::new(&mut self.scalar.inputs.rhs.cursor)
                        .poll_advance_batch(cx, targets, out),
                    AndStrategy::RightFirst => Pin::new(&mut self.scalar.inputs.lhs.cursor)
                        .poll_advance_batch(cx, targets, out),
                    AndStrategy::Leapfrog => unreachable!(),
                };

                let n = std::task::ready!(result)?;
                assert!(n > 0, "nonempty advance batch must make progress");
                self.probed += n;
            }

            for (target, probe) in self.targets.drain(..).zip(self.probes.iter_mut()) {
                match probe.take().unwrap() {
                    AdvanceDoc::Found(id) => {
                        assert_eq!(id, target);
                        self.matches.push(id);
                    }
                    AdvanceDoc::End => self.ended = true,
                    AdvanceDoc::NotFound(id) => {
                        self.floor = self.floor.max(id);
                    }
                }
            }

            if !self.matches.is_empty() || self.ended {
                return Poll::Ready(Ok(()));
            }
        }
    }
}

impl<L: Cursor<D = DocId> + Unpin, R: Cursor<D = DocId> + Unpin> Cursor for BatchedAnd<L, R> {
    type D = DocId;
    fn poll_peek(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<Self::D>>> {
        let this = self.get_mut();
        if this.scalar.strategy == AndStrategy::Leapfrog {
            return Pin::new(&mut this.scalar).poll_peek(cx);
        }
        std::task::ready!(this.fill(cx, 1))?;
        Poll::Ready(Ok(this.matches.get(this.head).copied()))
    }

    fn poll_next_n(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut [Option<DocId>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.scalar.strategy == AndStrategy::Leapfrog {
            return Pin::new(&mut this.scalar).poll_next_n(cx, out);
        }

        if out.is_empty() {
            return Poll::Ready(Ok(0));
        }
        std::task::ready!(this.fill(cx, out.len()))?;
        let n = out.len().min(this.matches.len() - this.head);

        for (slot, id) in out.iter_mut().zip(&this.matches[this.head..this.head + n]) {
            *slot = Some(*id);
        }
        this.head += n;
        Poll::Ready(Ok(n))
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
        if this.scalar.strategy == AndStrategy::Leapfrog {
            return Pin::new(&mut this.scalar).poll_advance(cx, target);
        }
        this.floor = this.floor.max(target);

        // Finish any in-flight batch before positioning. Buffered IDs let a
        // seek remain non-consuming even though children have advanced ahead.
        loop {
            std::task::ready!(this.fill(cx, 1))?;
            this.head += this.matches[this.head..].partition_point(|&id| id < target);

            if let Some(&id) = this.matches.get(this.head) {
                return Poll::Ready(Ok(if id == target {
                    AdvanceDoc::Found(id)
                } else {
                    AdvanceDoc::NotFound(id)
                }));
            }

            if this.ended {
                return Poll::Ready(Ok(AdvanceDoc::End));
            }
        }
    }
}
