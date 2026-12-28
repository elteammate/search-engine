//! Loopback-only article search. One shared engine and one memory-bounded
//! blocking worker, regardless of how many wikis appear in a response.
use super::{ApiError, api_error};
use axum::{
    Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::Response,
    routing::get,
};
use engine::article::{
    ArticleIndex, ArticleModel, InspectedSearch, SearchRequest, SearchResult, SessionModel,
};
use serde_json::json;
use std::{
    fs::File,
    io::{self, Read},
    path::Path as FilePath,
    sync::Arc,
};
use tokio::sync::Semaphore;

#[derive(Clone)]
struct App {
    index: Arc<ArticleIndex>,
    model: Option<Arc<ArticleModel>>,
    session: Option<Arc<SessionModel>>,
    slot: Arc<Semaphore>,
}

fn error(e: io::Error) -> ApiError {
    match e.kind() {
        io::ErrorKind::InvalidInput => api_error(StatusCode::BAD_REQUEST, &e.to_string()),
        io::ErrorKind::NotFound => api_error(StatusCode::NOT_FOUND, "Unknown article"),
        _ => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Unable to read article snapshot",
        ),
    }
}

async fn search(
    State(app): State<App>,
    body: Result<Json<SearchRequest>, JsonRejection>,
) -> Result<Json<SearchResult>, ApiError> {
    let Json(req) = body.map_err(|e| api_error(e.status(), &e.body_text()))?;
    let permit = app.slot.try_acquire_owned().map_err(|_| {
        api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "Another search is running. Try again shortly.",
        )
    })?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        app.index
            .rank_with_session(&req, app.model.as_deref(), app.session.as_deref())
            .map(Json)
            .map_err(error)
    })
    .await
    .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "Article search stopped"))?
}

/// Opt-in observations, returned with the results of the same execution.
async fn inspect(
    State(app): State<App>,
    body: Result<Json<SearchRequest>, JsonRejection>,
) -> Result<Json<InspectedSearch>, ApiError> {
    let Json(req) = body.map_err(|e| api_error(e.status(), &e.body_text()))?;
    let permit = app.slot.try_acquire_owned().map_err(|_| {
        api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "Another search is running. Try again shortly.",
        )
    })?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        app.index
            .rank_inspected_with_session(&req, app.model.as_deref(), app.session.as_deref())
            .map(Json)
            .map_err(error)
    })
    .await
    .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "Article search stopped"))?
}

async fn source(State(app): State<App>, Path(id): Path<u32>) -> Result<Response, ApiError> {
    let permit = app
        .slot
        .try_acquire_owned()
        .map_err(|_| api_error(StatusCode::TOO_MANY_REQUESTS, "Search busy"))?;
    let doc = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        app.index.document(id)
    })
    .await
    .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "Document read stopped"))?
    .map_err(error)?;
    Ok(super::plain_text(doc.text))
}

/// A local model bundle may identify itself in the UI. Older bundles have no label.
fn model_label(dir: &FilePath) -> io::Result<Option<String>> {
    let file = match File::open(dir.join("label.txt")) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };

    let mut label = String::new();
    file.take(257).read_to_string(&mut label)?;
    let trimmed = label.trim();

    if label.len() > 256 || trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid model label",
        ));
    }

    Ok(Some(trimmed.to_owned()))
}

pub fn router(dir: &str, options: &[&str]) -> io::Result<Router> {
    let (mut model, mut blocks, mut session) = (None, None, None);
    for pair in options.chunks(2) {
        match pair {
            ["--model", path] if model.is_none() => model = Some(path),
            ["--blocks", path] if blocks.is_none() => blocks = Some(path),
            ["--personalization", path] if session.is_none() => session = Some(path),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "usage: web-ui --articles SNAPSHOT [--model DIR] [--blocks FILE] [--personalization DIR]",
                ));
            }
        }
    }

    let mut index = ArticleIndex::open(FilePath::new(dir))?;
    let label = model
        .map(|path| model_label(FilePath::new(path)))
        .transpose()?
        .flatten();
    let model = model
        .map(|path| ArticleModel::open(FilePath::new(path)).map(Arc::new))
        .transpose()?;
    let mut info = json!({"index":index.info(),"model_budget":model.as_ref().map(|m|m.budget()),"model_label":label,"model_snippets":model.as_ref().is_some_and(|m|m.has_snippet_model()),"model_boolean_gate":model.as_ref().is_some_and(|m|m.has_boolean_gate()),"boolean_gate_defaults":model.as_ref().and_then(|m|m.boolean_gate_defaults()).map(|(threshold,max_clauses)|json!({"threshold":threshold,"max_clauses":max_clauses}))});
    if let Some(file) = blocks {
        match index.enable_blocks(FilePath::new(file)) {
            Ok(directory) => info["blocks"] = json!(directory),
            Err(e) => eprintln!("block directory unavailable, scanning full lists: {e}"),
        }
    }

    let session = session
        .map(|path| {
            SessionModel::open(FilePath::new(path), FilePath::new(dir), &index).map(Arc::new)
        })
        .transpose()?;
    if session.is_some() && model.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "personalization requires an article ranker",
        ));
    }
    info["personalization"] = json!({
        "available": session.is_some(),
        "indexed_category_documents": session.as_ref().map(|m| m.indexed_docs()),
    });

    let index = Arc::new(index);
    Ok(Router::new()
        .route("/api/articles", get(Json(info)).post(search))
        .route("/api/articles/inspect", axum::routing::post(inspect))
        .route("/api/articles/{id}/source", get(source))
        .with_state(App {
            index,
            model,
            session,
            slot: Arc::new(Semaphore::new(1)),
        })
        .merge(super::assets(
            "articles",
            include_str!("../static/articles.html"),
            include_str!("../static/articles.css"),
            include_str!("../static/articles.js"),
        )))
}
