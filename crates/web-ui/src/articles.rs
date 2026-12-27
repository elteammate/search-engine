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
use engine::article::{ArticleIndex, ArticleModel, InspectedSearch, SearchRequest, SearchResult};
use serde_json::json;
use std::{io, path::Path as FilePath, sync::Arc};
use tokio::sync::Semaphore;

#[derive(Clone)]
struct App {
    index: Arc<ArticleIndex>,
    model: Option<Arc<ArticleModel>>,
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
            .rank(&req, app.model.as_deref())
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
            .rank_inspected(&req, app.model.as_deref())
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

pub fn router(dir: &str, options: &[&str]) -> io::Result<Router> {
    let (mut model, mut blocks) = (None, None);
    for pair in options.chunks(2) {
        match pair {
            ["--model", path] if model.is_none() => model = Some(path),
            ["--blocks", path] if blocks.is_none() => blocks = Some(path),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "usage: web-ui --articles SNAPSHOT [--model DIR] [--blocks FILE]",
                ));
            }
        }
    }
    let mut index = ArticleIndex::open(FilePath::new(dir))?;
    let model = model
        .map(|path| ArticleModel::open(FilePath::new(path)).map(Arc::new))
        .transpose()?;
    let mut info = json!({"index":index.info(),"model_budget":model.as_ref().map(|m|m.budget())});
    if let Some(file) = blocks {
        match index.enable_blocks(FilePath::new(file)) {
            Ok(directory) => info["blocks"] = json!(directory),
            Err(e) => eprintln!("block directory unavailable, scanning full lists: {e}"),
        }
    }
    let index = Arc::new(index);
    Ok(Router::new()
        .route("/api/articles", get(Json(info)).post(search))
        .route("/api/articles/inspect", axum::routing::post(inspect))
        .route("/api/articles/{id}/source", get(source))
        .with_state(App {
            index,
            model,
            slot: Arc::new(Semaphore::new(1)),
        })
        .merge(super::assets(
            "articles",
            include_str!("../static/articles.html"),
            include_str!("../static/articles.css"),
            include_str!("../static/articles.js"),
        )))
}
