const fn d(value: u64) -> engine::core::DocId {
    assert!(value <= u32::MAX as u64);
    engine::core::DocId::new(value as u32).unwrap()
}
use engine::{
    core::DocId,
    index::{
        block::{AdvanceDoc, PostingBlockHandle},
        cursor::{BlockCursor, Cursor},
        dyn_source::DynPostingSource,
        ii::{InvertedIndex, PostingList, PostingSource},
        operators::AndStrategy,
    },
    query::{
        BuildError, Node, PostingProperties, QueryDraft,
        execute::{Executor, execute},
        language::evaluate,
        plan::{Catalog, PlanError, PlanOperation, plan},
    },
};
use std::{
    cell::Cell,
    io,
    pin::Pin,
    rc::Rc,
    task::{Context, Poll, Waker},
};

fn drive<T>(future: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    let mut future = std::pin::pin!(future);
    for _ in 0..4096 {
        if let Poll::Ready(result) = future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            return result;
        }
    }
    panic!("no progress");
}
fn collect(mut executor: Executor<'_>) -> Vec<DocId> {
    let mut result = Vec::new();
    let mut batch = [None; 3];
    loop {
        let count = drive(executor.next_batch(&mut batch)).unwrap();
        if count == 0 {
            return result;
        }
        result.extend(batch[..count].iter().map(|id| id.unwrap()));
    }
}
#[derive(Default)]
struct Stats {
    opens: Cell<usize>,
    polls: Cell<usize>,
}
struct Source {
    docs: Vec<DocId>,
    stats: Rc<Stats>,
    yielding: bool,
    failing: bool,
}
impl DynPostingSource for Source {
    type D = DocId;
    fn num_docs(&self) -> u64 {
        self.docs.len() as u64
    }
    fn num_blocks(&self) -> u64 {
        1
    }
    fn cursor(&self) -> Pin<Box<dyn Cursor<D = DocId> + '_>> {
        self.stats.opens.set(self.stats.opens.get() + 1);
        Box::pin(Tracked {
            inner: Box::pin(BlockCursor::new(PostingBlockHandle::into_iter(
                self.docs.clone(),
            ))),
            stats: self.stats.clone(),
            yielding: self.yielding,
            failing: self.failing,
            pending: None,
        })
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Next,
    Seek(DocId),
}
struct Tracked {
    inner: Pin<Box<dyn Cursor<D = DocId>>>,
    stats: Rc<Stats>,
    yielding: bool,
    failing: bool,
    pending: Option<Op>,
}
impl Tracked {
    fn gate(&mut self, cx: &mut Context<'_>, op: Op) -> Poll<io::Result<()>> {
        self.stats.polls.set(self.stats.polls.get() + 1);
        if self.failing {
            return Poll::Ready(Err(io::Error::other("posting read failed")));
        }
        if self.yielding {
            if let Some(pending) = self.pending.take() {
                assert_eq!(pending, op);
            } else {
                self.pending = Some(op);
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
        }
        Poll::Ready(Ok(()))
    }
}
impl Cursor for Tracked {
    type D = DocId;
    fn poll_peek(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        let this = self.get_mut();
        std::task::ready!(this.gate(cx, Op::Next))?;
        this.inner.as_mut().poll_peek(cx)
    }
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<Option<DocId>>> {
        let this = self.get_mut();
        std::task::ready!(this.gate(cx, Op::Next))?;
        this.inner.as_mut().poll_next(cx)
    }
    fn poll_advance(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        target: DocId,
    ) -> Poll<io::Result<AdvanceDoc<DocId>>> {
        let this = self.get_mut();
        std::task::ready!(this.gate(cx, Op::Seek(target)))?;
        this.inner.as_mut().poll_advance(cx, target)
    }
}
fn index(
    entries: &[(&str, &[DocId])],
    stats: &Rc<Stats>,
    yielding: bool,
    failing: bool,
) -> InvertedIndex<'static, engine::Term> {
    let mut index = InvertedIndex::default();
    for (key, docs) in entries {
        index.insert(PostingList::new(
            engine::Term::new(key),
            PostingSource::DocId(Box::new(Source {
                docs: docs.to_vec(),
                stats: stats.clone(),
                yielding,
                failing,
            })),
        ));
    }
    index
}

