//! The two routers. The main one never serves anything under `/admin/v1` (D4).

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use contract::server::{self, Tokens};
use serde::Serialize;

use crate::admin::HubAdmin;
use crate::build_info::{COMMIT, VERSION};
use crate::db::Db;

#[derive(Serialize)]
struct Ready {
    ready: bool,
    version: &'static str,
    commit: &'static str,
    schema: Option<i64>,
}

async fn healthz() -> &'static str {
    "ok"
}

async fn readyz(State(db): State<Db>) -> (StatusCode, Json<Ready>) {
    let probe = tokio::task::spawn_blocking(move || {
        db.ping()?;
        db.schema_version()
    })
    .await;
    let schema = probe.ok().and_then(Result::ok);
    let ready = schema.is_some();
    let code = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        code,
        Json(Ready {
            ready,
            version: VERSION,
            commit: COMMIT,
            schema,
        }),
    )
}

pub fn public_router(db: Db) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .with_state(db)
        .merge(crate::web::router())
}

pub fn admin_router(db: Db, tokens: Tokens) -> Router {
    server::router(Arc::new(HubAdmin { db }), tokens)
}
