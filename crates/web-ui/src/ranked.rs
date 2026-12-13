//! Loopback-only transport for the independent experimental rank bundle.
use super::{ApiError, api_error};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{StatusCode, header},
    response::Html,
    routing::get,
};
use engine::ranking::{Language, Plan, SearchBundle};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{io, sync::Arc, time::Instant};
use tokio::sync::Semaphore;

#[derive(Clone)]
struct Demo {
    engine: Arc<SearchBundle>,
    slots: Arc<Semaphore>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    query: String,
    plan: Plan,
    page: usize,
}

async fn search(
    State(demo): State<Demo>,
    Json(req): Json<Request>,
) -> Result<Json<Value>, ApiError> {
    const PAGE_SIZE: usize = 10;
    if !(1..=10).contains(&req.page) {
        return Err(api_error(StatusCode::BAD_REQUEST, "page must be 1..10"));
    }
    let permit = demo.slots.try_acquire_owned().map_err(|_| {
        api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "both search workers are busy",
        )
    })?;
    let submitted = Instant::now();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let dispatch_ns = submitted.elapsed().as_nanos() as u64;
        let rank = demo.engine.search(&req.query, req.plan)
            .map_err(|e| api_error(StatusCode::BAD_REQUEST, e))?;
        let rendering = Instant::now();
        let start = (req.page - 1) * PAGE_SIZE;
        let items = rank.hits.iter().enumerate().skip(start).take(PAGE_SIZE)
            .map(|(i, hit)| {
                let doc = demo.engine.document(req.plan.lang, hit.id)
                    .ok_or_else(|| api_error(StatusCode::INTERNAL_SERVER_ERROR, "missing passage"))?;
                Ok(json!({"rank":i + 1, "hit":hit, "title":doc.title, "text":doc.text, "url":doc.url}))
            }).collect::<Result<Vec<_>, ApiError>>()?;
        let documents_ns = rendering.elapsed().as_nanos() as u64;
        Ok(Json(json!({
            "plan": req.plan, "page": req.page, "items": items, "candidates":rank.hits.len(),
            "matched":rank.matched, "admitted":rank.admitted, "consumed":rank.consumed,
            "timings":rank.timings, "dispatch_ns":dispatch_ns, "documents_ns":documents_ns
        })))
    })
    .await
    .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR,"search worker stopped"))?
}

pub fn router(dir: &str) -> io::Result<Router> {
    let engine = SearchBundle::open(dir)?;
    let info = json!({
        "settings": engine.settings(),
        "en": {"documents":engine.document_count(Language::En),
               "dimensions":engine.dimensions(Language::En)},
        "fr": {"documents":engine.document_count(Language::Fr),
               "dimensions":engine.dimensions(Language::Fr)},
    });
    Ok(Router::new()
        .route(
            "/",
            get(|| async { Html(include_str!("../static/ranked.html")) }),
        )
        .route(
            "/ranked.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css")],
                    include_str!("../static/ranked.css"),
                )
            }),
        )
        .route(
            "/ranked.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../static/ranked.js"),
                )
            }),
        )
        .route(
            "/api/rank",
            get(move || async move { Json(info) }).post(search),
        )
        .layer(DefaultBodyLimit::max(32 * 1024))
        .with_state(Demo {
            engine: Arc::new(engine),
            slots: Arc::new(Semaphore::new(2)),
        }))
}
