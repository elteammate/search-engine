use axum::{
    Json, Router,
    extract::{Query, State},
    response::Html,
    routing::get,
};
use engine::{DocumentMetadata, Index};
use serde::{Deserialize, Serialize};
use std::{fs::File, io::BufReader, sync::Arc};

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
}

#[derive(Serialize)]
struct ResultItem {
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
    State(index): State<Arc<Index>>,
    Query(query): Query<SearchQuery>,
) -> Json<SearchResponse> {
    let results = index
        .search(&query.q, 20)
        .into_iter()
        .map(|hit| ResultItem {
            title: hit.document.title.clone(),
            url: hit.document.url.clone(),
            snippet: hit.document.text.chars().take(300).collect(),
            score: hit.score,
            metadata: hit.document.metadata.clone(),
        })
        .collect();
    Json(SearchResponse {
        indexed: index.len(),
        results,
    })
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "data/documents.jsonl".into());
    eprintln!("Loading {path} (run python3 scripts/download_wikipedia.py if missing)…");
    let index = Arc::new(Index::from_jsonl(BufReader::new(File::open(path)?))?);
    eprintln!("Indexed {} articles", index.len());
    let app = Router::new()
        .route(
            "/",
            get(|| async { Html(include_str!("../static/index.html")) }),
        )
        .route("/api/search", get(search))
        .with_state(index);
    let address = std::env::var("SEARCH_ADDR").unwrap_or_else(|_| "127.0.0.1:3000".into());
    let listener = tokio::net::TcpListener::bind(&address).await?;
    eprintln!("Search UI: http://{}", listener.local_addr()?);
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
