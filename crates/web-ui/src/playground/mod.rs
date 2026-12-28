//! A bounded request queue feeding one thread-local Monoio query worker.
pub mod auxiliary;
pub mod sessions;

use engine::{
    corpus::{AuxConfig, AuxiliaryInfo, Corpus, Documents, QueryRequest, QueryResult},
    tracing::{Recording, RecordingLevel, RecordingTracer},
};
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::Path,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

#[derive(Deserialize)]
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

pub struct RunResponse {
    query: QueryResult,
    queued: Duration,
    elapsed: Duration,
    recording: Recording,
    // Preserve the original recording for lossless download.
    trace_json: String,
}

async fn run(
    corpus: &Corpus,
    request: &QueryRequest,
    level: RecordingLevel,
    queued: Duration,
) -> RunResponse {
    let started = Instant::now();
    let trace = RecordingTracer::with_options(level, 300_000);
    let query = corpus.run(request, &trace).await;
    let recording = trace.finish();
    RunResponse {
        query,
        queued,
        trace_json: serde_json::to_string(&recording).expect("recording contains JSON values"),
        recording,
        elapsed: started.elapsed(),
    }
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
    pub auxiliary: AuxiliaryInfo,
}

impl Info {
    fn from_corpus(corpus: &Corpus) -> Self {
        let info = corpus.info();
        Self {
            wiki: info.wiki.clone(),
            documents: info.documents,
            fields: vec![
                FieldInfo {
                    name: "title".into(),
                    terms: info.title_terms,
                },
                FieldInfo {
                    name: "content".into(),
                    terms: info.content_terms,
                },
            ],
            storage: if corpus.documents().classic_index().is_some() {
                "RAM postings · JSONL corpus"
            } else {
                "SIMD compressed disk postings · RAM S+ skips"
            },
            worker: "query-worker",
            auxiliary: info.auxiliary.clone(),
        }
    }
}

struct Job {
    request: QueryRequest,
    level: RecordingLevel,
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
    pub fn start(path: impl AsRef<Path>, auxiliary: AuxConfig) -> io::Result<Self> {
        let path = path.as_ref().to_owned();
        let (sender, requests) = mpsc::sync_channel::<Job>(8);
        let (ready, initialized) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("query-worker".into())
            .spawn(move || {
                let setup = (|| {
                    let mut runtime =
                        monoio::RuntimeBuilder::<monoio::FusionDriver>::new().build()?;
                    let corpus = runtime.block_on(Corpus::open(path, &auxiliary))?;
                    Ok::<_, io::Error>((runtime, corpus))
                })();
                let (mut runtime, corpus) = match setup {
                    Ok(pair) => pair,
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };

                let _ = ready.send(Ok((Info::from_corpus(&corpus), corpus.documents())));

                while let Ok(job) = requests.recv() {
                    if job.reply.is_closed() {
                        continue;
                    }

                    let result = runtime.block_on(run(
                        &corpus,
                        &job.request,
                        job.level,
                        job.queued.elapsed(),
                    ));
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
        request: QueryRequest,
        level: RecordingLevel,
    ) -> Result<oneshot::Receiver<RunResponse>, &'static str> {
        let (reply, response) = oneshot::channel();
        self.sender
            .try_send(Job {
                request,
                level,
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

#[cfg(test)]
mod tests {
    use super::*;
    use engine::{Document, Index, corpus::QueryStage};
    fn corpus() -> Corpus {
        let mut index = Index::default();
        for (id, title, text) in [
            (u32::MAX, "Rust", "search systems"),
            (2, "Search", "rust search"),
            (1, "Rust guide", "systems"),
        ] {
            index.insert(Document {
                id,
                title: title.into(),
                text: text.into(),
                url: "https://example.com".into(),
                metadata: Default::default(),
            });
        }
        Corpus::from_index(index).unwrap()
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
                let script = r#"load(TITLE, "rust", NONE) | load(CONTENT, "rust", NONE)"#;
                let request = QueryRequest::new(script, 10, 2).unwrap();
                let result = run(&corpus, &request, level, Duration::ZERO).await;
                assert!(result.query.error.is_none());
                assert!(result.recording.is_complete());
                assert!(!result.query.truncated);
                assert_eq!(
                    result.recording.is_replayable(),
                    level == RecordingLevel::Full
                );
                assert_eq!(
                    result.query.results,
                    [1, 2, u32::MAX].map(|id| engine::core::DocId::new(id).unwrap())
                );
                let recording: engine::tracing::Recording =
                    serde_json::from_str(&result.trace_json).unwrap();
                assert_eq!(recording.level, level);
                assert!(recording.records.iter().all(|r| !r.thread_id.is_empty()));
                let capped = QueryRequest::new(script, 1, 2).unwrap();
                let result = run(&corpus, &capped, level, Duration::ZERO).await;
                assert!(result.query.truncated);
                assert_eq!(result.query.results.len(), 1);
                let bad = QueryRequest::new(r#"load(TITLE, "rust", POSITIONS)"#, 10, 2).unwrap();
                let result = run(&corpus, &bad, level, Duration::ZERO).await;
                assert_eq!(result.query.error.unwrap().stage, QueryStage::Planner);
            }
        });
    }

    #[test]
    fn executes_more_than_one_hundred_thousand_documents() {
        let mut index = Index::default();
        for id in 1..=100_005 {
            index.insert(Document {
                id,
                title: "common".into(),
                text: String::new(),
                url: String::new(),
                metadata: Default::default(),
            });
        }

        let corpus = Corpus::from_index(index).unwrap();
        let documents = corpus.documents();
        let mut runtime = monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
            .build()
            .unwrap();
        let request = QueryRequest::new(r#"load(TITLE, "common", NONE)"#, 1_000_000, 4096).unwrap();
        let result = runtime.block_on(run(
            &corpus,
            &request,
            RecordingLevel::Profile,
            Duration::ZERO,
        ));
        assert!(result.query.error.is_none());
        assert!(!result.query.truncated);
        assert_eq!(result.query.results.len(), 100_005);
        assert_eq!(result.query.results.last().unwrap().get(), 100005);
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
}
