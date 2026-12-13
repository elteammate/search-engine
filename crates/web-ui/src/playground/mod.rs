//! A bounded request queue feeding one thread-local Monoio query worker.
pub mod auxiliary;
pub mod disk;
pub mod documents;
use documents::Documents;
pub mod sessions;
use engine::{
    Document,
    core::DocId,
    index::{
        block::PostingBlockHandle,
        cursor::{BlockCursor, Cursor},
        dyn_source::DynPostingSource,
        ii::{InvertedIndex, PostingList, PostingSource},
    },
    query::{
        execute::execute_traced,
        language::evaluate_traced,
        plan::{Catalog, plan_traced},
        trace::PlanSnapshot,
    },
    tracing::{RecordingLevel, RecordingTracer},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, BufRead, BufReader},
    path::Path,
    pin::Pin,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

#[derive(Clone, Deserialize)]
pub struct RunRequest {
    pub script: String,
    pub level: RecordingLevel,
    #[serde(default = "default_limit")]
    pub result_limit: usize,
    #[serde(default = "default_batch")]
    pub batch_size: usize,
}
fn default_limit() -> usize {
    100_000
}
fn default_batch() -> usize {
    32
}
impl RunRequest {
    pub fn validate(&self) -> Result<(), String> {
        if self.script.len() > 256 * 1024 {
            return Err("Script exceeds 256 KiB".into());
        }
        if !(1..=1_000_000).contains(&self.result_limit) {
            return Err("Result cap must be between 1 and 1000000".into());
        }
        if !(1..=4096).contains(&self.batch_size) {
            return Err("Batch size must be between 1 and 4096".into());
        }
        Ok(())
    }
}
#[derive(Default, Serialize)]
pub struct Timings {
    pub queue_ms: f64,
    pub build_ms: f64,
    pub plan_ms: f64,
    pub execute_ms: f64,
    pub total_ms: f64,
}
#[derive(Serialize)]
pub struct RunError {
    pub stage: String,
    pub message: String,
}
#[derive(Serialize)]
pub struct RunResponse {
    pub results: Vec<DocId>,
    pub plan: Option<PlanSnapshot>,
    pub plan_text: String,
    pub timings: Timings,
    pub error: Option<RunError>,
    pub truncated: bool,
    pub trace_complete: bool,
    pub replayable: bool,
    // Keep the download lossless even when DocIds exceed JavaScript's 2^53.
    pub trace_json: String,
}
#[derive(Clone, Serialize)]
pub struct FieldInfo {
    pub name: String,
    pub terms: usize,
}
#[derive(Clone, Serialize)]
pub struct Info {
    pub wiki: String,
    pub documents: usize,
    pub fields: Vec<FieldInfo>,
    pub storage: &'static str,
    pub worker: &'static str,
    pub auxiliary: auxiliary::AuxiliaryInfo,
}
struct Job {
    request: RunRequest,
    queued: Instant,
    reply: oneshot::Sender<RunResponse>,
}
#[derive(Clone)]
pub struct QueryService {
    sender: mpsc::SyncSender<Job>,
    pub info: Info,
    pub documents: Arc<Documents>,
}
impl QueryService {
    pub fn start(path: impl AsRef<Path>, auxiliary: auxiliary::AuxConfig) -> io::Result<Self> {
        let path = path.as_ref().to_owned();
        let (sender, requests) = mpsc::sync_channel::<Job>(8);
        let (ready, initialized) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("query-worker".into())
            .spawn(move || {
                let setup = (|| {
                    let mut runtime =
                        monoio::RuntimeBuilder::<monoio::FusionDriver>::new().build()?;
                    let mut corpus = if path.is_dir() {
                        runtime.block_on(disk::open(&path))?
                    } else {
                        Corpus::load(&path)?
                    };
                    runtime.block_on(corpus.prepare_auxiliary(&auxiliary))?;
                    Ok::<_, io::Error>((corpus, runtime))
                })();
                let (corpus, mut runtime) = match setup {
                    Ok(pair) => pair,
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                let _ = ready.send(Ok((corpus.info.clone(), corpus.documents.clone())));
                while let Ok(job) = requests.recv() {
                    if job.reply.is_closed() {
                        continue;
                    }
                    let result = runtime.block_on(corpus.run(job.request, job.queued.elapsed()));
                    let _ = job.reply.send(result);
                }
            })?;
        let (info, documents) = initialized
            .recv()
            .map_err(|_| io::Error::other("query worker failed to initialize"))??;
        Ok(Self {
            sender,
            info,
            documents,
        })
    }
    pub fn submit(
        &self,
        request: RunRequest,
    ) -> Result<oneshot::Receiver<RunResponse>, &'static str> {
        let (reply, response) = oneshot::channel();
        self.sender
            .try_send(Job {
                request,
                queued: Instant::now(),
                reply,
            })
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => "Query worker is busy; try again shortly",
                mpsc::TrySendError::Disconnected(_) => "Query worker is unavailable",
            })?;
        Ok(response)
    }
}
struct MemoryList(Arc<[DocId]>);
impl DynPostingSource for MemoryList {
    type D = DocId;
    fn cursor(&self) -> Pin<Box<dyn Cursor<D = DocId> + '_>> {
        Box::pin(BlockCursor::new(PostingBlockHandle::into_iter(
            self.0.clone(),
        )))
    }
    fn num_docs(&self) -> u64 {
        self.0.len() as u64
    }
    fn num_blocks(&self) -> u64 {
        u64::from(!self.0.is_empty())
    }
}
enum FieldIndex {
    Memory(InvertedIndex<'static, engine::Term>),
    Disk(Vec<engine::index::loader::BoundShard>),
}
impl FieldIndex {
    fn resolve(
        &self,
        query: &engine::query::QueryDag,
        field_name: &str,
    ) -> io::Result<InvertedIndex<'static, engine::Term>> {
        let mut index = InvertedIndex::default();
        if let Self::Disk(shards) = self {
            for node in query.nodes() {
                if let engine::query::Node::Load { field, term, .. } = node {
                    if field.as_str() != field_name || index.get(term.as_str()).is_some() {
                        continue;
                    }
                    for shard in shards {
                        if let Some(posting) = shard.get(term)? {
                            if index.insert(posting).is_some() {
                                return Err(io::Error::other("duplicate term across shards"));
                            }
                        }
                    }
                }
            }
        }
        Ok(index)
    }
    fn index<'a>(
        &'a self,
        resolved: &'a InvertedIndex<'static, engine::Term>,
    ) -> &'a InvertedIndex<'static, engine::Term> {
        match self {
            Self::Memory(index) => index,
            Self::Disk(_) => resolved,
        }
    }
}
pub(super) struct Corpus {
    documents: Arc<Documents>,
    title: FieldIndex,
    content: FieldIndex,
    info: Info,
    snapshot: engine::query::complement::SnapshotId,
    auxiliary: Option<engine::query::complement::PreparedComplements>,
}
impl Corpus {
    fn load(path: &Path) -> io::Result<Self> {
        let docs = BufReader::new(File::open(path)?)
            .lines()
            .filter_map(|line| match line {
                Ok(line) if line.trim().is_empty() => None,
                result => Some(result.and_then(|line| {
                    serde_json::from_str::<Document>(&line).map_err(io::Error::other)
                })),
            })
            .collect::<io::Result<Vec<_>>>()?;
        Self::build(docs)
    }
    fn build(docs: Vec<Document>) -> io::Result<Self> {
        let mut documents = HashMap::new();
        let mut titles = HashMap::<engine::Term, Vec<DocId>>::new();
        let mut contents = HashMap::<engine::Term, Vec<DocId>>::new();
        for doc in docs {
            let id = DocId::new(
                u32::try_from(doc.id)
                    .map_err(|_| io::Error::other("document ID exceeds 32 bits"))?,
            )
            .ok_or_else(|| io::Error::other("zero document ID"))?;
            if documents.contains_key(&id) {
                return Err(io::Error::other(format!(
                    "duplicate document ID {}",
                    doc.id
                )));
            }
            for (text, postings) in [(&doc.title, &mut titles), (&doc.text, &mut contents)] {
                let tokens: HashSet<_> = engine::tokenizer::tokenize(text).collect();
                for term in tokens {
                    postings.entry(term).or_default().push(id);
                }
            }
            documents.insert(id, doc);
        }
        let info = Info {
            wiki: if documents
                .values()
                .next()
                .is_some_and(|d| d.url.starts_with("https://en.wikipedia.org/"))
            {
                "enwiki".into()
            } else {
                "simplewiki".into()
            },
            documents: documents.len(),
            fields: vec![
                FieldInfo {
                    name: "title".into(),
                    terms: titles.len(),
                },
                FieldInfo {
                    name: "content".into(),
                    terms: contents.len(),
                },
            ],
            storage: "RAM postings · JSONL corpus",
            worker: "query-worker",
            auxiliary: Default::default(),
        };
        fn index(
            postings: HashMap<engine::Term, Vec<DocId>>,
        ) -> InvertedIndex<'static, engine::Term> {
            let mut index = InvertedIndex::default();
            for (term, mut ids) in postings {
                ids.sort_unstable();
                index.insert(PostingList::new(
                    term.into(),
                    PostingSource::DocId(Box::new(MemoryList(ids.into()))),
                ));
            }
            index
        }
        Ok(Self {
            documents: Arc::new(Documents::Memory(documents)),
            title: FieldIndex::Memory(index(titles)),
            content: FieldIndex::Memory(index(contents)),
            info,
            snapshot: Default::default(),
            auxiliary: None,
        })
    }
    async fn run(&self, request: RunRequest, queued: Duration) -> RunResponse {
        let started = Instant::now();
        let trace = RecordingTracer::with_options(request.level, 300_000);
        let mut response = RunResponse {
            results: vec![],
            plan: None,
            plan_text: String::new(),
            timings: Timings {
                queue_ms: queued.as_secs_f64() * 1000.0,
                ..Timings::default()
            },
            error: None,
            truncated: false,
            trace_complete: false,
            replayable: false,
            trace_json: String::new(),
        };
        let result = async {
            let mark = Instant::now();
            let query = evaluate_traced(&request.script, &trace);
            response.timings.build_ms = mark.elapsed().as_secs_f64() * 1000.0;
            let query = query.map_err(|error| RunError {
                stage: "language".into(),
                message: error.to_string(),
            })?;
            let mark = Instant::now();
            let resolve_error = |error: io::Error| RunError {
                stage: "planner".into(),
                message: error.to_string(),
            };
            let title = self.title.resolve(&query, "title").map_err(resolve_error)?;
            let content = self
                .content
                .resolve(&query, "content")
                .map_err(resolve_error)?;
            let mut catalog = Catalog::for_snapshot(self.snapshot);
            catalog.insert("title", self.title.index(&title));
            catalog.insert("content", self.content.index(&content));
            if let Some(auxiliary) = &self.auxiliary {
                catalog
                    .use_prepared_complements(auxiliary)
                    .map_err(resolve_error)?;
            }
            let plan = plan_traced(&query, &catalog, &trace);
            response.timings.plan_ms = mark.elapsed().as_secs_f64() * 1000.0;
            let plan = plan.map_err(|error| RunError {
                stage: "planner".into(),
                message: error.to_string(),
            })?;
            response.plan = Some(PlanSnapshot::from_plan(&plan));
            response.plan_text = plan.explain();
            let mark = Instant::now();
            let result = async {
                let mut executor = execute_traced(&plan, &trace);
                let mut ids = Vec::new();
                let mut batch = vec![None; request.batch_size];
                loop {
                    if mark.elapsed() > Duration::from_secs(30) {
                        return Err(RunError {
                            stage: "executor".into(),
                            message: "Execution exceeded the 30 second budget".into(),
                        });
                    }
                    let room = batch.len().min(request.result_limit + 1 - ids.len());
                    let n = executor
                        .next_batch(&mut batch[..room])
                        .await
                        .map_err(|error| RunError {
                            stage: "executor".into(),
                            message: error.to_string(),
                        })?;
                    if n == 0 {
                        break;
                    }
                    ids.extend(batch[..n].iter().map(|id| id.unwrap()));
                    if ids.len() > request.result_limit {
                        response.truncated = true;
                        break;
                    }
                }
                ids.truncate(request.result_limit);
                response.results = ids;
                Ok::<_, RunError>(())
            }
            .await;
            response.timings.execute_ms = mark.elapsed().as_secs_f64() * 1000.0;
            result
        }
        .await;
        response.error = result.err();
        let recording = trace.finish();
        response.trace_complete = recording.is_complete();
        response.replayable = recording.is_replayable();
        response.trace_json =
            serde_json::to_string(&recording).expect("recording contains JSON values");
        response.timings.total_ms = started.elapsed().as_secs_f64() * 1000.0;
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn corpus() -> Corpus {
        let docs = [
            (u32::MAX, "Rust", "search systems"),
            (2, "Search", "rust search"),
            (1, "Rust guide", "systems"),
        ]
        .into_iter()
        .map(|(id, title, text)| Document {
            id,
            title: title.into(),
            text: text.into(),
            url: "https://example.com".into(),
            metadata: Default::default(),
        })
        .collect();
        Corpus::build(docs).unwrap()
    }
    #[test]
    fn all_levels_run_same_query_and_report_cap_errors_and_lossless_ids() {
        let mut runtime = monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
            .build()
            .unwrap();
        runtime.block_on(async {
            let corpus = corpus();
            for level in [
                RecordingLevel::Profile,
                RecordingLevel::Trace,
                RecordingLevel::Full,
            ] {
                let request = RunRequest {
                    script: "load(TITLE, \"rust\", NONE) | load(CONTENT, \"rust\", NONE)".into(),
                    level,
                    result_limit: 10,
                    batch_size: 2,
                };
                let result = corpus.run(request.clone(), Duration::ZERO).await;
                assert!(result.error.is_none());
                assert!(result.trace_complete);
                assert!(!result.truncated);
                assert_eq!(result.replayable, level == RecordingLevel::Full);
                assert_eq!(
                    result.results,
                    [1, 2, u32::MAX].map(|id| engine::core::DocId::new(id).unwrap())
                );
                let recording: engine::tracing::Recording =
                    serde_json::from_str(&result.trace_json).unwrap();
                assert_eq!(recording.level, level);
                assert!(recording.records.iter().all(|r| !r.thread_id.is_empty()));
                let capped = corpus
                    .run(
                        RunRequest {
                            result_limit: 1,
                            ..request.clone()
                        },
                        Duration::ZERO,
                    )
                    .await;
                assert!(capped.truncated);
                assert_eq!(capped.results.len(), 1);
                let bad = corpus
                    .run(
                        RunRequest {
                            script: "load(TITLE, \"rust\", POSITIONS)".into(),
                            ..request
                        },
                        Duration::ZERO,
                    )
                    .await;
                assert_eq!(bad.error.unwrap().stage, "planner");
            }
        });
    }
    #[test]
    fn executes_more_than_one_hundred_thousand_documents() {
        let docs = (1..=100_005)
            .map(|id| Document {
                id,
                title: "common".into(),
                text: String::new(),
                url: String::new(),
                metadata: Default::default(),
            })
            .collect();
        let mut corpus = Corpus::build(docs).unwrap();
        let documents = corpus.documents.clone();
        // Execution must not consult the UI document store at all.
        corpus.documents = Arc::new(Documents::Memory(HashMap::new()));
        let mut runtime = monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
            .build()
            .unwrap();
        let request = RunRequest {
            script: "load(TITLE, \"common\", NONE)".into(),
            level: RecordingLevel::Profile,
            result_limit: 1_000_000,
            batch_size: 4096,
        };
        request.validate().unwrap();
        let result = runtime.block_on(corpus.run(request, Duration::ZERO));
        assert!(result.error.is_none());
        assert!(!result.truncated);
        assert_eq!(result.results.len(), 100_005);
        assert_eq!(result.results.last().unwrap().get(), 100005);
        let session = sessions::Session::new(result).unwrap();
        let summary = session.summary("large-test");
        assert!(serde_json::to_vec(&summary).unwrap().len() < 4096);
        let page = session
            .results_page(
                &documents,
                &sessions::PageRequest {
                    page: 2000,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(page["items"].as_array().unwrap().len(), 5);
        assert_eq!(page["items"][4]["id"], "100005");
    }

    #[test]
    fn validates_limits() {
        for (result_limit, batch_size) in [(0, 1), (1_000_001, 1), (1, 0), (1, 4097)] {
            assert!(
                RunRequest {
                    script: "empty()".into(),
                    level: RecordingLevel::Profile,
                    result_limit,
                    batch_size
                }
                .validate()
                .is_err()
            );
        }
    }
}
