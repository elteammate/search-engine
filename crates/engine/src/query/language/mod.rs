//! Rhai runs only while building a query; no script is invoked per document.

use super::{PostingProperties, Query, QueryDag, QueryDraft};
use crate::tracing::{NoopTracer, Tracer};
use rhai::{Engine, EvalAltResult, INT, ImmutableString, Scope};

/// Evaluate a script whose final value must be a query. Constants TITLE and
/// CONTENT name catalog fields; NONE, FREQUENCY and POSITIONS are bit masks.
/// `load` takes exact terms, `&`/`|` compose queries, and `.limit(n)` caps output.
/// Imports are disabled and evaluation has bounded operation/size/depth limits.
pub fn evaluate(script: &str) -> Result<QueryDag, Box<EvalAltResult>> {
    evaluate_traced(script, &NoopTracer)
}

/// Include the original script and build outcome in a query recording.
pub fn evaluate_traced<T: Tracer>(
    script: &str,
    tracer: &T,
) -> Result<QueryDag, Box<EvalAltResult>> {
    let trace = tracer.span("language");
    trace.record(|| serde_json::json!({"event": "script_started", "script": script, "trace_version": super::trace::TRACE_VERSION}));
    let result = evaluate_inner(script);
    match &result {
        Ok(query) => {
            trace.record(|| serde_json::json!({"event": "script_finished", "query": query}))
        }
        Err(error) => trace
            .record(|| serde_json::json!({"event": "script_failed", "message": error.to_string()})),
    }
    result
}

fn evaluate_inner(script: &str) -> Result<QueryDag, Box<EvalAltResult>> {
    if script.len() > 256 * 1024 {
        return Err("query script exceeds 256 KiB".into());
    }
    let draft = QueryDraft::new();
    let mut engine = Engine::new();
    engine.set_max_operations(100_000);
    engine.set_max_expr_depths(64, 64);
    engine.set_max_call_levels(32);
    engine.set_max_string_size(64 * 1024);
    engine.set_max_array_size(4096);
    engine.set_max_map_size(1024);
    engine.set_max_variables(1024);
    engine.set_max_functions(128);
    engine.register_type_with_name::<Query>("Query");
    let loads = draft.clone();
    engine.register_fn(
        "load",
        move |field: ImmutableString,
              term: ImmutableString,
              properties: INT|
              -> Result<Query, Box<EvalAltResult>> {
            let bits =
                u64::try_from(properties).map_err(|_| "property mask must be nonnegative")?;
            loads
                .load(
                    field.to_string(),
                    term.to_string(),
                    PostingProperties::from_bits(bits),
                )
                .map_err(|e| e.to_string().into())
        },
    );
    engine.register_fn("empty", move || -> Result<Query, Box<EvalAltResult>> {
        draft.empty().map_err(|e| e.to_string().into())
    });
    engine.register_fn(
        "&",
        |lhs: Query, rhs: Query| -> Result<Query, Box<EvalAltResult>> {
            lhs.and(&rhs).map_err(|e| e.to_string().into())
        },
    );
    engine.register_fn(
        "|",
        |lhs: Query, rhs: Query| -> Result<Query, Box<EvalAltResult>> {
            lhs.or(&rhs).map_err(|e| e.to_string().into())
        },
    );
    engine.register_fn(
        "limit",
        |query: &mut Query, count: INT| -> Result<Query, Box<EvalAltResult>> {
            let count = usize::try_from(count).map_err(|_| "limit must be a nonnegative usize")?;
            query.limit(count).map_err(|e| e.to_string().into())
        },
    );
    let mut scope = Scope::new();
    scope.push_constant("TITLE", "title");
    scope.push_constant("CONTENT", "content");
    scope.push_constant("NONE", PostingProperties::NONE.bits() as INT);
    scope.push_constant("FREQUENCY", PostingProperties::FREQUENCY.bits() as INT);
    scope.push_constant("POSITIONS", PostingProperties::POSITIONS.bits() as INT);
    let query = engine.eval_with_scope::<Query>(&mut scope, script)?;
    Ok(query.finish())
}
