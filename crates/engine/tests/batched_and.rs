use engine::core::DocId;

const fn d(value: u64) -> engine::core::DocId {
    assert!(value <= u32::MAX as u64);
    engine::core::DocId::new(value as u32).unwrap()
}
use engine::index::{
    block::{AdvanceDoc, PostingBlockHandle},
    cursor::{BlockCursor, Cursor, CursorExt},
    operators::{AndStrategy, BatchedAnd},
};
use std::{
    cell::Cell,
    io,
    pin::Pin,
    rc::Rc,
    task::{Context, Poll, Waker},
};
fn drive<T>(future: impl Future<Output = io::Result<T>>) -> T {
    let mut f = std::pin::pin!(future);
    for _ in 0..10000 {
        if let Poll::Ready(r) = f.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            return r.unwrap();
        }
    }
    panic!("stuck");
}
struct Yield<C> {
    inner: C,
    pending: Option<Option<DocId>>,
    enabled: bool,
}
impl<C: Cursor<D = DocId> + Unpin> Yield<C> {
    fn gate(&mut self, cx: &Context<'_>, op: Option<DocId>) -> bool {
        if !self.enabled {
            return true;
        }
        if let Some(previous) = self.pending.take() {
            assert_eq!(previous, op);
            true
        } else {
            self.pending = Some(op);
            cx.waker().wake_by_ref();
            false
        }
    }
}
impl<C: Cursor<D = DocId> + Unpin> Cursor for Yield<C> {
    type D = DocId;
    fn poll_peek(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        let s = self.get_mut();
        if !s.gate(cx, None) {
            return Poll::Pending;
        }
        Pin::new(&mut s.inner).poll_peek(cx)
    }
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        let s = self.get_mut();
        if !s.gate(cx, None) {
            return Poll::Pending;
        }
        Pin::new(&mut s.inner).poll_next(cx)
    }
    fn poll_advance(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        target: DocId,
    ) -> Poll<io::Result<AdvanceDoc<DocId>>> {
        let s = self.get_mut();
        if !s.gate(cx, Some(target)) {
            return Poll::Pending;
        }
        Pin::new(&mut s.inner).poll_advance(cx, target)
    }
}
fn leaf(ids: Vec<DocId>, enabled: bool) -> impl Cursor<D = DocId> + Unpin {
    Yield {
        inner: BlockCursor::new(PostingBlockHandle::into_iter(ids)),
        pending: None,
        enabled,
    }
}
#[test]
fn mixed_reads_seeks_batches_and_pending_match_reference() {
    for strategy in [
        AndStrategy::LeftFirst,
        AndStrategy::RightFirst,
        AndStrategy::Leapfrog,
    ] {
        for yielding in [false, true] {
            for mask in 0..64u64 {
                let lhs = (1..64).filter(|i| i % 3 != 0).map(d).collect::<Vec<_>>();
                let rhs = (1..64)
                    .filter(|i| mask & (1 << (i % 6)) != 0)
                    .map(d)
                    .collect::<Vec<_>>();
                let expected = lhs
                    .iter()
                    .filter(|v| rhs.contains(v))
                    .copied()
                    .collect::<Vec<_>>();
                let mut c =
                    BatchedAnd::with_strategy(leaf(lhs, yielding), leaf(rhs, yielding), strategy);
                let mut pos = 0;
                for step in 0..40 {
                    if step % 3 == 0 {
                        let target = if step % 2 == 0 { step + 1 } else { 1 };
                        let target = d(target);
                        while pos < expected.len() && expected[pos] < target {
                            pos += 1;
                        }
                        let got = drive(c.advance(target));
                        match (expected.get(pos), got) {
                            (None, AdvanceDoc::End) => {}
                            (Some(&id), AdvanceDoc::Found(v)) => {
                                assert_eq!(id, target);
                                assert_eq!(v, id);
                            }
                            (Some(&id), AdvanceDoc::NotFound(v)) => {
                                assert_ne!(id, target);
                                assert_eq!(v, id);
                            }
                            _ => panic!("incorrect seek"),
                        }
                    } else {
                        let mut out =
                            vec![Some(d(u32::MAX as u64)); if step % 3 == 1 { 7 } else { 1 }];
                        let n = drive(c.next_n(&mut out));
                        assert_eq!(
                            out[..n].iter().map(|v| v.unwrap()).collect::<Vec<_>>(),
                            expected[pos..pos + n]
                        );
                        assert!(out[n..].iter().all(|v| *v == Some(d(u32::MAX as u64))));
                        assert!(n > 0 || pos == expected.len());
                        pos += n;
                    }
                }
            }
        }
    }
}
struct Counted<C> {
    inner: C,
    next: Rc<Cell<usize>>,
    advance: Rc<Cell<usize>>,
}
impl<C: Cursor<D = DocId> + Unpin> Cursor for Counted<C> {
    type D = DocId;
    fn poll_peek(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        Pin::new(&mut self.get_mut().inner).poll_peek(cx)
    }
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        Pin::new(&mut self.get_mut().inner).poll_next(cx)
    }
    fn poll_advance(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        target: DocId,
    ) -> Poll<io::Result<AdvanceDoc<DocId>>> {
        Pin::new(&mut self.get_mut().inner).poll_advance(cx, target)
    }
    fn poll_next_n(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut [Option<DocId>],
    ) -> Poll<io::Result<usize>> {
        let s = self.get_mut();
        s.next.set(s.next.get().max(out.len()));
        Pin::new(&mut s.inner).poll_next_n(cx, out)
    }
    fn poll_advance_batch(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        targets: &[DocId],
        out: &mut [Option<AdvanceDoc<DocId>>],
    ) -> Poll<io::Result<usize>> {
        let s = self.get_mut();
        s.advance.set(s.advance.get().max(targets.len()));
        Pin::new(&mut s.inner).poll_advance_batch(cx, targets, out)
    }
}
#[test]
fn chosen_driver_reads_batches_and_other_child_probes_batches() {
    for strategy in [AndStrategy::LeftFirst, AndStrategy::RightFirst] {
        let counters: Vec<_> = (0..4).map(|_| Rc::new(Cell::new(0))).collect();
        let make = |i: usize| Counted {
            inner: BlockCursor::new(PostingBlockHandle::into_iter(
                (1..101).map(d).collect::<Vec<_>>(),
            )),
            next: counters[i].clone(),
            advance: counters[i + 1].clone(),
        };
        let mut c = BatchedAnd::with_strategy(make(0), make(2), strategy);
        let mut out = [None; 32];
        assert_eq!(drive(c.next_n(&mut out)), 32);
        let (driver, probe) = if strategy == AndStrategy::LeftFirst {
            (0, 3)
        } else {
            (2, 1)
        };
        assert_eq!(counters[driver].get(), 32);
        assert_eq!(counters[probe].get(), 32);
        assert_eq!(drive(c.next()), Some(d(33)));
    }
}