#[test]
fn scripts_build_shared_dags_and_run_with_distinct_fields() {
    let dag = evaluate(
        r#"
        fn title(word) { load(TITLE, word, NONE) }
        let a = title("rust");
        ((a & load(CONTENT, "search", NONE)) | a).limit(10)
    "#,
    )
    .unwrap();
    assert_eq!(
        dag.nodes()
            .iter()
            .filter(|n| matches!(n, Node::Load { .. }))
            .count(),
        2
    );
    let stats = Rc::new(Stats::default());
    let title = index(
        &[("rust", &const { [d(1), d(3), d(9)] })],
        &stats,
        false,
        false,
    );
    let content = index(
        &[
            ("search", &const { [d(3), d(5)] }),
            ("rust", &const { [d(2), d(4)] }),
        ],
        &stats,
        false,
        false,
    );
    let mut catalog = Catalog::new();
    catalog.insert("title", &title);
    catalog.insert("content", &content);
    let bound = plan(&dag, &catalog).unwrap();
    assert_eq!(stats.opens.get(), 0);
    assert!(!bound.explain().contains("And("));
    let executor = execute(&bound);
    assert_eq!(stats.polls.get(), 0);
    assert_eq!(collect(executor), [d(1), d(3), d(9)]);
    assert_eq!(collect(execute(&bound)), [d(1), d(3), d(9)]);
    let dag = evaluate(r#"load(TITLE, "rust", NONE) | load(CONTENT, "rust", NONE)"#).unwrap();
    assert_eq!(
        collect(execute(&plan(&dag, &catalog).unwrap())),
        [d(1), d(2), d(3), d(4), d(9)]
    );
}

#[test]
fn shared_branches_get_independent_cursors_and_resume_pending_batches() {
    let stats = Rc::new(Stats::default());
    let index = index(
        &[
            ("common", &const { [d(1), d(2), d(3), d(4), d(5)] }),
            ("a", &const { [d(1), d(4)] }),
            ("b", &const { [d(2), d(5)] }),
        ],
        &stats,
        true,
        false,
    );
    let mut catalog = Catalog::new();
    catalog.insert("content", &index);
    let dag = evaluate(
        r#"
        let common = load(CONTENT, "common", NONE);
        (common & load(CONTENT, "a", NONE)) | (common & load(CONTENT, "b", NONE))
    "#,
    )
    .unwrap();
    let bound = plan(&dag, &catalog).unwrap();
    let mut executor = execute(&bound);
    assert_eq!(stats.opens.get(), 4);
    assert_eq!(drive(executor.next_batch(&mut [])).unwrap(), 0);
    assert_eq!(stats.polls.get(), 0);
    {
        let mut out = [None; 2];
        let future = executor.next_batch(&mut out);
        assert!(
            std::pin::pin!(future)
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }
    assert_eq!(collect(executor), [d(1), d(2), d(4), d(5)]);
}

#[test]
fn planner_validates_even_empty_branches_and_zero_limits() {
    let stats = Rc::new(Stats::default());
    let index = index(&[("a", &const { [d(1)] })], &stats, false, false);
    let mut catalog = Catalog::new();
    catalog.insert("title", &index);
    for script in [
        r#"load(TITLE, "missing", FREQUENCY | POSITIONS)"#,
        r#"(empty() & load(TITLE, "a", 1024)).limit(0)"#,
    ] {
        assert!(matches!(
            plan(&evaluate(script).unwrap(), &catalog),
            Err(PlanError::UnsupportedProperties(_))
        ));
    }
    assert!(matches!(
        plan(&evaluate(r#"load("typo", "a", NONE)"#).unwrap(), &catalog),
        Err(PlanError::UnknownField(_))
    ));
    for script in [
        r#"load(TITLE, "a", NONE).limit(1) & empty()"#,
        "empty().limit(1).limit(2)",
    ] {
        assert!(matches!(
            plan(&evaluate(script).unwrap(), &catalog),
            Err(PlanError::NestedLimit)
        ));
    }
    assert_eq!(stats.opens.get(), 0);
}

#[test]
fn planner_simplifies_missing_terms_duplicates_and_limits() {
    let stats = Rc::new(Stats::default());
    let index = index(
        &[("café", &const { [d(1), d(3), d(u32::MAX as u64)] })],
        &stats,
        false,
        false,
    );
    let mut catalog = Catalog::new();
    catalog.insert("title", &index);
    for (script, expected) in [
        (r#"load(TITLE, "café", NONE).limit(2)"#, vec![d(1), d(3)]),
        (r#"load(TITLE, "café", NONE).limit(0)"#, vec![]),
        (
            r#"load(TITLE, "CAFÉ", NONE)"#,
            vec![d(1), d(3), d(u32::MAX as u64)],
        ),
        (
            r#"load(TITLE, "café", NONE) & load(TITLE, "missing", NONE)"#,
            vec![],
        ),
        (
            r#"load(TITLE, "café", NONE) | load(TITLE, "missing", NONE)"#,
            vec![d(1), d(3), d(u32::MAX as u64)],
        ),
    ] {
        let bound = plan(&evaluate(script).unwrap(), &catalog).unwrap();
        assert_eq!(collect(execute(&bound)), expected);
    }
    let dag = evaluate(r#"load(TITLE, "café", NONE) | load(TITLE, "café", NONE)"#).unwrap();
    assert_eq!(dag.nodes().len(), 2);
    let bound = plan(&dag, &catalog).unwrap();
    assert!(matches!(
        bound.nodes()[bound.root()].operation,
        PlanOperation::Load { .. }
    ));
    assert_eq!(bound.estimated_docs(), 3);
}

#[test]
fn planner_chooses_the_smaller_side_after_canonical_ordering() {
    let stats = Rc::new(Stats::default());
    let index = index(
        &[
            ("small", &const { [d(3)] }),
            ("large", &const { [d(1), d(2), d(3)] }),
        ],
        &stats,
        false,
        false,
    );
    let mut catalog = Catalog::new();
    catalog.insert("content", &index);
    for (lhs, rhs, expected) in [
        ("small", "large", AndStrategy::RightFirst),
        ("large", "small", AndStrategy::RightFirst),
    ] {
        let draft = QueryDraft::new();
        let lhs = draft.load("content", lhs, PostingProperties::NONE).unwrap();
        let rhs = draft.load("content", rhs, PostingProperties::NONE).unwrap();
        let bound = plan(&lhs.and(&rhs).unwrap().finish(), &catalog).unwrap();
        assert!(
            matches!(bound.nodes()[bound.root()].operation, PlanOperation::And { strategy, .. } if strategy == expected)
        );
        assert_eq!(bound.estimated_docs(), 1);
        assert_eq!(collect(execute(&bound)), [d(3)]);
    }
}

#[test]
fn language_and_builder_report_errors_and_bound_work() {
    for script in [
        "42",
        "let =",
        "empty().limit(-1)",
        r#"load(TITLE, "a", -1)"#,
        "loop {}",
        r#"import "anything"; empty()"#,
    ] {
        assert!(evaluate(script).is_err(), "accepted {script}");
    }
    let first = QueryDraft::new();
    let second = QueryDraft::new();
    assert!(matches!(
        first.empty().unwrap().and(&second.empty().unwrap()),
        Err(BuildError::MixedDrafts)
    ));
    let mut deep = first.empty().unwrap();
    for _ in 1..128 {
        deep = deep.limit(1).unwrap();
    }
    assert!(matches!(deep.limit(1), Err(BuildError::TooDeep)));
    let many = QueryDraft::new();
    for n in 0..4096 {
        many.load("content", n.to_string(), PostingProperties::NONE)
            .unwrap();
    }
    assert!(matches!(many.empty(), Err(BuildError::TooManyNodes)));
}

#[test]
fn dag_expansion_is_bounded_before_execution() {
    let stats = Rc::new(Stats::default());
    let mut index = index(&[("base", &const { [d(1)] })], &stats, false, false);
    let draft = QueryDraft::new();
    let mut query = draft
        .load("content", "base", PostingProperties::NONE)
        .unwrap();
    for i in 0..15 {
        let a = format!("a{i}");
        let b = format!("b{i}");
        for key in [&a, &b] {
            index.insert(PostingList::new(
                engine::Term::new(&key),
                PostingSource::DocId(Box::new(Source {
                    docs: vec![d(1)],
                    stats: stats.clone(),
                    yielding: false,
                    failing: false,
                })),
            ));
        }
        let a = draft.load("content", a, PostingProperties::NONE).unwrap();
        let b = draft.load("content", b, PostingProperties::NONE).unwrap();
        query = query.and(&a).unwrap().or(&query.and(&b).unwrap()).unwrap();
    }
    let mut catalog = Catalog::new();
    catalog.insert("content", &index);
    assert!(matches!(
        plan(&query.finish(), &catalog),
        Err(PlanError::TooManyCursors)
    ));
    assert_eq!(stats.opens.get(), 0);
}

#[test]
fn executor_propagates_io_errors_instead_of_exhaustion() {
    let stats = Rc::new(Stats::default());
    let index = index(&[("a", &const { [d(1)] })], &stats, false, true);
    let mut catalog = Catalog::new();
    catalog.insert("content", &index);
    let dag = evaluate(r#"load(CONTENT, "a", NONE).limit(1)"#).unwrap();
    let bound = plan(&dag, &catalog).unwrap();
    let mut executor = execute(&bound);
    assert_eq!(
        drive(executor.next_batch(&mut [None; 3]))
            .unwrap_err()
            .to_string(),
        "posting read failed"
    );
    assert!(drive(executor.next()).is_err());
}

#[test]
fn disk_query_runs_across_blocks_and_field_files() {
    use engine::index::{builder::DiskIndexWriter, loader};
    struct Temp(std::path::PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let temp = Temp(std::env::temp_dir().join(format!("engine-query-{}", std::process::id())));
    std::fs::create_dir(&temp.0).unwrap();
    monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
        .build()
        .unwrap()
        .block_on(async {
            let title_path = temp.0.join("title.bin");
            let content_path = temp.0.join("content.bin");
            let mut title = DiskIndexWriter::create(&title_path).await.unwrap();
            title
                .append("rust", (2..2002).step_by(2).map(d))
                .await
                .unwrap();
            title.finish().await.unwrap();
            let mut content = DiskIndexWriter::create(&content_path).await.unwrap();
            content
                .append("rust", (1..2000).step_by(2).map(d))
                .await
                .unwrap();
            content
                .append("search", (3..2003).step_by(3).map(d))
                .await
                .unwrap();
            content.finish().await.unwrap();
            let title = loader::open(&title_path).await.unwrap();
            let content = loader::open(&content_path).await.unwrap();
            let mut catalog = Catalog::new();
            catalog.insert("title", &title);
            catalog.insert("content", &content);
            let dag = evaluate(
                r#"
            ((load(TITLE, "rust", NONE) | load(CONTENT, "rust", NONE))
                & load(CONTENT, "search", NONE)).limit(600)
        "#,
            )
            .unwrap();
            let bound = plan(&dag, &catalog).unwrap();
            let mut executor = execute(&bound);
            let mut actual = Vec::new();
            let mut batch = [None; 37];
            loop {
                let count = executor.next_batch(&mut batch).await.unwrap();
                if count == 0 {
                    break;
                }
                actual.extend(batch[..count].iter().map(|id| id.unwrap()));
            }
            assert_eq!(
                actual,
                (3..2003).step_by(3).map(d).take(600).collect::<Vec<_>>()
            );
        });
}

// Replay at the leaf protocol boundary: no posting data or original source is
// available. Recorded requests and replies drive fresh real And/Or/Limit nodes.
mod tracing_tests {
    use super::*;
    use engine::{
        query::{
            execute::execute_traced,
            language::evaluate_traced,
            plan::plan_traced,
            trace::{
                AdvanceSnapshot, Completion, ExecutionEvent, OperationSnapshot, Outcome, Request,
            },
        },
        tracing::{RecordKind, Recording, RecordingTracer},
    };
    use std::{
        cell::RefCell,
        collections::{HashMap, VecDeque},
    };

    fn events(recording: &Recording) -> Vec<ExecutionEvent> {
        recording
            .records
            .iter()
            .filter_map(|record| match &record.kind {
                RecordKind::Structured { value } => serde_json::from_value(value.clone()).ok(),
                _ => None,
            })
            .collect()
    }
    fn run(trace: &RecordingTracer, catalog: &Catalog<'_>, script: &str) -> Vec<DocId> {
        let dag = evaluate_traced(script, trace).unwrap();
        let bound = plan_traced(&dag, catalog, trace).unwrap();
        let mut runner = execute_traced(&bound, trace);
        // Abandon the first future, then resume the pending read through a batch.
        assert!(
            std::pin::pin!(runner.next())
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        let mut docs = Vec::new();
        let mut out = [Some(d(u32::MAX as u64)); 3];
        loop {
            let count = drive(runner.next_batch(&mut out)).unwrap();
            if count == 0 {
                break;
            }
            docs.extend(out[..count].iter().map(|d| d.unwrap()));
        }
        docs
    }
    struct Reply {
        request: Request,
        outcome: Outcome,
        wakes: usize,
    }
    struct ReplaySource {
        replies: RefCell<VecDeque<VecDeque<Reply>>>,
        docs: u64,
    }
    impl DynPostingSource for ReplaySource {
        type D = DocId;
        fn num_docs(&self) -> u64 {
            self.docs
        }
        fn num_blocks(&self) -> u64 {
            1
        }
        fn cursor(&self) -> Pin<Box<dyn Cursor<D = DocId> + '_>> {
            Box::pin(ReplayCursor(
                self.replies
                    .borrow_mut()
                    .pop_front()
                    .expect("extra leaf instance"),
            ))
        }
    }
    struct ReplayCursor(VecDeque<Reply>);
    impl ReplayCursor {
        fn reply(&mut self, request: Request, cx: &Context<'_>) -> Outcome {
            let reply = self.0.pop_front().expect("unrecorded leaf poll");
            assert_eq!(reply.request, request);
            for _ in 0..reply.wakes {
                cx.waker().wake_by_ref();
            }
            reply.outcome
        }
    }
    impl Drop for ReplayCursor {
        fn drop(&mut self) {
            assert!(self.0.is_empty(), "recorded leaf polls were not replayed");
        }
    }
    fn completion<T>(value: Completion<T>) -> Poll<io::Result<T>> {
        match value {
            Completion::Pending => Poll::Pending,
            Completion::Ready(value) => Poll::Ready(Ok(value)),
            Completion::Error(error) => Poll::Ready(Err(match error.raw_os_error {
                Some(code) => io::Error::from_raw_os_error(code),
                None => io::Error::other(error.message),
            })),
        }
    }
    impl Cursor for ReplayCursor {
        type D = DocId;
        fn poll_next_n(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            out: &mut [Option<DocId>],
        ) -> Poll<io::Result<usize>> {
            let Outcome::NextBatch {
                completion: result,
                after,
            } = self.get_mut().reply(
                Request::NextBatch {
                    before: out.to_vec(),
                },
                cx,
            )
            else {
                panic!("wrong operation")
            };
            out.clone_from_slice(&after);
            completion(result)
        }
        fn poll_advance_batch(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            targets: &[DocId],
            out: &mut [Option<AdvanceDoc<DocId>>],
        ) -> Poll<io::Result<usize>> {
            let before = out
                .iter()
                .map(|v| v.as_ref().map(AdvanceSnapshot::from))
                .collect();
            let Outcome::AdvanceBatch {
                completion: result,
                after,
            } = self.get_mut().reply(
                Request::AdvanceBatch {
                    targets: targets.to_vec(),
                    before,
                },
                cx,
            )
            else {
                panic!("wrong operation")
            };
            for (slot, value) in out.iter_mut().zip(after) {
                *slot = value.map(|v| match v {
                    AdvanceSnapshot::Found(id) => AdvanceDoc::Found(id),
                    AdvanceSnapshot::NotFound(id) => AdvanceDoc::NotFound(id),
                    AdvanceSnapshot::End => AdvanceDoc::End,
                });
            }
            completion(result)
        }
        fn poll_peek(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<io::Result<Option<DocId>>> {
            let Outcome::Peek { completion: result } = self.get_mut().reply(Request::Peek, cx)
            else {
                panic!("wrong operation")
            };
            completion(result)
        }
        fn poll_next(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<io::Result<Option<DocId>>> {
            let Outcome::Next { completion: result } = self.get_mut().reply(Request::Next, cx)
            else {
                panic!("wrong operation")
            };
            completion(result)
        }
        fn poll_advance(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            target: DocId,
        ) -> Poll<io::Result<AdvanceDoc<DocId>>> {
            let Outcome::Advance { completion: result } =
                self.get_mut().reply(Request::Advance { target }, cx)
            else {
                panic!("wrong operation")
            };
            completion(result).map(|r| {
                r.map(|value| match value {
                    AdvanceSnapshot::Found(id) => AdvanceDoc::Found(id),
                    AdvanceSnapshot::NotFound(id) => AdvanceDoc::NotFound(id),
                    AdvanceSnapshot::End => AdvanceDoc::End,
                })
            })
        }
    }

    #[test]
    fn recorded_leaf_replies_reconstruct_the_exact_execution_flow() {
        let script = r#"
            let common = load(CONTENT, "common", NONE);
            ((common & load(CONTENT, "a", NONE)) | (common & load(CONTENT, "b", NONE))).limit(3)
        "#;
        let original = {
            let trace = RecordingTracer::new();
            let stats = Rc::new(Stats::default());
            let index = index(
                &[
                    (
                        "common",
                        &const { [d(1), d(2), d(3), d(4), d(u32::MAX as u64)] },
                    ),
                    ("a", &const { [d(2), d(4)] }),
                    ("b", &const { [d(1), d(3), d(u32::MAX as u64)] }),
                ],
                &stats,
                true,
                false,
            );
            let mut catalog = Catalog::new();
            catalog.insert("content", &index);
            assert_eq!(run(&trace, &catalog, script), [d(1), d(2), d(3)]);
            trace.finish()
        }; // Original data, plan, and sources are gone.
        assert!(original.is_complete());
        let original: Recording =
            serde_json::from_slice(&serde_json::to_vec(&original).unwrap()).unwrap();
        let flow = events(&original);
        assert!(
            flow.iter()
                .any(|e| matches!(e, ExecutionEvent::RequestAbandoned { .. }))
        );
        assert!(
            flow.iter()
                .any(|e| matches!(e, ExecutionEvent::Wake { .. }))
        );
        let snapshot = flow
            .iter()
            .find_map(|e| {
                if let ExecutionEvent::ExecutionStarted { plan, .. } = e {
                    Some(plan)
                } else {
                    None
                }
            })
            .unwrap();
        let mut leaves = HashMap::new();
        let mut streams: HashMap<u64, VecDeque<Reply>> = HashMap::new();
        for event in &flow {
            match event {
                ExecutionEvent::CursorCreated {
                    cursor, physical, ..
                } => {
                    if let OperationSnapshot::Load { field, term } =
                        &snapshot.nodes[*physical].operation
                    {
                        leaves.insert(
                            *cursor,
                            (
                                field.clone(),
                                term.clone(),
                                snapshot.nodes[*physical].estimated_docs,
                            ),
                        );
                        streams.insert(*cursor, VecDeque::new());
                    }
                }
                ExecutionEvent::CursorPoll {
                    cursor, request, ..
                } if leaves.contains_key(cursor) => {
                    streams.get_mut(cursor).unwrap().push_back(Reply {
                        request: request.clone(),
                        outcome: Outcome::Next {
                            completion: Completion::Pending,
                        },
                        wakes: 0,
                    });
                }
                ExecutionEvent::Wake { cursor, .. } if leaves.contains_key(cursor) => {
                    streams.get_mut(cursor).unwrap().back_mut().unwrap().wakes += 1;
                }
                ExecutionEvent::CursorReturned {
                    cursor, outcome, ..
                } if leaves.contains_key(cursor) => {
                    streams.get_mut(cursor).unwrap().back_mut().unwrap().outcome = outcome.clone();
                }
                _ => {}
            }
        }
        type SourceReplies = (u64, VecDeque<VecDeque<Reply>>);
        let mut grouped: HashMap<(String, String), SourceReplies> = HashMap::new();
        let mut ids: Vec<_> = leaves.keys().copied().collect();
        ids.sort();
        for id in ids {
            let (field, term, docs) = leaves.remove(&id).unwrap();
            grouped
                .entry((field, term.to_string()))
                .or_insert_with(|| (docs, VecDeque::new()))
                .1
                .push_back(streams.remove(&id).unwrap());
        }
        let mut index = InvertedIndex::default();
        for ((field, term), (docs, replies)) in grouped {
            assert_eq!(field, "content");
            index.insert(PostingList::new(
                term.into(),
                PostingSource::DocId(Box::new(ReplaySource {
                    docs,
                    replies: RefCell::new(replies),
                })),
            ));
        }
        let script = original
            .records
            .iter()
            .find_map(|r| match &r.kind {
                RecordKind::Structured { value } if value["event"] == "script_started" => {
                    value["script"].as_str()
                }
                _ => None,
            })
            .unwrap();
        let mut catalog = Catalog::new();
        catalog.insert("content", &index);
        let replay = RecordingTracer::new();
        assert_eq!(run(&replay, &catalog, script), [d(1), d(2), d(3)]);
        let replay = replay.finish();
        assert!(replay.is_complete());
        assert_eq!(events(&replay), flow);
    }

    #[test]
    fn planner_records_resolution_simplification_and_failure_without_opening_sources() {
        let trace = RecordingTracer::new();
        let stats = Rc::new(Stats::default());
        let index = index(&[("a", &const { [d(1), d(2)] })], &stats, false, false);
        let mut catalog = Catalog::new();
        catalog.insert("content", &index);
        let dag = evaluate(r#"load(CONTENT, "a", NONE) | load(CONTENT, "missing", NONE)"#).unwrap();
        plan_traced(&dag, &catalog, &trace).unwrap();
        let bad = evaluate(r#"load(CONTENT, "a", FREQUENCY)"#).unwrap();
        assert!(plan_traced(&bad, &catalog, &trace).is_err());
        assert_eq!(stats.opens.get(), 0);
        let recording = trace.finish();
        assert!(recording.is_complete());
        let values: Vec<_> = recording
            .records
            .iter()
            .filter_map(|r| {
                if let RecordKind::Structured { value } = &r.kind {
                    Some(value)
                } else {
                    None
                }
            })
            .collect();
        assert!(
            values
                .iter()
                .any(|v| v["event"] == "resolved" && v["found"] == false)
        );
        assert!(
            values
                .iter()
                .any(|v| v["event"] == "simplified" && v["reason"] == "empty union operand")
        );
        assert!(values.iter().any(|v| v["event"] == "planning_failed"));
    }

    #[test]
    fn errors_and_partial_batch_buffers_are_recorded() {
        struct BatchSource;
        struct BatchCursor;
        impl DynPostingSource for BatchSource {
            type D = DocId;
            fn num_docs(&self) -> u64 {
                2
            }
            fn num_blocks(&self) -> u64 {
                1
            }
            fn cursor(&self) -> Pin<Box<dyn Cursor<D = DocId> + '_>> {
                Box::pin(BatchCursor)
            }
        }
        impl Cursor for BatchCursor {
            type D = DocId;
            fn poll_peek(
                self: Pin<&mut Self>,
                _: &mut Context<'_>,
            ) -> Poll<io::Result<Option<DocId>>> {
                panic!("batch override bypassed")
            }
            fn poll_next(
                self: Pin<&mut Self>,
                _: &mut Context<'_>,
            ) -> Poll<io::Result<Option<DocId>>> {
                panic!("batch override bypassed")
            }
            fn poll_advance(
                self: Pin<&mut Self>,
                _: &mut Context<'_>,
                _: DocId,
            ) -> Poll<io::Result<AdvanceDoc<DocId>>> {
                panic!("unexpected seek")
            }
            fn poll_next_n(
                self: Pin<&mut Self>,
                _: &mut Context<'_>,
                out: &mut [Option<DocId>],
            ) -> Poll<io::Result<usize>> {
                out[0] = Some(d(u32::MAX as u64));
                Poll::Ready(Err(io::Error::from_raw_os_error(5)))
            }
        }
        let trace = RecordingTracer::new();
        let mut index = InvertedIndex::default();
        index.insert(PostingList::new(
            "a".into(),
            PostingSource::DocId(Box::new(BatchSource)),
        ));
        let mut catalog = Catalog::new();
        catalog.insert("content", &index);
        let bound = plan(&evaluate(r#"load(CONTENT, "a", NONE)"#).unwrap(), &catalog).unwrap();
        {
            let mut executor = execute_traced(&bound, &trace);
            let mut out = [Some(d(11)), Some(d(22))];
            assert_eq!(
                drive(executor.next_batch(&mut out))
                    .unwrap_err()
                    .raw_os_error(),
                Some(5)
            );
        }
        let recording = trace.finish();
        assert!(recording.is_complete());
        assert!(events(&recording).iter().any(|e| matches!(e,
            ExecutionEvent::CursorReturned { outcome: Outcome::NextBatch { completion: Completion::Error(error), after }, .. }
            if error.raw_os_error == Some(5) && after == &[Some(d(u32::MAX as u64)), Some(d(22))])));
        assert!(events(&recording).iter().any(|e| matches!(
            e,
            ExecutionEvent::ExecutionDropped {
                error_observed: true,
                ..
            }
        )));
    }
    #[test]
    fn wake_after_executor_drop_is_linked_and_keeps_recording_open() {
        struct WaitingSource(Rc<RefCell<Option<Waker>>>);
        struct WaitingCursor(Rc<RefCell<Option<Waker>>>);
        impl DynPostingSource for WaitingSource {
            type D = DocId;
            fn num_docs(&self) -> u64 {
                1
            }
            fn num_blocks(&self) -> u64 {
                1
            }
            fn cursor(&self) -> Pin<Box<dyn Cursor<D = DocId> + '_>> {
                Box::pin(WaitingCursor(self.0.clone()))
            }
        }
        impl Cursor for WaitingCursor {
            type D = DocId;
            fn poll_peek(
                self: Pin<&mut Self>,
                cx: &mut Context<'_>,
            ) -> Poll<io::Result<Option<DocId>>> {
                *self.0.borrow_mut() = Some(cx.waker().clone());
                Poll::Pending
            }
            fn poll_next(
                self: Pin<&mut Self>,
                cx: &mut Context<'_>,
            ) -> Poll<io::Result<Option<DocId>>> {
                *self.0.borrow_mut() = Some(cx.waker().clone());
                Poll::Pending
            }
            fn poll_advance(
                self: Pin<&mut Self>,
                _: &mut Context<'_>,
                _: DocId,
            ) -> Poll<io::Result<AdvanceDoc<DocId>>> {
                unreachable!()
            }
        }
        let saved = Rc::new(RefCell::new(None));
        let mut index = InvertedIndex::default();
        index.insert(PostingList::new(
            "a".into(),
            PostingSource::DocId(Box::new(WaitingSource(saved.clone()))),
        ));
        let mut catalog = Catalog::new();
        catalog.insert("content", &index);
        let bound = plan(&evaluate(r#"load(CONTENT, "a", NONE)"#).unwrap(), &catalog).unwrap();
        let trace = RecordingTracer::new();
        {
            let mut executor = execute_traced(&bound, &trace);
            assert!(
                std::pin::pin!(executor.next())
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop()))
                    .is_pending()
            );
        }
        // The captured waker's context outlives both request and executor.
        assert!(trace.snapshot().open_contexts.len() > 1);
        saved.borrow_mut().take().unwrap().wake();
        let recording = trace.finish();
        assert!(recording.is_complete());
        let flow = events(&recording);
        let dropped = flow
            .iter()
            .position(|e| {
                matches!(
                    e,
                    ExecutionEvent::CursorDropped {
                        last_poll_pending: true,
                        ..
                    }
                )
            })
            .unwrap();
        let wake = flow
            .iter()
            .position(|e| {
                matches!(
                    e,
                    ExecutionEvent::Wake {
                        cursor: 0,
                        poll: 1,
                        by_ref: false
                    }
                )
            })
            .unwrap();
        assert!(wake > dropped);
    }
}

#[test]
fn canonical_boolean_planning_validates_before_rewriting() {
    let stats = Rc::new(Stats::default());
    let index = index(
        &[
            ("a", &[d(1), d(2), d(3)]),
            ("b", &[d(2), d(3)]),
            ("c", &[d(3), d(4)]),
        ],
        &stats,
        false,
        false,
    );
    let mut catalog = Catalog::new();
    catalog.insert("content", &index);
    let definitions = r#"let a=load(CONTENT,"A",NONE);let b=load(CONTENT,"b",NONE);let c=load(CONTENT,"c",NONE);"#;
    for (expression, expected, operator) in [
        ("a.and_not(a)", vec![], "Empty"),
        ("(a & b).and_not(b & a)", vec![], "Empty"),
        ("((a & b) & c).and_not(c & (b & a))", vec![], "Empty"),
        ("(a | (b | a)).and_not(b | a)", vec![], "Empty"),
        ("a & (a | b)", vec![d(1), d(2), d(3)], "Load"),
        ("a | (a & b)", vec![d(1), d(2), d(3)], "Load"),
        ("a.and_not(b) & b", vec![], "Empty"),
        ("(a & b).and_not(a)", vec![], "Empty"),
        ("a.and_not(b).and_not(c)", vec![d(1)], "AndNot"),
        ("a.and_not(empty())", vec![d(1), d(2), d(3)], "Load"),
        ("a - b", vec![d(1)], "AndNot"),
        ("a & !a", vec![], "Empty"),
        ("a & !b", vec![d(1)], "AndNot"),
        ("!b & a", vec![d(1)], "AndNot"),
        ("(a & b & c) | (c & a & b)", vec![d(3)], "And"),
        ("(a | b).and_not(c)", vec![d(1), d(2)], "AndNot"),
    ] {
        let dag = evaluate(&format!("{definitions}{expression}")).unwrap();
        let bound = plan(&dag, &catalog).unwrap();
        assert!(
            bound.explain().contains(operator),
            "{expression}: {}",
            bound.explain()
        );
        assert_eq!(collect(execute(&bound)), expected, "{expression}");
    }
    for expression in [
        r#"empty() & load("unknown","a",NONE)"#,
        r#"load("unknown","a",NONE).and_not(load("unknown","a",NONE))"#,
        r#"empty().and_not(load(CONTENT,"a",POSITIONS))"#,
        r#"load(CONTENT,"a",NONE).limit(0).and_not(empty())"#,
    ] {
        assert!(
            plan(&evaluate(expression).unwrap(), &catalog).is_err(),
            "{expression}"
        );
    }
}
#[test]
fn rejection_work_limits_deadlines_and_cancellation_are_observed_inside_batches() {
    use engine::query::{budget::ExecutionOptions, execute::execute_with_options};
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };
    let stats = Rc::new(Stats::default());
    let docs = (1..1_000).map(d).collect::<Vec<_>>();
    let index = index(&[("a", &docs), ("b", &docs)], &stats, false, false);
    let mut catalog = Catalog::new();
    catalog.insert("content", &index);
    let bound = plan(
        &evaluate(r#"load(CONTENT,"a",NONE).and_not(load(CONTENT,"b",NONE)).limit(1)"#).unwrap(),
        &catalog,
    )
    .unwrap();
    let cancellation = Arc::new(AtomicBool::new(false));
    let options = ExecutionOptions {
        max_work: 100,
        work_per_poll: 1,
        cancellation: cancellation.clone(),
        ..ExecutionOptions::default()
    };
    let mut executor = execute_with_options(&bound, options);
    assert!(
        drive(executor.next())
            .unwrap_err()
            .to_string()
            .contains("budget")
    );
    let mut executor = execute_with_options(
        &bound,
        ExecutionOptions {
            timeout: Duration::ZERO,
            ..ExecutionOptions::default()
        },
    );
    assert_eq!(
        drive(executor.next()).unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
    let mut executor = execute_with_options(
        &bound,
        ExecutionOptions {
            work_per_poll: 1,
            cancellation: cancellation.clone(),
            ..ExecutionOptions::default()
        },
    );
    assert!(
        std::pin::pin!(executor.next())
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    cancellation.store(true, Ordering::Relaxed);
    assert_eq!(
        drive(executor.next()).unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
    // A quantum of one must still progress through nested operator wrappers.
    let mut executor = execute_with_options(
        &bound,
        ExecutionOptions {
            work_per_poll: 1,
            ..ExecutionOptions::default()
        },
    );
    assert_eq!(drive(executor.next()).unwrap(), None);
}

#[test]
fn prepared_complements_use_live_snapshots_respect_limits_and_invalidate_on_rebind() {
    use engine::query::complement::ComplementOptions;
    let stats = Rc::new(Stats::default());
    let index = index(
        &[
            ("all", &[d(1), d(2), d(3), d(4), d(5), d(6)]),
            ("the", &[d(1), d(2), d(3), d(4)]),
        ],
        &stats,
        false,
        false,
    );
    let mut catalog = Catalog::new();
    catalog.insert("content", &index);
    let options = || ComplementOptions {
        min_document_frequency: 0.5,
        max_bytes: 32,
        ..ComplementOptions::default()
    };
    let report = drive(catalog.prepare_complements(
        vec![d(1), d(2), d(3), d(5)],
        [("content".into(), "the".into())],
        options(),
    ))
    .unwrap();
    assert_eq!(report.terms_built, 1);
    assert_eq!(report.retained_bytes, 20);
    for (script, expected) in [
        (
            r#"load(CONTENT,"all",NONE).and_not(load(CONTENT,"the",NONE))"#,
            vec![d(5)],
        ),
        (
            r#"load(CONTENT,"all",NONE).and_not(load(CONTENT,"the",NONE)).limit(1)"#,
            vec![d(5)],
        ),
        (
            r#"load(CONTENT,"all",NONE).limit(4)"#,
            vec![d(1), d(2), d(3), d(5)],
        ),
        (
            r#"load(CONTENT,"all",NONE).and_not(load(CONTENT,"the",NONE)) | load(CONTENT,"all",NONE)"#,
            vec![d(1), d(2), d(3), d(5)],
        ),
    ] {
        let bound = plan(&evaluate(script).unwrap(), &catalog).unwrap();
        assert_eq!(collect(execute(&bound)), expected);
        for (id, node) in bound.nodes().iter().enumerate() {
            match node.operation {
                PlanOperation::And { lhs, rhs, .. }
                | PlanOperation::Or { lhs, rhs }
                | PlanOperation::AndNot { lhs, rhs } => assert!(lhs < id && rhs < id),
                PlanOperation::Limit { input, .. } => assert!(input < id),
                _ => {}
            }
        }
    }
    let bound = plan(
        &evaluate(r#"load(CONTENT,"all",NONE).and_not(load(CONTENT,"the",NONE))"#).unwrap(),
        &catalog,
    )
    .unwrap();
    assert!(bound.explain().contains("[complement]"));
    drop(bound);
    // Failed replacement is transactional: the old snapshot is still valid.
    assert!(drive(catalog.prepare_complements(vec![d(2), d(1)], [], options())).is_err());
    assert_eq!(catalog.complement_report().unwrap().retained_bytes, 20);
    catalog.insert("content", &index);
    assert!(catalog.complement_report().is_none());
    // Newly live document 6 must appear after explicit snapshot preparation.
    drive(catalog.prepare_complements(
        vec![d(1), d(2), d(3), d(5), d(6)],
        [("content".into(), "the".into())],
        options(),
    ))
    .unwrap();
    let bound = plan(
        &evaluate(r#"load(CONTENT,"all",NONE).and_not(load(CONTENT,"the",NONE))"#).unwrap(),
        &catalog,
    )
    .unwrap();
    assert_eq!(collect(execute(&bound)), vec![d(5), d(6)]);
    drop(bound);
    // Universe fills the byte cap: no unbounded complement allocation.
    let report = drive(catalog.prepare_complements(
        vec![d(1), d(2), d(3), d(5)],
        [("content".into(), "the".into())],
        ComplementOptions {
            max_bytes: 16,
            ..options()
        },
    ))
    .unwrap();
    assert_eq!(report.terms_built, 0);
    assert_eq!(report.terms_skipped, 1);
    assert_eq!(report.retained_bytes, 16);
}

#[test]
fn exhaustion_remains_permanent_when_work_allowance_is_spent() {
    use engine::query::{budget::ExecutionOptions, execute::execute_with_options};
    let stats = Rc::new(Stats::default());
    let index = index(&[], &stats, false, false);
    let mut catalog = Catalog::new();
    catalog.insert("content", &index);
    let bound = plan(&evaluate("empty()").unwrap(), &catalog).unwrap();
    let mut executor = execute_with_options(
        &bound,
        ExecutionOptions {
            max_work: 1,
            ..ExecutionOptions::default()
        },
    );
    assert_eq!(drive(executor.next()).unwrap(), None);
    assert_eq!(drive(executor.next()).unwrap(), None);
}

#[test]
fn shared_complements_require_the_same_immutable_snapshot() {
    use engine::query::complement::{ComplementOptions, SnapshotId};
    let stats = Rc::new(Stats::default());
    let source = index(
        &[("a", &[d(1), d(2)]), ("b", &[d(1)])],
        &stats,
        false,
        false,
    );
    let snapshot = SnapshotId::new();
    let mut startup = Catalog::for_snapshot(snapshot);
    startup.insert("content", &source);
    drive(startup.prepare_complements(
        vec![d(1), d(2)],
        [("content".into(), "b".into())],
        ComplementOptions {
            min_document_frequency: 0.5,
            ..Default::default()
        },
    ))
    .unwrap();
    let prepared = startup.prepared_complements().unwrap();
    drop(startup);
    let mut query = Catalog::for_snapshot(snapshot);
    query.insert("content", &source);
    query.use_prepared_complements(&prepared).unwrap();
    let bound = plan(
        &evaluate(r#"load(CONTENT,"a",NONE).and_not(load(CONTENT,"b",NONE))"#).unwrap(),
        &query,
    )
    .unwrap();
    assert_eq!(collect(execute(&bound)), vec![d(2)]);
    drop(bound);
    query.insert("content", &source);
    assert!(query.use_prepared_complements(&prepared).is_err());
    let mut different = Catalog::new();
    different.insert("content", &source);
    assert!(different.use_prepared_complements(&prepared).is_err());
}
