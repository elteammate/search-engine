use engine::core::DocId;

const fn d(value: u64) -> engine::core::DocId {
    assert!(value <= u32::MAX as u64);
    engine::core::DocId::new(value as u32).unwrap()
}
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
fn mixed_batches_seeks_and_pending_match_union_reference() {
    for yielding in 0..4 {
        for mask in 0..64u64 {
            let lhs: Vec<_> = (1..700)
                .filter(|i| i % 3 != 0)
                .chain([u32::MAX as u64])
                .map(d)
                .collect();
            let rhs: Vec<_> = (1..700)
                .filter(|i| mask & (1 << (i % 6)) != 0)
                .chain([u32::MAX as u64])
                .map(d)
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
                        u32::MAX as u64
                    } else if step % 2 == 0 {
                        step * 8 + 1
                    } else {
                        1
                    };
                    let target = d(target);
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
                    let mut out = vec![Some(d(987)); if step % 3 == 1 { 300 } else { 1 }];
                    let n = drive(cursor.next_n(&mut out));
                    assert_eq!(
                        out[..n].iter().map(|v| v.unwrap()).collect::<Vec<_>>(),
                        expected[pos..pos + n]
                    );
                    assert!(n > 0 || pos == expected.len());
                    assert!(out[n..].iter().all(|v| *v == Some(d(987))));
                    pos += n;
                }
            }
        }
    }
}
struct BatchOnly {
    inner: BlockCursor<<Vec<DocId> as PostingBlockHandle>::Iterator>,
    calls: Rc<Cell<usize>>,
}
impl Cursor for BatchOnly {
    type D = DocId;
    fn poll_peek(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        panic!("scalar read in batch merge")
    }
    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        panic!("scalar read in batch merge")
    }
    fn poll_advance(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: DocId,
    ) -> Poll<io::Result<AdvanceDoc<DocId>>> {
        panic!("seek in batch merge")
    }
    fn poll_next_n(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut [Option<DocId>],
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
                (1..1025).step_by(2).map(d).collect()
            }),
            make((1..1025).map(d).collect()),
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
        assert_eq!(result, (1..1025).map(d).collect::<Vec<_>>());
        assert!(calls.get() < 16, "{} calls", calls.get());
    }
}
#[test]
fn cancelled_read_resumes_and_seeks_do_not_consume() {
    let mut c = BatchedOr::new(
        leaf(vec![d(1), d(3), d(7)], true),
        leaf(vec![d(2), d(3), d(8)], true),
    );
    let mut cx = Context::from_waker(Waker::noop());
    let mut out = [Some(d(99)); 8];
    assert!(Pin::new(&mut c).poll_next_n(&mut cx, &mut out).is_pending());
    assert_eq!(out, [Some(d(99)); 8]);
    assert_eq!(drive(c.next()), Some(d(1)));
    assert!(matches!(drive(c.advance(d(3))), AdvanceDoc::Found(doc0) if doc0.get() == d(3).get()));
    assert!(
        matches!(drive(c.advance(d(1))), AdvanceDoc::NotFound(doc0) if doc0.get() == d(3).get())
    );
    assert_eq!(drive(c.next()), Some(d(3)));
    assert_eq!(drive(c.next()), Some(d(7)));
}
struct Fail(Rc<Cell<usize>>);
impl Cursor for Fail {
    type D = DocId;
    fn poll_peek(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        self.0.set(self.0.get() + 1);
        Poll::Ready(Err(io::Error::other("broken")))
    }
    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        self.0.set(self.0.get() + 1);
        Poll::Ready(Err(io::Error::other("broken")))
    }
    fn poll_advance(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: DocId,
    ) -> Poll<io::Result<AdvanceDoc<DocId>>> {
        self.0.set(self.0.get() + 1);
        Poll::Ready(Err(io::Error::other("broken")))
    }
}
#[test]
fn failure_after_other_child_pending_is_not_lost_and_is_terminal() {
    let calls = Rc::new(Cell::new(0));
    let mut c = BatchedOr::new(leaf(vec![d(1)], true), Fail(calls.clone()));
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
        Pin::new(&mut c).poll_advance(&mut cx, d(4)),
        Poll::Ready(Err(_))
    ));
    assert_eq!(calls.get(), 1);
}

#[test]
fn exhausted_side_drains_only_the_requested_prefix() {
    // At 256 both heads advance. The short input ends, with most of the
    // other prefix still buffered. A seek must see the first unread hit.
    for reverse in [false, true] {
        let short = (1..=256).map(d).collect();
        let long = (256..=770).map(d).collect();
        let (left, right) = if reverse {
            (long, short)
        } else {
            (short, long)
        };
        let mut c = BatchedOr::new(leaf(left, false), leaf(right, false));
        let mut out = [None; 257];
        assert_eq!(drive(c.next_n(&mut out)), out.len());
        assert!(out.iter().zip(1..).all(|(&x, i)| x == Some(d(i))));
        assert_eq!(drive(c.peek()), Some(d(258)));
        assert!(matches!(drive(c.advance(d(512))), AdvanceDoc::Found(id) if id == d(512)));
        assert_eq!(drive(c.next_n(&mut out[..2])), 2);
        assert_eq!(out[..3], [Some(d(512)), Some(d(513)), Some(d(3))]);
        assert_eq!(drive(c.next_n(&mut out)), out.len());
        assert_eq!(out.last().copied(), Some(Some(d(770))));
        assert_eq!(drive(c.next()), None);
    }
}
