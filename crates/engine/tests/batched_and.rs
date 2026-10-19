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
    pending: Option<Option<u64>>,
    enabled: bool,
}
impl<C: Cursor<D = u64> + Unpin> Yield<C> {
    fn gate(&mut self, cx: &Context<'_>, op: Option<u64>) -> bool {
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
impl<C: Cursor<D = u64> + Unpin> Cursor for Yield<C> {
    type D = u64;
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<u64>>> {
        let s = self.get_mut();
        if !s.gate(cx, None) {
            return Poll::Pending;
        }
        Pin::new(&mut s.inner).poll_next(cx)
    }
    fn poll_advance(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        target: u64,
    ) -> Poll<io::Result<AdvanceDoc<u64>>> {
        let s = self.get_mut();
        if !s.gate(cx, Some(target)) {
            return Poll::Pending;
        }
        Pin::new(&mut s.inner).poll_advance(cx, target)
    }
}
fn leaf(ids: Vec<u64>, enabled: bool) -> impl Cursor<D = u64> + Unpin {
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
                let lhs = (0..64).filter(|i| i % 3 != 0).collect::<Vec<_>>();
                let rhs = (0..64)
                    .filter(|i| mask & (1 << (i % 6)) != 0)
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
                        let target = if step % 2 == 0 { step } else { 0 };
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
                        let mut out = vec![Some(u64::MAX); if step % 3 == 1 { 7 } else { 1 }];
                        let n = drive(c.next_n(&mut out));
                        assert_eq!(
                            out[..n].iter().map(|v| v.unwrap()).collect::<Vec<_>>(),
                            expected[pos..pos + n]
                        );
                        assert!(out[n..].iter().all(|v| *v == Some(u64::MAX)));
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
impl<C: Cursor<D = u64> + Unpin> Cursor for Counted<C> {
    type D = u64;
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<u64>>> {
        Pin::new(&mut self.get_mut().inner).poll_next(cx)
    }
    fn poll_advance(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        target: u64,
    ) -> Poll<io::Result<AdvanceDoc<u64>>> {
        Pin::new(&mut self.get_mut().inner).poll_advance(cx, target)
    }
    fn poll_next_n(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut [Option<u64>],
    ) -> Poll<io::Result<usize>> {
        let s = self.get_mut();
        s.next.set(s.next.get().max(out.len()));
        Pin::new(&mut s.inner).poll_next_n(cx, out)
    }
    fn poll_advance_batch(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        targets: &[u64],
        out: &mut [Option<AdvanceDoc<u64>>],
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
            inner: BlockCursor::new(PostingBlockHandle::into_iter((0..100).collect::<Vec<_>>())),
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
        assert_eq!(drive(c.next()), Some(32));
    }
}

#[test]
fn cancelled_batch_can_resume_with_scalar_reads_and_nonconsuming_seeks() {
    for strategy in [AndStrategy::LeftFirst, AndStrategy::RightFirst] {
        let lhs = leaf((0..20).collect(), strategy == AndStrategy::RightFirst);
        let rhs = leaf((0..20).collect(), strategy == AndStrategy::LeftFirst);
        let mut c = BatchedAnd::with_strategy(lhs, rhs, strategy);
        let mut out = [Some(u64::MAX); 8];
        assert!(
            Pin::new(&mut c)
                .poll_next_n(&mut Context::from_waker(Waker::noop()), &mut out)
                .is_pending()
        );
        assert_eq!(out, [Some(u64::MAX); 8]);
        assert_eq!(drive(c.next()), Some(0));
        assert!(matches!(drive(c.advance(5)), AdvanceDoc::Found(5)));
        assert!(matches!(drive(c.advance(5)), AdvanceDoc::Found(5)));
        assert!(matches!(drive(c.advance(0)), AdvanceDoc::NotFound(5)));
        assert_eq!(drive(c.next()), Some(5));
        assert_eq!(drive(c.next()), Some(6));
        assert!(matches!(drive(c.advance(19)), AdvanceDoc::Found(19)));
        assert_eq!(drive(c.next()), Some(19));
        assert_eq!(drive(c.next()), None);
    }
}

struct Fail(Rc<Cell<usize>>);
impl Cursor for Fail {
    type D = u64;
    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<Option<u64>>> {
        self.0.set(self.0.get() + 1);
        Poll::Ready(Err(io::Error::other("failed")))
    }
    fn poll_advance(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: u64,
    ) -> Poll<io::Result<AdvanceDoc<u64>>> {
        self.0.set(self.0.get() + 1);
        Poll::Ready(Err(io::Error::other("failed")))
    }
}
#[test]
fn failures_are_terminal_for_driver_and_probe() {
    for strategy in [AndStrategy::LeftFirst, AndStrategy::RightFirst] {
        let calls = Rc::new(Cell::new(0));
        let mut c =
            BatchedAnd::with_strategy(Fail(calls.clone()), leaf(vec![1, 2, 3], false), strategy);
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(
            Pin::new(&mut c).poll_next_n(&mut cx, &mut [None; 3]),
            Poll::Ready(Err(_))
        ));
        assert_eq!(calls.get(), 1);
        assert!(matches!(
            Pin::new(&mut c).poll_advance(&mut cx, 0),
            Poll::Ready(Err(_))
        ));
        assert!(matches!(
            Pin::new(&mut c).poll_next(&mut cx),
            Poll::Ready(Err(_))
        ));
        assert_eq!(calls.get(), 1);
    }
}
