//! Bounded Boolean execution. The caller owns the tracer and its lifetime.

use super::Corpus;
use crate::{
    core::DocId,
    query::{
        execute::execute_traced,
        language::evaluate_traced,
        limits::MAX_SCRIPT_BYTES,
        plan::{Catalog, Plan, plan_traced},
        trace::PlanSnapshot,
    },
    tracing::Tracer,
};
use serde::Serialize;
use std::time::{Duration, Instant};

/// Validated before submission, including by callers without a request queue.
#[derive(Clone, Debug)]
pub struct QueryRequest {
    script: String,
    result_limit: usize,
    batch_size: usize,
}

impl QueryRequest {
    pub fn new(
        script: impl Into<String>,
        result_limit: usize,
        batch_size: usize,
    ) -> Result<Self, &'static str> {
        let script = script.into();
        if script.len() > MAX_SCRIPT_BYTES {
            return Err("Script exceeds 256 KiB");
        }
        if !(1..=1_000_000).contains(&result_limit) {
            return Err("Result cap must be between 1 and 1000000");
        }
        if !(1..=4096).contains(&batch_size) {
            return Err("Batch size must be between 1 and 4096");
        }
        Ok(Self {
            script,
            result_limit,
            batch_size,
        })
    }
}

#[derive(Debug, Default)]
pub struct QueryTimings {
    pub build: Duration,
    pub plan: Duration,
    pub execute: Duration,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum QueryStage {
    Language,
    Planner,
    Executor,
}

#[derive(Debug, Serialize)]
pub struct QueryError {
    pub stage: QueryStage,
    pub message: String,
}

/// A failed run keeps the timings and any completed plan, but never partial hits.
#[must_use = "check the query error before consuming results"]
#[derive(Debug, Default)]
pub struct QueryResult {
    pub results: Vec<DocId>,
    pub plan: Option<PlanSnapshot>,
    pub plan_text: String,
    pub timings: QueryTimings,
    pub error: Option<QueryError>,
    /// An extra match existed beyond the request cap, after any script limit.
    pub truncated: bool,
}

impl Corpus {
    /// Execute against this snapshot without reading article rows. Use
    /// [`crate::tracing::NoopTracer`] when a recording is unnecessary.
    pub async fn run<T: Tracer + 'static>(&self, request: &QueryRequest, trace: &T) -> QueryResult {
        let mut output = QueryResult::default();
        output.error = self.run_inner(request, trace, &mut output).await.err();
        output
    }

    async fn run_inner<T: Tracer + 'static>(
        &self,
        request: &QueryRequest,
        trace: &T,
        output: &mut QueryResult,
    ) -> Result<(), QueryError> {
        let mark = Instant::now();
        let query = evaluate_traced(&request.script, trace);
        output.timings.build = mark.elapsed();
        let query = query.map_err(|error| QueryError {
            stage: QueryStage::Language,
            message: error.to_string(),
        })?;

        let mark = Instant::now();
        let resolve_error = |error: std::io::Error| QueryError {
            stage: QueryStage::Planner,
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
        let plan = plan_traced(&query, &catalog, trace);
        output.timings.plan = mark.elapsed();
        let plan = plan.map_err(|error| QueryError {
            stage: QueryStage::Planner,
            message: error.to_string(),
        })?;
        output.plan = Some(PlanSnapshot::from_plan(&plan));
        output.plan_text = plan.explain();

        let mark = Instant::now();
        let result = collect(&plan, request, trace, mark).await;
        output.timings.execute = mark.elapsed();
        let mut ids = result.map_err(|error| QueryError {
            stage: QueryStage::Executor,
            message: error.to_string(),
        })?;
        output.truncated = ids.len() > request.result_limit;
        ids.truncate(request.result_limit);
        output.results = ids;
        Ok(())
    }
}

async fn collect<T: Tracer + 'static>(
    plan: &Plan<'_>,
    request: &QueryRequest,
    trace: &T,
    started: Instant,
) -> std::io::Result<Vec<DocId>> {
    let mut executor = execute_traced(plan, trace);
    let mut ids = Vec::new();
    let mut batch = vec![None; request.batch_size];
    // Read at most one extra ID to distinguish an exact fit from truncation.
    while ids.len() <= request.result_limit {
        if started.elapsed() > Duration::from_secs(30) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "Execution exceeded the 30 second budget",
            ));
        }
        let room = batch.len().min(request.result_limit + 1 - ids.len());
        let n = executor.next_batch(&mut batch[..room]).await?;
        if n == 0 {
            break;
        }
        ids.extend(batch[..n].iter().map(|id| id.unwrap()));
    }
    Ok(ids)
}
