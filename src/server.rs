//! HTTP API and the embedded web UI.
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::analyzer::{report_to_markdown, Analyzer};
use crate::config::ApiStyle;
use crate::models::{Category, SuggestedTest};
use crate::publisher::publish;
use crate::store::Draft;

const INDEX_HTML: &str = include_str!("../static/index.html");

pub type AppState = Arc<Analyzer>;

/// Error type that turns into `{"detail": "..."}` with a status code.
pub struct ApiError(StatusCode, String);
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "detail": self.1 }))).into_response()
    }
}
impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(e: E) -> Self {
        let e = e.into();
        tracing::error!("{e:#}");
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
    }
}
type ApiResult<T> = Result<T, ApiError>;

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(|| async { Html(INDEX_HTML) }))
        .route("/api/config", get(config))
        .route("/api/projects", get(projects))
        .route("/api/projects/{key}/analyze", post(analyze))
        .route("/api/projects/{key}/report", get(report))
        .route("/api/projects/{key}/drafts", get(drafts))
        .route("/api/projects/{key}/publish", post(publish_drafts))
        .route("/api/drafts/{id}", put(edit_draft))
        .route("/api/drafts/{id}/approve", post(approve))
        .route("/api/drafts/{id}/reject", post(reject))
        .with_state(state)
}

async fn config(State(a): State<AppState>) -> Json<Value> {
    let s = &a.s;
    Json(json!({
        "demo_mode": s.demo_mode, "auto_publish": s.auto_publish, "dry_run": s.dry_run,
        "model": s.ai_model,
        "api_style": if s.ai_api_style == ApiStyle::Anthropic { "anthropic" } else { "openai" },
        "test_issue_type": s.test_issue_type, "link_type": s.test_link_type,
    }))
}

async fn projects(State(a): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(serde_json::to_value(a.jira.list_projects().await?)?))
}

async fn analyze(State(a): State<AppState>, Path(key): Path<String>) -> ApiResult<Json<Value>> {
    let mut rep = a.run(&key).await?;
    if a.s.auto_publish {
        let r = publish(&key, &a.s, a.jira.as_ref(), &a.store, None).await?;
        rep["auto_publish"] = serde_json::to_value(r)?;
    }
    Ok(Json(rep))
}

#[derive(Deserialize)]
struct ReportQuery {
    format: Option<String>,
    /// no_tests | weak | improvable | good | not_analysed (comma-separated for several)
    category: Option<String>,
}

async fn report(
    State(a): State<AppState>,
    Path(key): Path<String>,
    Query(q): Query<ReportQuery>,
) -> ApiResult<Response> {
    let mut rep = a.store.latest_report(&key)?.ok_or_else(|| {
        ApiError(
            StatusCode::NOT_FOUND,
            "No report yet - run an analysis first".into(),
        )
    })?;
    if let Some(cats) = q.category.as_deref().filter(|c| !c.is_empty()) {
        let wanted: Vec<&str> = cats.split(',').map(str::trim).collect();
        if let Some(bad) = wanted.iter().find(|c| Category::parse(c).is_none()) {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                format!("unknown category '{bad}'; use no_tests, weak, improvable, good or not_analysed"),
            ));
        }
        if let Some(rows) = rep["requirements"].as_array_mut() {
            rows.retain(|r| wanted.iter().any(|c| r["category"] == *c));
        }
    }
    Ok(if q.format.as_deref() == Some("md") {
        (
            [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
            report_to_markdown(&rep),
        )
            .into_response()
    } else {
        Json(rep).into_response()
    })
}

#[derive(Deserialize)]
struct DraftQuery {
    status: Option<String>,
}

async fn drafts(
    State(a): State<AppState>,
    Path(key): Path<String>,
    Query(q): Query<DraftQuery>,
) -> ApiResult<Json<Vec<Draft>>> {
    Ok(Json(a.store.list_drafts(&key, q.status.as_deref())?))
}

fn editable(a: &Analyzer, id: i64) -> ApiResult<Draft> {
    let d = a
        .store
        .get_draft(id)?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Draft not found".into()))?;
    if d.status == "published" {
        return Err(ApiError(StatusCode::CONFLICT, "Already published".into()));
    }
    Ok(d)
}

async fn edit_draft(
    State(a): State<AppState>,
    Path(id): Path<i64>,
    Json(t): Json<SuggestedTest>,
) -> ApiResult<Json<Option<Draft>>> {
    editable(&a, id)?;
    a.store.update_test(id, &t)?;
    Ok(Json(a.store.get_draft(id)?))
}

#[derive(Deserialize, Default)]
struct Review {
    reviewer: Option<String>,
    note: Option<String>,
}

async fn set(a: &Analyzer, id: i64, status: &str, r: Review) -> ApiResult<Json<Option<Draft>>> {
    editable(a, id)?;
    a.store
        .set_status(id, status, r.reviewer.as_deref(), r.note.as_deref())?;
    Ok(Json(a.store.get_draft(id)?))
}

async fn approve(
    State(a): State<AppState>,
    Path(id): Path<i64>,
    Json(r): Json<Review>,
) -> ApiResult<Json<Option<Draft>>> {
    set(&a, id, "approved", r).await
}

async fn reject(
    State(a): State<AppState>,
    Path(id): Path<i64>,
    Json(r): Json<Review>,
) -> ApiResult<Json<Option<Draft>>> {
    set(&a, id, "rejected", r).await
}

#[derive(Deserialize, Default)]
struct PublishRequest {
    draft_ids: Option<Vec<i64>>,
}

async fn publish_drafts(
    State(a): State<AppState>,
    Path(key): Path<String>,
    Json(req): Json<PublishRequest>,
) -> ApiResult<Json<Value>> {
    let r = publish(
        &key,
        &a.s,
        a.jira.as_ref(),
        &a.store,
        req.draft_ids.as_deref(),
    )
    .await?;
    Ok(Json(serde_json::to_value(r)?))
}
