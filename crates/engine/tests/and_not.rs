use engine::core::DocId;

const fn d(value: u64) -> engine::core::DocId {
    assert!(value <= u32::MAX as u64);
    engine::core::DocId::new(value as u32).unwrap()
}
use engine::index::{
    block::{AdvanceDoc, PostingBlockHandle},
    cursor::{BlockCursor, Cursor, CursorExt},
    operators::AndNot,
};
use std::{
    io,
    pin::Pin,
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
fn difference_matches_reference_across_reads_seeks_peeks_and_pending() {
    for yielding in [false, true] {
        for mask in 0..64u64 {
            let lhs = (1..64).filter(|i| i % 3 != 0).map(d).collect::<Vec<_>>();
            let rhs = (1..64)
                .filter(|i| mask & (1 << (i % 6)) != 0)
                .map(d)
                .collect::<Vec<_>>();
            let expected = lhs
                .iter()
                .filter(|v| !rhs.contains(v))
                .copied()
                .collect::<Vec<_>>();
            let mut c = AndNot::new(leaf(lhs, yielding), leaf(rhs, yielding));
            let mut pos = 0;
            for step in 0..50 {
                assert_eq!(drive(c.peek()), expected.get(pos).copied());
                assert_eq!(drive(c.peek()), expected.get(pos).copied());
                if step % 3 == 0 {
                    let target = d(if step % 2 == 0 { step + 1 } else { 1 });
                    while pos < expected.len() && expected[pos] < target {
                        pos += 1;
                    }
                    match (expected.get(pos), drive(c.advance(target))) {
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
                    let mut out = [Some(d(u32::MAX as u64)); 7];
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
#[test]
fn empty_negative_gaps_and_negative_eof_preserve_positives() {
    for negatives in [vec![], vec![d(4)], vec![d(1), d(9)]] {
        let positives = vec![d(1), d(2), d(3), d(4), d(5), d(10), d(u32::MAX as u64)];
        let expected: Vec<_> = positives
            .iter()
            .filter(|x| !negatives.contains(x))
            .copied()
            .collect();
        let mut c = AndNot::new(leaf(positives, false), leaf(negatives, false));
        let mut actual = Vec::new();
        while let Some(id) = drive(c.next()) {
            actual.push(id);
        }
        assert_eq!(actual, expected);
        assert_eq!(drive(c.next()), None);
        assert!(matches!(drive(c.advance(d(1))), AdvanceDoc::End));
    }
}
#[test]
fn cancelled_batch_retains_candidate_and_original_pending_target() {
    for pending_left in [false, true] {
        let mut c = AndNot::new(
            leaf((1..20).map(d).collect(), pending_left),
            leaf(vec![d(1), d(3), d(5)], !pending_left),
        );
        let mut out = [Some(d(u32::MAX as u64)); 8];
        assert!(
            Pin::new(&mut c)
                .poll_next_n(&mut Context::from_waker(Waker::noop()), &mut out)
                .is_pending()
        );
        assert_eq!(out, [Some(d(u32::MAX as u64)); 8]);
        assert_eq!(drive(c.next()), Some(d(2)));
        assert!(matches!(drive(c.advance(d(5))),AdvanceDoc::NotFound(id) if id==d(6)));
        assert_eq!(drive(c.peek()), Some(d(6)));
        assert_eq!(drive(c.next()), Some(d(6)));
    }
}
#[test]
fn identical_lists_yield_cooperatively_and_then_exhaust() {
    let docs = (1..10_000).map(d).collect::<Vec<_>>();
    let mut c = AndNot::new(leaf(docs.clone(), false), leaf(docs, false));
    let mut out = [Some(d(u32::MAX as u64)); 32];
    assert!(
        Pin::new(&mut c)
            .poll_next_n(&mut Context::from_waker(Waker::noop()), &mut out)
            .is_pending()
    );
    assert_eq!(out, [Some(d(u32::MAX as u64)); 32]);
    assert_eq!(drive(c.next_n(&mut out)), 0);
}
