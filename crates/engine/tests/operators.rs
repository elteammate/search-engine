const fn d(value: u64) -> engine::core::DocId {
    assert!(value <= u32::MAX as u64);
    engine::core::DocId::new(value as u32).unwrap()
}
use engine::{
    core::DocId,
    index::{
        block::{AdvanceDoc, DocStep, PostingBlockHandle},
        cursor::{BlockCursor, Cursor, CursorExt},
        operators::{And, AndStrategy, Intersect, Limit, Or, Union},
    },
};
use std::{
    io,
    pin::Pin,
    task::{Context, Poll, Waker},
};

fn resident(docs: Vec<DocId>) -> impl Cursor<D = DocId> + Unpin {
    BlockCursor::new(PostingBlockHandle::into_iter(docs))
}
fn drive<T>(future: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    let mut future = std::pin::pin!(future);
    for _ in 0..256 {
        if let Poll::Ready(result) = future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            return result;
        }
    }
    panic!("operation failed to make progress");
}
fn operator(
    left: Vec<DocId>,
    right: Vec<DocId>,
    strategy: Option<AndStrategy>,
) -> Box<dyn Cursor<D = DocId> + Unpin> {
    let left: Pin<Box<dyn Cursor<D = DocId>>> = Box::pin(resident(left));
    let right: Pin<Box<dyn Cursor<D = DocId>>> = Box::pin(resident(right));
    if let Some(strategy) = strategy {
        Box::new(And::with_strategy(left, right, strategy))
    } else {
        Box::new(Or::new(left, right))
    }
}

