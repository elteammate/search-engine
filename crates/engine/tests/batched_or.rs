use engine::index::{
    block::{AdvanceDoc, PostingBlockHandle},
    cursor::{BlockCursor, Cursor, CursorExt},
    operators::BatchedOr,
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
fn mixed_batches_seeks_and_pending_match_union_reference() {
    for yielding in 0..4 {
        for mask in 0..64u64 {
            let lhs: Vec<_> = (0..700).filter(|i| i % 3 != 0).chain([u64::MAX]).collect();
            let rhs: Vec<_> = (0..700)
                .filter(|i| mask & (1 << (i % 6)) != 0)
                .chain([u64::MAX])
                .collect();
            let expected: Vec<_> = lhs
                .iter()
                .chain(&rhs)
                .copied()
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            let mut cursor =
                BatchedOr::new(leaf(lhs, yielding & 1 != 0), leaf(rhs, yielding & 2 != 0));
            let mut pos = 0;
            for step in 0..80 {
                if step % 3 == 0 {
                    let target = if step == 78 {
                        u64::MAX
                    } else if step % 2 == 0 {
                        step * 8
                    } else {
                        0
                    };
                    while pos < expected.len() && expected[pos] < target {
                        pos += 1;
                    }
                    match (expected.get(pos), drive(cursor.advance(target))) {
                        (None, AdvanceDoc::End) => {}
                        (Some(&id), AdvanceDoc::Found(got)) => {
                            assert_eq!(id, target);
                            assert_eq!(got, id);
                        }
                        (Some(&id), AdvanceDoc::NotFound(got)) => {
                            assert_ne!(id, target);
                            assert_eq!(got, id);
                        }
                        _ => panic!("seek mismatch"),
                    }
                } else {
                    let mut out = vec![Some(987); if step % 3 == 1 { 300 } else { 1 }];
                    let n = drive(cursor.next_n(&mut out));
                    assert_eq!(
                        out[..n].iter().map(|v| v.unwrap()).collect::<Vec<_>>(),
                        expected[pos..pos + n]
                    );
                    assert!(n > 0 || pos == expected.len());
                    assert!(out[n..].iter().all(|v| *v == Some(987)));
                    pos += n;
                }
            }
        }
    }
}
struct BatchOnly {
    inner: BlockCursor<<Vec<u64> as PostingBlockHandle>::Iterator>,
    calls: Rc<Cell<usize>>,
}
impl Cursor for BatchOnly {
    type D = u64;
    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<Option<u64>>> {
        panic!("scalar read in batch merge")
    }
    fn poll_advance(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: u64,
    ) -> Poll<io::Result<AdvanceDoc<u64>>> {
        panic!("seek in batch merge")
    }
    fn poll_next_n(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut [Option<u64>],
    ) -> Poll<io::Result<usize>> {
        let s = self.get_mut();
        s.calls.set(s.calls.get() + 1);
        Pin::new(&mut s.inner).poll_next_n(cx, out)
    }
}
#[test]
fn merge_calls_children_per_batch_and_handles_empty_sides() {
    for empty in [false, true] {
        let calls = Rc::new(Cell::new(0));
        let make = |v| BatchOnly {
            inner: BlockCursor::new(PostingBlockHandle::into_iter(v)),
            calls: calls.clone(),
        };
        let mut c = BatchedOr::new(
            make(if empty {
                vec![]
            } else {
                (0..1024).step_by(2).collect()
            }),
            make((0..1024).collect()),
        );
        let mut result = vec![];
        loop {
            let mut out = [None; 256];
            let n = drive(c.next_n(&mut out));
            if n == 0 {
                break;
            }
            result.extend(out[..n].iter().map(|d| d.unwrap()));
        }
        assert_eq!(result, (0..1024).collect::<Vec<_>>());
        assert!(calls.get() < 16, "{} calls", calls.get());
    }
}
#[test]
fn cancelled_read_resumes_and_seeks_do_not_consume() {
    let mut c = BatchedOr::new(leaf(vec![1, 3, 7], true), leaf(vec![2, 3, 8], true));
    let mut cx = Context::from_waker(Waker::noop());
    let mut out = [Some(99); 8];
    assert!(Pin::new(&mut c).poll_next_n(&mut cx, &mut out).is_pending());
    assert_eq!(out, [Some(99); 8]);
    assert_eq!(drive(c.next()), Some(1));
    assert!(matches!(drive(c.advance(3)), AdvanceDoc::Found(3)));
    assert!(matches!(drive(c.advance(0)), AdvanceDoc::NotFound(3)));
    assert_eq!(drive(c.next()), Some(3));
    assert_eq!(drive(c.next()), Some(7));
}
struct Fail(Rc<Cell<usize>>);
impl Cursor for Fail {
    type D = u64;
    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<Option<u64>>> {
        self.0.set(self.0.get() + 1);
        Poll::Ready(Err(io::Error::other("broken")))
    }
    fn poll_advance(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: u64,
    ) -> Poll<io::Result<AdvanceDoc<u64>>> {
        self.0.set(self.0.get() + 1);
        Poll::Ready(Err(io::Error::other("broken")))
    }
}
#[test]
fn failure_after_other_child_pending_is_not_lost_and_is_terminal() {
    let calls = Rc::new(Cell::new(0));
    let mut c = BatchedOr::new(leaf(vec![1], true), Fail(calls.clone()));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(
        Pin::new(&mut c)
            .poll_next_n(&mut cx, &mut [None; 2])
            .is_pending()
    );
    assert_eq!(calls.get(), 0);
    assert!(matches!(
        Pin::new(&mut c).poll_next_n(&mut cx, &mut [None; 2]),
        Poll::Ready(Err(_))
    ));
    assert_eq!(calls.get(), 1);
    assert!(matches!(
        Pin::new(&mut c).poll_advance(&mut cx, 4),
        Poll::Ready(Err(_))
    ));
    assert_eq!(calls.get(), 1);
}
