mod articles;
mod playground;
mod ranked;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use engine::{
    DocumentMetadata,
    corpus::{self, QueryRequest},
};
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::Path as FilePath,
    sync::{Arc, Mutex},
};

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
}

#[derive(Serialize)]
struct ResultItem {
    id: u32,
    title: String,
    url: String,
    snippet: String,
    score: f64,
    metadata: DocumentMetadata,
}

#[derive(Serialize)]
struct SearchResponse {
    indexed: usize,
    results: Vec<ResultItem>,
}

async fn search(
    State(state): State<AppState>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<SearchResponse>, ApiError> {
    let index = state.queries.documents.classic_index().ok_or_else(|| {
        api_error(
            StatusCode::NOT_IMPLEMENTED,
            "Classic ranked search is unavailable in disk mode; use the query workbench",
        )
    })?;
    let results = index
        .search(&query.q, 20)
        .into_iter()
        .map(|hit| ResultItem {
            id: hit.document.id,
            title: hit.document.title.clone(),
            url: hit.document.url.clone(),
            snippet: hit.document.text.chars().take(300).collect(),
            score: hit.score,
            metadata: hit.document.metadata.clone(),
        })
        .collect();
    Ok(Json(SearchResponse {
        indexed: index.len(),
        results,
    }))
}

#[derive(Clone)]
struct AppState {
    queries: playground::QueryService,
    sessions: Arc<Mutex<playground::sessions::Sessions>>,
}

async fn info(State(state): State<AppState>) -> Json<playground::Info> {
    Json(state.queries.info)
}

async fn run_query(
    State(state): State<AppState>,
    Json(request): Json<playground::RunRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let query = QueryRequest::new(request.script, request.result_limit, request.batch_size)
        .map_err(|message| api_error(StatusCode::BAD_REQUEST, message))?;
    let response = state
        .queries
        .submit(query, request.level)
        .map_err(|message| api_error(StatusCode::TOO_MANY_REQUESTS, message))?;
    let run = response
        .await
        .map_err(|_| api_error(StatusCode::SERVICE_UNAVAILABLE, "Query worker stopped"))?;
    tokio::task::spawn_blocking(move || {
        let session = playground::sessions::Session::new(run)
            .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
        state
            .sessions
            .lock()
            .unwrap()
            .insert(session)
            .map(Json)
            .map_err(|e| api_error(StatusCode::PAYLOAD_TOO_LARGE, &e))
    })
    .await
    .map_err(|_| {
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Session processing failed",
        )
    })?
}

type ApiError = (StatusCode, Json<serde_json::Value>);

fn api_error(status: StatusCode, message: &str) -> ApiError {
    (status, Json(serde_json::json!({"error":message})))
}

fn session(state: &AppState, id: &str) -> Result<Arc<playground::sessions::Session>, ApiError> {
    state.sessions.lock().unwrap().get(id).ok_or_else(|| {
        api_error(
            StatusCode::GONE,
            "This run expired or was evicted. Run the query again.",
        )
    })
}

async fn run_page(
    State(state): State<AppState>,
    Path((id, view)): Path<(String, String)>,
    Query(request): Query<playground::sessions::PageRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session = session(&state, &id)?;
    let documents = state.queries.documents.clone();
    tokio::task::spawn_blocking(move || {
        let result = if view == "results" {
            session.results_page(&documents, &request)
        } else {
            session.page(&view, &request)
        };
        result
            .map(Json)
            .map_err(|e| api_error(StatusCode::BAD_REQUEST, &e))
    })
    .await
    .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "Page processing failed"))?
}

async fn document_raw(
    State(state): State<AppState>,
    Path(id): Path<u32>,
) -> Result<Response, ApiError> {
    let id = engine::core::DocId::new(id)
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "Document ID must be nonzero"))?;
    let documents = state.queries.documents.clone();
    let text = tokio::task::spawn_blocking(move || documents.text(id))
        .await
        .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "Document read failed"))?
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                api_error(StatusCode::NOT_FOUND, "Document not found")
            } else {
                api_error(StatusCode::INTERNAL_SERVER_ERROR, "Document read failed")
            }
        })?;
    Ok(plain_text(text))
}

fn plain_text(text: String) -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        text,
    )
        .into_response()
}