#[test]
fn exhaustive_small_sets_match_reference_for_reads_and_mixed_seeks() {
    for a in 0u32..32 {
        for b in 0u32..32 {
            let left: Vec<_> = (0..5)
                .filter(|i| a & (1 << i) != 0)
                .map(|i| d(i * 2 + 1))
                .collect();
            let right: Vec<_> = (0..5)
                .filter(|i| b & (1 << i) != 0)
                .map(|i| d(i * 2 + 1))
                .collect();
            for (and, strategy) in [
                (false, AndStrategy::Leapfrog),
                (true, AndStrategy::Leapfrog),
                (true, AndStrategy::LeftFirst),
                (true, AndStrategy::RightFirst),
            ] {
                let expected: Vec<_> = (0..5)
                    .filter(|i| {
                        if and {
                            (a & b) & (1 << i) != 0
                        } else {
                            (a | b) & (1 << i) != 0
                        }
                    })
                    .map(|i| d(i * 2 + 1))
                    .collect();
                let mut cursor = operator(left.clone(), right.clone(), and.then_some(strategy));
                let mut actual = Vec::new();
                let mut batch = [None; 3];
                loop {
                    let n = drive(cursor.next_n(&mut batch)).unwrap();
                    if n == 0 {
                        break;
                    }
                    actual.extend(batch[..n].iter().map(|v| v.unwrap()));
                }
                assert_eq!(actual, expected);
                for first in 1..11 {
                    let mut cursor = operator(left.clone(), right.clone(), and.then_some(strategy));
                    let mut offset = 0;
                    for target in [first, first, 1, 5, 3, 8, 10, 1].map(d) {
                        while expected.get(offset).is_some_and(|&id| id < target) {
                            offset += 1;
                        }
                        match (drive(cursor.advance(target)).unwrap(), expected.get(offset)) {
                            (AdvanceDoc::Found(id), Some(&want)) => {
                                assert_eq!(id, want);
                                assert_eq!(id, target);
                            }
                            (AdvanceDoc::NotFound(id), Some(&want)) => {
                                assert_eq!(id, want);
                                assert!(id > target);
                            }
                            (AdvanceDoc::End, None) => {}
                            _ => panic!("wrong seek result"),
                        }
                        assert_eq!(drive(cursor.next()).unwrap(), expected.get(offset).copied());
                        offset = (offset + 1).min(expected.len());
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Op {
    Next,
    Peek,
    Seek(DocId),
}
struct Yielding<C> {
    inner: C,
    pending: Option<Op>,
}
impl<C> Yielding<C> {
    fn new(inner: C) -> Self {
        Self {
            inner,
            pending: None,
        }
    }
}
impl<C: Cursor + Unpin> Yielding<C> {
    fn gate(&mut self, cx: &mut Context<'_>, op: Op) -> bool {
        if let Some(pending) = self.pending.take() {
            assert_eq!(pending, op);
            true
        } else {
            self.pending = Some(op);
            cx.waker().wake_by_ref();
            false
        }
    }
}
impl<C: Cursor + Unpin> Cursor for Yielding<C> {
    type D = C::D;
    fn poll_peek(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<Self::D>>> {
        let this = self.get_mut();
        if !this.gate(cx, Op::Peek) {
            return Poll::Pending;
        }
        Pin::new(&mut this.inner).poll_peek(cx)
    }
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<Self::D>>> {
        let this = self.get_mut();
        if !this.gate(cx, Op::Next) {
            return Poll::Pending;
        }
        Pin::new(&mut this.inner).poll_next(cx)
    }
    fn poll_advance(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        target: DocId,
    ) -> Poll<io::Result<AdvanceDoc<Self::D>>> {
        let this = self.get_mut();
        if !this.gate(cx, Op::Seek(target)) {
            return Poll::Pending;
        }
        Pin::new(&mut this.inner).poll_advance(cx, target)
    }
}

#[test]
fn pending_children_resume_after_dropped_futures_and_batches() {
    for (and, strategy) in [
        (false, AndStrategy::Leapfrog),
        (true, AndStrategy::Leapfrog),
        (true, AndStrategy::LeftFirst),
        (true, AndStrategy::RightFirst),
    ] {
        let left = Yielding::new(resident(vec![d(1), d(2), d(4), d(8), d(u32::MAX as u64)]));
        let right = Yielding::new(resident(vec![d(1), d(4), d(6), d(8), d(u32::MAX as u64)]));
        let mut cursor: Box<dyn Cursor<D = DocId> + Unpin> = if and {
            Box::new(And::with_strategy(left, right, strategy))
        } else {
            Box::new(Or::new(left, right))
        };
        {
            let future = cursor.advance(d(3));
            assert!(
                std::pin::pin!(future)
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop()))
                    .is_pending()
            );
        }
        assert!(matches!(
            drive(cursor.advance(d(3))).unwrap(),
            AdvanceDoc::NotFound(doc0) if doc0.get() == d(4).get()));
        assert!(matches!(
            drive(cursor.advance(d(4))).unwrap(),
            AdvanceDoc::Found(doc0) if doc0.get() == d(4).get()));
        assert_eq!(drive(cursor.next()).unwrap(), Some(d(4)));
        let targets = [d(7), d(8), d(1), d(u32::MAX as u64), d(1)];
        let mut out = [None, None, None, None, None];
        let mut n = 0;
        while n < targets.len() {
            let written = drive(cursor.advance_batch(&targets[n..], &mut out[n..])).unwrap();
            assert!(written > 0);
            n += written;
        }
        assert!(matches!(out[0], Some(AdvanceDoc::NotFound(doc0)) if doc0.get() == d(8).get()));
        assert!(matches!(out[1], Some(AdvanceDoc::Found(doc0)) if doc0.get() == d(8).get()));
        assert!(matches!(out[2], Some(AdvanceDoc::NotFound(doc0)) if doc0.get() == d(8).get()));
        assert!(
            matches!(out[3], Some(AdvanceDoc::Found(doc0)) if doc0.get() == d(u32::MAX as u64).get())
        );
        assert!(
            matches!(out[4], Some(AdvanceDoc::NotFound(doc0)) if doc0.get() == d(u32::MAX as u64).get())
        );
        assert_eq!(drive(cursor.next()).unwrap(), Some(d(u32::MAX as u64)));
        assert_eq!(drive(cursor.next()).unwrap(), None);
    }
}

#[test]
fn nested_operators_and_deduplication() {
    let mut cursor = And::new(
        Or::new(
            resident(vec![d(1), d(3), d(5)]),
            resident(vec![d(2), d(3), d(4)]),
        ),
        Or::new(
            resident(vec![d(3), d(4), d(7)]),
            resident(vec![d(3), d(5), d(6)]),
        ),
    );
    let mut out = [None; 8];
    assert_eq!(drive(cursor.next_n(&mut out)).unwrap(), 3);
    assert_eq!(&out[..3], &[Some(d(3)), Some(d(4)), Some(d(5))]);
}

struct Failing;
impl Cursor for Failing {
    type D = DocId;
    fn poll_peek(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        Poll::Ready(Err(io::Error::other("failed read")))
    }
    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        Poll::Ready(Err(io::Error::other("failed read")))
    }
    fn poll_advance(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: DocId,
    ) -> Poll<io::Result<AdvanceDoc<DocId>>> {
        Poll::Ready(Err(io::Error::other("failed seek")))
    }
}
#[test]
fn errors_are_terminal_in_both_child_positions() {
    for (and, strategy) in [
        (false, AndStrategy::Leapfrog),
        (true, AndStrategy::Leapfrog),
        (true, AndStrategy::LeftFirst),
        (true, AndStrategy::RightFirst),
    ] {
        for fail_left in [false, true] {
            let fail: Box<dyn Cursor<D = DocId> + Unpin> = Box::new(Failing);
            let good: Box<dyn Cursor<D = DocId> + Unpin> = Box::new(resident(vec![d(1)]));
            let (left, right) = if fail_left {
                (fail, good)
            } else {
                (good, fail)
            };
            let mut cursor: Box<dyn Cursor<D = DocId> + Unpin> = if and {
                Box::new(And::with_strategy(left, right, strategy))
            } else {
                Box::new(Or::new(left, right))
            };
            assert_eq!(drive(cursor.next()).unwrap_err().to_string(), "failed seek");
            assert!(drive(cursor.advance(d(1))).is_err());
            assert!(drive(cursor.next_n(&mut [None; 2])).is_err());
        }
    }
}

struct Mapped<C, F> {
    cursor: C,
    map: F,
}
impl<C: Cursor<D = DocId> + Unpin, F: Fn(DocId) -> D + Unpin, D: DocStep> Cursor for Mapped<C, F> {
    type D = D;
    fn poll_peek(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<D>>> {
        let this = self.get_mut();
        Pin::new(&mut this.cursor)
            .poll_peek(cx)
            .map(|r| r.map(|d| d.map(&this.map)))
    }
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<D>>> {
        let this = self.get_mut();
        Pin::new(&mut this.cursor)
            .poll_next(cx)
            .map(|r| r.map(|d| d.map(&this.map)))
    }
    fn poll_advance(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        target: DocId,
    ) -> Poll<io::Result<AdvanceDoc<D>>> {
        let this = self.get_mut();
        Pin::new(&mut this.cursor)
            .poll_advance(cx, target)
            .map(|r| {
                r.map(|d| match d {
                    AdvanceDoc::Found(id) => AdvanceDoc::Found((this.map)(id)),
                    AdvanceDoc::NotFound(id) => AdvanceDoc::NotFound(id),
                    AdvanceDoc::End => AdvanceDoc::End,
                })
            })
    }
}
struct Frequency {
    id: DocId,
    frequency: u32,
}
struct Position {
    id: DocId,
    position: u32,
}
struct Combined {
    id: DocId,
    frequency: u32,
    position: u32,
}
impl DocStep for Frequency {
    fn doc(&self) -> DocId {
        self.id
    }
}
impl DocStep for Position {
    fn doc(&self) -> DocId {
        self.id
    }
}
impl DocStep for Combined {
    fn doc(&self) -> DocId {
        self.id
    }
}
impl Intersect<Position> for Frequency {
    type Output = Combined;
    fn intersect(self, other: Position) -> Combined {
        Combined {
            id: self.id,
            frequency: self.frequency,
            position: other.position,
        }
    }
}
impl Union<Position> for Frequency {
    type Output = Combined;
    fn union(self, other: Position) -> Combined {
        self.intersect(other)
    }
}
impl From<Frequency> for Combined {
    fn from(step: Frequency) -> Self {
        Self {
            id: step.id,
            frequency: step.frequency,
            position: 0,
        }
    }
}
impl From<Position> for Combined {
    fn from(step: Position) -> Self {
        Self {
            id: step.id,
            frequency: 0,
            position: step.position,
        }
    }
}
#[test]
fn heterogeneous_non_clone_steps_have_typed_union_and_intersection() {
    let left = || Mapped {
        cursor: Yielding::new(resident(vec![d(1), d(3)])),
        map: |id| Frequency { id, frequency: 7 },
    };
    let right = || Mapped {
        cursor: Yielding::new(resident(vec![d(2), d(3)])),
        map: |id| Position { id, position: 42 },
    };
    let mut and = And::new(left(), right());
    for _ in 0..2 {
        let step = drive(and.peek()).unwrap().unwrap();
        assert_eq!((step.id, step.frequency, step.position), (d(3), 7, 42));
    }
    for _ in 0..2 {
        let AdvanceDoc::Found(step) = drive(and.advance(d(3))).unwrap() else {
            panic!("missing match")
        };
        assert_eq!((step.id, step.frequency, step.position), (d(3), 7, 42));
    }
    let step = drive(and.next()).unwrap().unwrap();
    assert_eq!((step.id, step.frequency, step.position), (d(3), 7, 42));
    assert!(drive(and.next()).unwrap().is_none());
    let mut or = Or::new(left(), right());
    for expected in [(d(1), 7, 0), (d(2), 0, 42), (d(3), 7, 42)] {
        for _ in 0..2 {
            let AdvanceDoc::Found(step) = drive(or.advance(expected.0)).unwrap() else {
                panic!("missing match");
            };
            assert_eq!((step.id, step.frequency, step.position), expected);
        }
        let step = drive(or.next()).unwrap().unwrap();
        assert_eq!((step.id, step.frequency, step.position), expected);
    }
    assert!(drive(or.next()).unwrap().is_none());
}

struct PinnedChild {
    inner: std::cell::RefCell<Box<dyn Cursor<D = DocId> + Unpin>>,
    _pin: std::marker::PhantomPinned,
}
impl Cursor for PinnedChild {
    type D = DocId;
    fn poll_peek(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        Pin::new(&mut *self.as_ref().get_ref().inner.borrow_mut()).poll_peek(cx)
    }
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        Pin::new(&mut *self.as_ref().get_ref().inner.borrow_mut()).poll_next(cx)
    }
    fn poll_advance(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        target: DocId,
    ) -> Poll<io::Result<AdvanceDoc<DocId>>> {
        Pin::new(&mut *self.as_ref().get_ref().inner.borrow_mut()).poll_advance(cx, target)
    }
}
#[test]
fn pinned_children_and_repeated_cancellation_during_alignment() {
    for (and, strategy) in [
        (false, AndStrategy::Leapfrog),
        (true, AndStrategy::Leapfrog),
        (true, AndStrategy::LeftFirst),
        (true, AndStrategy::RightFirst),
    ] {
        let left: Pin<Box<dyn Cursor<D = DocId>>> = Box::pin(PinnedChild {
            inner: std::cell::RefCell::new(Box::new(Yielding::new(resident(vec![
                d(1),
                d(5),
                d(9),
            ])))),
            _pin: std::marker::PhantomPinned,
        });
        let right: Pin<Box<dyn Cursor<D = DocId>>> = Box::pin(PinnedChild {
            inner: std::cell::RefCell::new(Box::new(Yielding::new(resident(vec![
                d(2),
                d(4),
                d(9),
            ])))),
            _pin: std::marker::PhantomPinned,
        });
        let mut cursor: Box<dyn Cursor<D = DocId> + Unpin> = if and {
            Box::new(And::with_strategy(left, right, strategy))
        } else {
            Box::new(Or::new(left, right))
        };
        let mut finished = false;
        // Every pending future is dropped, including seeks during alignment.
        for _ in 0..64 {
            let future = cursor.advance(d(3));
            if let Poll::Ready(result) = std::pin::pin!(future)
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
            {
                assert!(
                    matches!(result.unwrap(), AdvanceDoc::NotFound(id) if id == if and { d(9) } else { d(4) })
                );
                finished = true;
                break;
            }
        }
        assert!(finished);
        assert_eq!(
            drive(cursor.next()).unwrap(),
            Some(d(if and { 9 } else { 4 }))
        );
    }
}

#[test]
fn switching_a_pending_operation_is_rejected_without_losing_it() {
    let mut cursor = And::new(
        Yielding::new(resident(vec![d(1), d(3)])),
        resident(vec![d(1), d(3)]),
    );
    let cx = &mut Context::from_waker(Waker::noop());
    assert!(Pin::new(&mut cursor).poll_advance(cx, d(1)).is_pending());
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = Pin::new(&mut cursor).poll_advance(cx, d(3));
        }))
        .is_err()
    );
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = Pin::new(&mut cursor).poll_next(cx);
        }))
        .is_err()
    );
    assert!(matches!(
        drive(cursor.advance(d(1))).unwrap(),
        AdvanceDoc::Found(doc0) if doc0.get() == d(1).get()));
    assert_eq!(drive(cursor.next()).unwrap(), Some(d(1)));
}