#[test]
fn cancelled_batch_can_resume_with_scalar_reads_and_nonconsuming_seeks() {
    for strategy in [AndStrategy::LeftFirst, AndStrategy::RightFirst] {
        let lhs = leaf(
            (1..20).map(d).collect(),
            strategy == AndStrategy::RightFirst,
        );
        let rhs = leaf((1..20).map(d).collect(), strategy == AndStrategy::LeftFirst);
        let mut c = BatchedAnd::with_strategy(lhs, rhs, strategy);
        let mut out = [Some(d(u32::MAX as u64)); 8];
        assert!(
            Pin::new(&mut c)
                .poll_next_n(&mut Context::from_waker(Waker::noop()), &mut out)
                .is_pending()
        );
        assert_eq!(out, [Some(d(u32::MAX as u64)); 8]);
        assert_eq!(drive(c.next()), Some(d(1)));
        assert!(
            matches!(drive(c.advance(d(5))), AdvanceDoc::Found(doc0) if doc0.get() == d(5).get())
        );
        assert!(
            matches!(drive(c.advance(d(5))), AdvanceDoc::Found(doc0) if doc0.get() == d(5).get())
        );
        assert!(
            matches!(drive(c.advance(d(1))), AdvanceDoc::NotFound(doc0) if doc0.get() == d(5).get())
        );
        assert_eq!(drive(c.next()), Some(d(5)));
        assert_eq!(drive(c.next()), Some(d(6)));
        assert!(
            matches!(drive(c.advance(d(19))), AdvanceDoc::Found(doc0) if doc0.get() == d(19).get())
        );
        assert_eq!(drive(c.next()), Some(d(19)));
        assert_eq!(drive(c.next()), None);
    }
}

struct Fail(Rc<Cell<usize>>);
impl Cursor for Fail {
    type D = DocId;
    fn poll_peek(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        self.0.set(self.0.get() + 1);
        Poll::Ready(Err(io::Error::other("failed")))
    }
    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        self.0.set(self.0.get() + 1);
        Poll::Ready(Err(io::Error::other("failed")))
    }
    fn poll_advance(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: DocId,
    ) -> Poll<io::Result<AdvanceDoc<DocId>>> {
        self.0.set(self.0.get() + 1);
        Poll::Ready(Err(io::Error::other("failed")))
    }
}
#[test]
fn failures_are_terminal_for_driver_and_probe() {
    for strategy in [AndStrategy::LeftFirst, AndStrategy::RightFirst] {
        let calls = Rc::new(Cell::new(0));
        let mut c = BatchedAnd::with_strategy(
            Fail(calls.clone()),
            leaf(vec![d(1), d(2), d(3)], false),
            strategy,
        );
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(
            Pin::new(&mut c).poll_next_n(&mut cx, &mut [None; 3]),
            Poll::Ready(Err(_))
        ));
        assert_eq!(calls.get(), 1);
        assert!(matches!(
            Pin::new(&mut c).poll_advance(&mut cx, d(1)),
            Poll::Ready(Err(_))
        ));
        assert!(matches!(
            Pin::new(&mut c).poll_next(&mut cx),
            Poll::Ready(Err(_))
        ));
        assert_eq!(calls.get(), 1);
    }
}