async fn run_record(
    State(state): State<AppState>,
    Path((id, sequence)): Path<(String, u64)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    session(&state, &id)?
        .record(sequence)
        .map(|r| Json(serde_json::json!(r)))
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Record not present in this trace"))
}

async fn run_export(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let session = session(&state, &id)?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/json"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=query-trace.json",
            ),
            (header::CACHE_CONTROL, "no-store"),
        ],
        session.export().to_owned(),
    )
        .into_response())
}

// Each UI has exactly one embedded page and a matching style sheet and script.
fn assets(name: &str, html: &'static str, css: &'static str, js: &'static str) -> Router {
    Router::new()
        .route("/", get(Html(html)))
        .route(
            &format!("/{name}.css"),
            get(([(header::CONTENT_TYPE, "text/css")], css)),
        )
        .route(
            &format!("/{name}.js"),
            get(([(header::CONTENT_TYPE, "text/javascript")], js)),
        )
}

fn workbench(path: &str) -> io::Result<Router> {
    eprintln!("Loading {path} (run python3 scripts/download_wikipedia.py if missing)…");
    let queries = playground::QueryService::start(path, playground::auxiliary::from_env()?)?;
    Ok(Router::new()
        .route("/search", get(Html(include_str!("../static/index.html"))))
        .route("/api/documents/{id}/raw", get(document_raw))
        .route("/api/search", get(search))
        .route("/api/playground", get(info))
        .route("/api/query", post(run_query))
        .route("/api/runs/{id}/export", get(run_export))
        .route("/api/runs/{id}/record/{sequence}", get(run_record))
        .route("/api/runs/{id}/{view}", get(run_page))
        .with_state(AppState {
            queries,
            sessions: Arc::new(Mutex::new(Default::default())),
        })
        .merge(assets(
            "playground",
            include_str!("../static/playground.html"),
            include_str!("../static/playground.css"),
            include_str!("../static/playground.js"),
        )))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    const DEFAULT: &str = "/hdd/search-engine/index-unicode-v1";
    let args: Vec<_> = std::env::args().skip(1).collect();
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    let address = std::env::var("SEARCH_ADDR").unwrap_or_else(|_| "127.0.0.1:3000".into());
    let app = match words.as_slice() {
        // The offline builder needs only Monoio. No HTTP runtime or worker thread.
        ["--build-index", source, dest @ ..] if dest.len() <= 1 => {
            let dest = dest.first().copied().unwrap_or(DEFAULT);
            monoio::RuntimeBuilder::<monoio::FusionDriver>::new().build()?
                .block_on(corpus::build_index(FilePath::new(source), FilePath::new(dest)))?;
            return Ok(());
        }
        ["--resume-index", dir, plan] => {
            monoio::RuntimeBuilder::<monoio::FusionDriver>::new().build()?
                .block_on(corpus::resume_index(FilePath::new(dir), FilePath::new(plan)))?;
            return Ok(());
        }
        [mode @ ("--articles" | "--rank-demo"), dir, options @ ..] => {
            if !address.parse::<std::net::SocketAddr>()?.ip().is_loopback()
                && std::env::var("SEARCH_ALLOW_NON_LOOPBACK").as_deref() != Ok("1")
            {
                return Err("ranked search requires a loopback address (explicit opt-in: SEARCH_ALLOW_NON_LOOPBACK=1)".into());
            }

            let demo = match *mode {
                "--articles" => articles::router(dir, options)?,
                _ if options.is_empty() => ranked::router(dir)?,
                _ => return Err("usage: web-ui --rank-demo BUNDLE_DIRECTORY".into()),
            };
            demo.layer(DefaultBodyLimit::max(32 * 1024))
        }
        [] => workbench(DEFAULT)?,
        [path] if !path.starts_with("--") => workbench(path)?,
        _ => return Err("usage: web-ui [CORPUS] | --build-index CORPUS [NEW_DIRECTORY] | --resume-index DIRECTORY PLAN | --rank-demo BUNDLE | --articles SNAPSHOT [--model DIR] [--blocks FILE]".into()),
    };
    serve(app, &address)
}

#[tokio::main]
async fn serve(app: Router, address: &str) -> Result<(), Box<dyn std::error::Error>> {
    let listener = tokio::net::TcpListener::bind(address).await?;
    eprintln!("Search UI: http://{}", listener.local_addr()?);
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
