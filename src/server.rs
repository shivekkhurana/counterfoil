//! HTTP server mode: the [`Books`](crate::Books) API as JSON over HTTP.
//!
//! | Method | Path                         | Body / query            |
//! |--------|------------------------------|-------------------------|
//! | GET    | `/v1/status`                 |                         |
//! | POST   | `/v1/commits`                | `CommitRequest`         |
//! | GET    | `/v1/entities/{id}`          | `?at=COMMIT`            |
//! | GET    | `/v1/entities/{id}/history`  | `?field=PATH`           |
//! | POST   | `/v1/reports/{report}`       | `Query` (may be `{}`)   |
//! | GET    | `/v1/verify`                 |                         |
//!
//! Errors are `{"error": {"code": ..., ...}}` with 400, 404 or 409.
//! There is no authentication: bind to localhost or put it behind a proxy.

use std::net::SocketAddr;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query as UrlQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::error::{Error, Result};
use crate::model::{
    CommitId, CommitRequest, CommitResult, EntityId, EntityView, HistoryEntry, Query, Report,
    Summary, VerifyResult,
};
use crate::store::Store;

pub fn router(store: Store) -> Router {
    Router::new()
        .route("/v1/status", get(status))
        .route("/v1/commits", post(commit))
        .route("/v1/entities/{id}", get(entity))
        .route("/v1/entities/{id}/history", get(history))
        .route("/v1/reports/{report}", post(report))
        .route("/v1/verify", get(verify))
        .fallback(|| async { ApiError(Error::invalid("no such endpoint")) })
        .with_state(store)
}

pub async fn serve(store: Store, addr: SocketAddr) -> Result<()> {
    let listener = TcpListener::bind(addr).await.map_err(Error::internal)?;
    serve_on(store, listener).await
}

/// Serve on an already bound listener (useful for port 0 in tests).
pub async fn serve_on(store: Store, listener: TcpListener) -> Result<()> {
    axum::serve(listener, router(store))
        .await
        .map_err(Error::internal)
}

struct ApiError(Error);

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        Self(error)
    }
}

impl From<JsonRejection> for ApiError {
    fn from(rejection: JsonRejection) -> Self {
        Self(Error::invalid(rejection.body_text()))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match &self.0 {
            Error::Invalid { .. } | Error::Unbalanced { .. } => StatusCode::BAD_REQUEST,
            Error::NotFound { .. } => StatusCode::NOT_FOUND,
            Error::Conflict { .. } => StatusCode::CONFLICT,
            Error::Internal { .. } => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (status, Json(json!({"error": self.0}))).into_response()
    }
}

type ApiResult<T> = std::result::Result<Json<T>, ApiError>;

fn entity_id(raw: &str) -> Result<EntityId> {
    raw.parse()
        .map_err(|_| Error::invalid(format!("invalid entity id {raw:?}")))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AtParams {
    at: Option<CommitId>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FieldParams {
    field: Option<String>,
}

async fn status(State(store): State<Store>) -> ApiResult<Summary> {
    Ok(Json(store.status().await?))
}

async fn commit(
    State(store): State<Store>,
    body: std::result::Result<Json<CommitRequest>, JsonRejection>,
) -> ApiResult<CommitResult> {
    let Json(request) = body?;
    Ok(Json(store.commit(request).await?))
}

async fn entity(
    State(store): State<Store>,
    Path(id): Path<String>,
    params: std::result::Result<UrlQuery<AtParams>, axum::extract::rejection::QueryRejection>,
) -> ApiResult<EntityView> {
    let UrlQuery(params) = params.map_err(|error| Error::invalid(error.body_text()))?;
    Ok(Json(store.entity(entity_id(&id)?, params.at).await?))
}

async fn history(
    State(store): State<Store>,
    Path(id): Path<String>,
    params: std::result::Result<UrlQuery<FieldParams>, axum::extract::rejection::QueryRejection>,
) -> ApiResult<Vec<HistoryEntry>> {
    let UrlQuery(params) = params.map_err(|error| Error::invalid(error.body_text()))?;
    Ok(Json(
        store
            .history(entity_id(&id)?, params.field.as_deref())
            .await?,
    ))
}

async fn report(
    State(store): State<Store>,
    Path(name): Path<String>,
    body: std::result::Result<Json<Query>, JsonRejection>,
) -> ApiResult<Value> {
    let report: Report = name.parse()?;
    let Json(query) = body?;
    Ok(Json(store.report(report, &query).await?))
}

async fn verify(State(store): State<Store>) -> ApiResult<VerifyResult> {
    Ok(Json(store.verify().await?))
}
