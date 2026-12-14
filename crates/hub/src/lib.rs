//! The hub: config, secrets, one SQLite file and two routers.

pub mod admin;
pub mod build_info;
pub mod collectors;
pub mod config;
pub mod db;
pub mod routes;
pub mod secrets;
pub mod sources;
pub mod web;

use axum::Router;

use crate::config::Config;
use crate::db::Db;
use crate::secrets::{READ_TOKEN_VAR, Secrets};

/// What `startup` builds: the two routers, ready to be served.
pub struct Hub {
    pub public: Router,
    pub admin: Router,
}

/// Opens the database and builds both routers. It logs no secret.
pub fn startup(config: &Config, secrets: &Secrets) -> Result<Hub, String> {
    let db = Db::open(&config.storage.database)?;
    let schema = db.schema_version()?;
    tracing::info!(
        listen = %config.server.listen,
        admin_listen = %config.server.admin_listen,
        database = %config.storage.database.display(),
        schema,
        "ninja-admin-hub starting"
    );
    if !web::is_built() {
        tracing::warn!("the web UI is not built into this binary: run `just build-web`");
    }
    if secrets.read_token_set() {
        tracing::info!("admin read token is set");
    } else {
        tracing::warn!("{READ_TOKEN_VAR} is not set: every admin request will be refused");
    }
    Ok(Hub {
        public: routes::public_router(db.clone()),
        admin: routes::admin_router(db, secrets.tokens()),
    })
}
