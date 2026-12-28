//! Rhai runs only while building a query; no script is invoked per document.

use super::limits::*;
use super::{PostingProperties, Query, QueryDag, QueryDraft};
use crate::tracing::{NoopTracer, Tracer};

#[derive(Clone)]
struct Exclusion(Query);

use rhai::{Engine, EvalAltResult, INT, ImmutableString, Scope};

/// Evaluate a script whose final value must be a query. Constants TITLE and
/// CONTENT name catalog fields; NONE, FREQUENCY and POSITIONS are bit masks.
/// `load` analyzes one Unicode word; `&`/`|` compose queries and `and_not` excludes.
/// `.limit(n)` caps output. `a & !b` and `a - b` also express difference.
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
    if script.len() > MAX_SCRIPT_BYTES {
        return Err(format!("query script exceeds {MAX_SCRIPT_BYTES} bytes").into());
    }

    let draft = QueryDraft::new();
    let mut engine = Engine::new();
    engine.set_max_operations(MAX_SCRIPT_OPERATIONS);
    engine.set_max_expr_depths(MAX_EXPRESSION_DEPTH, MAX_EXPRESSION_DEPTH);
    engine.set_max_call_levels(MAX_CALL_DEPTH);
    engine.set_max_string_size(MAX_STRING_BYTES);
    engine.set_max_array_size(MAX_ARRAY_ITEMS);
    engine.set_max_map_size(MAX_MAP_ITEMS);
    engine.set_max_variables(MAX_VARIABLES);
    engine.set_max_functions(MAX_FUNCTIONS);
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

    // An exclusion is not executable on its own: no implicit all-documents scan.
    engine.register_type_with_name::<Exclusion>("Exclusion");
    engine.register_fn("!", |query: Query| Exclusion(query));
    engine.register_fn("!", |query: Exclusion| query.0);
    engine.register_fn(
        "&",
        |lhs: Query, rhs: Exclusion| -> Result<Query, Box<EvalAltResult>> {
            lhs.and_not(&rhs.0).map_err(|e| e.to_string().into())
        },
    );
    engine.register_fn(
        "&",
        |lhs: Exclusion, rhs: Query| -> Result<Query, Box<EvalAltResult>> {
            rhs.and_not(&lhs.0).map_err(|e| e.to_string().into())
        },
    );
    engine.register_fn(
        "and_not",
        |lhs: &mut Query, rhs: Query| -> Result<Query, Box<EvalAltResult>> {
            lhs.and_not(&rhs).map_err(|e| e.to_string().into())
        },
    );
    engine.register_fn(
        "-",
        |lhs: Query, rhs: Query| -> Result<Query, Box<EvalAltResult>> {
            lhs.and_not(&rhs).map_err(|e| e.to_string().into())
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
