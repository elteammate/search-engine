//! Loopback-only article search. One shared engine and one memory-bounded
//! blocking worker, regardless of how many wikis appear in a response.
use super::{ApiError, api_error};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State, rejection::JsonRejection},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use engine::article::{ArticleIndex, ArticleModel, SearchRequest, SearchResult};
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
    Ok((
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        doc.text,
    )
        .into_response())
}

pub fn router(dir: &str, model: Option<&str>, blocks: Option<&str>) -> io::Result<Router> {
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
        .route(
            "/",
            get(|| async { Html(include_str!("../static/articles.html")) }),
        )
        .route(
            "/articles.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css")],
                    include_str!("../static/articles.css"),
                )
            }),
        )
        .route(
            "/articles.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../static/articles.js"),
                )
            }),
        )
        .route(
            "/api/articles",
            get(move || async move { Json(info) }).post(search),
        )
        .route("/api/articles/{id}/source", get(source))
        .layer(DefaultBodyLimit::max(32 * 1024))
        .with_state(App {
            index,
            model,
            slot: Arc::new(Semaphore::new(1)),
        }))
}
