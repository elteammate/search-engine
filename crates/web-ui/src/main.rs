mod articles;
mod playground;
mod ranked;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use engine::{
    DocumentMetadata,
    corpus::{self, QueryRequest},
};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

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
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let error = |status, message: String| (status, Json(serde_json::json!({"error": message})));
    let query = QueryRequest::new(request.script, request.result_limit, request.batch_size)
        .map_err(|message| api_error(StatusCode::BAD_REQUEST, message))?;
    let response = state
        .queries
        .submit(query, request.level)
        .map_err(|message| error(StatusCode::TOO_MANY_REQUESTS, message.into()))?;
    let run = response.await.map_err(|_| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Query worker stopped".into(),
        )
    })?;
    tokio::task::spawn_blocking(move || {
        let session = playground::sessions::Session::new(run)
            .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        state
            .sessions
            .lock()
            .unwrap()
            .insert(session)
            .map(Json)
            .map_err(|e| error(StatusCode::PAYLOAD_TOO_LARGE, e))
    })
    .await
    .map_err(|_| {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Session processing failed".into(),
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
    Ok((
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        text,
    )
        .into_response())
}

async fn run_record(
    State(state): State<AppState>,
    Path((id, sequence)): Path<(String, u64)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    session(&state, &id)?
        .record(sequence)
        .cloned()
        .map(Json)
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

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--articles") {
        const USAGE: &str = "usage: web-ui --articles SNAPSHOT [--model DIR] [--blocks FILE]";
        let snapshot = args.get(2).ok_or(USAGE)?;
        let (mut model, mut blocks) = (None, None);
        for pair in args[3..].chunks(2) {
            match pair {
                [flag, path] if flag == "--model" && model.is_none() => model = Some(path.as_str()),
                [flag, path] if flag == "--blocks" && blocks.is_none() => {
                    blocks = Some(path.as_str())
                }
                _ => return Err(USAGE.into()),
            }
        }
        let addr: std::net::SocketAddr = std::env::var("SEARCH_ADDR")
            .unwrap_or_else(|_| "127.0.0.1:3000".into())
            .parse()?;
        if !addr.ip().is_loopback() {
            return Err("article search requires a loopback address".into());
        }
        return serve(
            articles::router(snapshot, model, blocks)?,
            &addr.to_string(),
        )
        .await;
    }
    if args.get(1).map(String::as_str) == Some("--rank-demo") {
        let [_, _, dir] = args.as_slice() else {
            return Err("usage: web-ui --rank-demo BUNDLE_DIRECTORY".into());
        };
        let addr = std::env::var("SEARCH_ADDR").unwrap_or_else(|_| "127.0.0.1:3000".into());
        let addr: std::net::SocketAddr = addr.parse()?;
        if !addr.ip().is_loopback() {
            return Err("the ranked demo requires a loopback address".into());
        }
        return serve(ranked::router(dir)?, &addr.to_string()).await;
    }
    if args.get(1).map(String::as_str) == Some("--resume-index") {
        let directory = std::path::PathBuf::from(
            args.get(2)
                .ok_or("usage: web-ui --resume-index DIRECTORY PLAN")?,
        );
        let plan = std::path::PathBuf::from(
            args.get(3)
                .ok_or("usage: web-ui --resume-index DIRECTORY PLAN")?,
        );
        std::thread::spawn(move || -> std::io::Result<()> {
            monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
                .build()?
                .block_on(corpus::resume_index(&directory, &plan))
        })
        .join()
        .map_err(|_| "index recovery panicked")??;
        return Ok(());
    }
    if args.get(1).map(String::as_str) == Some("--build-index") {
        let source = args
            .get(2)
            .ok_or("usage: web-ui --build-index CORPUS NEW_DIRECTORY")?;
        let destination = args
            .get(3)
            .map(String::as_str)
            .unwrap_or("/hdd/search-engine/index-unicode-v1");
        let source = std::path::PathBuf::from(source);
        let destination = std::path::PathBuf::from(destination);
        std::thread::spawn(move || {
            monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
                .build()?
                .block_on(corpus::build_index(&source, &destination))
        })
        .join()
        .map_err(|_| "index builder panicked")??;
        return Ok(());
    }
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/hdd/search-engine/index-unicode-v1".into());
    eprintln!("Loading {path} (run python3 scripts/download_wikipedia.py if missing)…");
    let queries = playground::QueryService::start(&path, playground::auxiliary::from_env()?)?;
    let app = Router::new()
        .route(
            "/",
            get(|| async { Html(include_str!("../static/playground.html")) }),
        )
        .route(
            "/search",
            get(|| async { Html(include_str!("../static/index.html")) }),
        )
        .route(
            "/playground.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css")],
                    include_str!("../static/playground.css"),
                )
            }),
        )
        .route(
            "/playground.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../static/playground.js"),
                )
            }),
        )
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
        });
    let address = std::env::var("SEARCH_ADDR").unwrap_or_else(|_| "127.0.0.1:3000".into());
    serve(app, &address).await
}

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