#[test]
fn strategies_choose_the_first_candidate_source() {
    use std::{cell::RefCell, rc::Rc};

    struct Observed<C> {
        cursor: C,
        side: char,
        seeks: Rc<RefCell<Vec<(char, DocId)>>>,
    }
    impl<C: Cursor + Unpin> Cursor for Observed<C> {
        type D = C::D;
        fn poll_peek(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<io::Result<Option<Self::D>>> {
            Pin::new(&mut self.get_mut().cursor).poll_peek(cx)
        }
        fn poll_next(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<io::Result<Option<Self::D>>> {
            Pin::new(&mut self.get_mut().cursor).poll_next(cx)
        }
        fn poll_advance(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            target: DocId,
        ) -> Poll<io::Result<AdvanceDoc<Self::D>>> {
            let this = self.get_mut();
            this.seeks.borrow_mut().push((this.side, target));
            Pin::new(&mut this.cursor).poll_advance(cx, target)
        }
    }

    for (strategy, expected_prefix) in [
        (AndStrategy::Leapfrog, [('L', d(1)), ('R', d(1))]),
        (AndStrategy::LeftFirst, [('L', d(1)), ('R', d(3))]),
        (AndStrategy::RightFirst, [('R', d(1)), ('L', d(5))]),
    ] {
        let seeks = Rc::new(RefCell::new(Vec::new()));
        let lhs = Observed {
            cursor: resident(vec![d(3), d(7)]),
            side: 'L',
            seeks: seeks.clone(),
        };
        let rhs = Observed {
            cursor: resident(vec![d(5), d(7)]),
            side: 'R',
            seeks: seeks.clone(),
        };
        let mut cursor = And::with_strategy(lhs, rhs, strategy);
        assert_eq!(cursor.strategy(), strategy);
        assert_eq!(drive(cursor.next()).unwrap(), Some(d(7)));
        assert_eq!(&seeks.borrow()[..2], &expected_prefix);
        assert_eq!(drive(cursor.next()).unwrap(), None);
    }
    assert_eq!(
        And::new(resident(vec![]), resident(vec![])).strategy(),
        AndStrategy::Leapfrog
    );
}

#[test]
fn limit_caps_batches_without_consuming_an_extra_document() {
    for limit in [0, 1, 3, 8, usize::MAX] {
        let mut child = resident(vec![d(1), d(3), d(5)]);
        let count = limit.min(3);
        {
            let mut cursor = Limit::new(Pin::new(&mut child), limit);
            let mut out = [Some(d(99)); 5];
            assert_eq!(drive(cursor.next_n(&mut [])).unwrap(), 0);
            assert_eq!(drive(cursor.next_n(&mut out)).unwrap(), count);
            assert_eq!(
                &out[..count],
                &([Some(d(1)), Some(d(3)), Some(d(5))][..count])
            );
            assert!(out[count..].iter().all(|value| *value == Some(d(99))));
            assert_eq!(drive(cursor.next()).unwrap(), None);
            assert!(matches!(
                drive(cursor.advance(d(1))).unwrap(),
                AdvanceDoc::End
            ));
        }
        assert_eq!(
            drive(child.next()).unwrap(),
            [d(1), d(3), d(5)].get(count).copied()
        );
    }
    // This child errors on either operation: a zero limit must not poll it.
    let mut cursor = Limit::new(Failing, 0);
    assert!(matches!(
        drive(cursor.advance(d(1))).unwrap(),
        AdvanceDoc::End
    ));
    assert_eq!(drive(cursor.next()).unwrap(), None);
}

#[test]
fn limit_seeks_do_not_spend_allowance_and_pending_reads_resume() {
    let child: Pin<Box<dyn Cursor<D = DocId>>> =
        Box::pin(Yielding::new(resident(vec![d(1), d(3), d(5), d(7)])));
    let mut cursor = Limit::new(child, 2);
    for target in [2, 3, 3, 1] {
        let result = drive(cursor.advance(d(target))).unwrap();
        if target == 3 {
            assert!(matches!(result, AdvanceDoc::Found(doc0) if doc0.get() == d(3).get()));
        } else {
            assert!(matches!(result, AdvanceDoc::NotFound(doc0) if doc0.get() == d(3).get()));
        }
    }
    let cx = &mut Context::from_waker(Waker::noop());
    assert!(std::pin::pin!(cursor.next()).as_mut().poll(cx).is_pending());
    assert_eq!(drive(cursor.next()).unwrap(), Some(d(3)));
    let mut out = [None; 4];
    assert_eq!(drive(cursor.next_n(&mut out)).unwrap(), 1);
    assert_eq!(out, [Some(d(5)), None, None, None]);
    let mut seeks = [None, None];
    assert_eq!(
        drive(cursor.advance_batch(&const { [d(5), d(7)] }, &mut seeks)).unwrap(),
        2
    );
    assert!(
        seeks
            .iter()
            .all(|step| matches!(step, Some(AdvanceDoc::End)))
    );
}

#[test]
fn limit_composes_with_non_clone_steps_and_propagates_errors() {
    let mut cursor = Limit::new(
        And::new(
            Mapped {
                cursor: resident(vec![d(1), d(3)]),
                map: |id| Frequency { id, frequency: 7 },
            },
            Mapped {
                cursor: resident(vec![d(1), d(3)]),
                map: |id| Position { id, position: 42 },
            },
        ),
        1,
    );
    let step = drive(cursor.next()).unwrap().unwrap();
    assert_eq!((step.id, step.frequency, step.position), (d(1), 7, 42));
    assert!(drive(cursor.next()).unwrap().is_none());
    let mut failing = Limit::new(Failing, 1);
    assert!(drive(failing.next()).is_err());
    assert!(drive(failing.advance(d(1))).is_err());
}

#[test]
fn peeks_preserve_results_across_pending_batches_seeks_and_limits() {
    use engine::index::operators::{BatchedAnd, BatchedOr, Limit};
    let leaf = || Yielding::new(resident(vec![d(1), d(3), d(5), d(7)]));
    let mut cursors: Vec<Pin<Box<dyn Cursor<D = DocId>>>> = vec![
        Box::pin(leaf()),
        Box::pin(Or::new(leaf(), leaf())),
        Box::pin(BatchedOr::new(leaf(), leaf())),
    ];
    for strategy in [
        AndStrategy::Leapfrog,
        AndStrategy::LeftFirst,
        AndStrategy::RightFirst,
    ] {
        cursors.push(Box::pin(And::with_strategy(leaf(), leaf(), strategy)));
        cursors.push(Box::pin(BatchedAnd::with_strategy(
            leaf(),
            leaf(),
            strategy,
        )));
    }
    for cursor in cursors {
        let mut cursor = Limit::new(cursor, 3);
        // Repeated peeks don't spend allowance or consume buffered children.
        for _ in 0..2 {
            assert_eq!(drive(cursor.peek()).unwrap(), Some(d(1)));
        }
        assert_eq!(drive(cursor.next()).unwrap(), Some(d(1)));
        assert!(
            matches!(drive(cursor.advance(d(2))).unwrap(), AdvanceDoc::NotFound(id) if id == d(3))
        );
        for _ in 0..2 {
            assert_eq!(drive(cursor.peek()).unwrap(), Some(d(3)));
        }
        let mut out = [None; 4];
        let mut actual = Vec::new();
        loop {
            let count = drive(cursor.next_n(&mut out)).unwrap();
            actual.extend(out[..count].iter().copied().flatten());
            if count == 0 {
                break;
            }
        }
        assert_eq!(actual, [d(3), d(5)]);
        assert_eq!(drive(cursor.peek()).unwrap(), None);
        assert_eq!(drive(cursor.peek()).unwrap(), None);
    }
}
