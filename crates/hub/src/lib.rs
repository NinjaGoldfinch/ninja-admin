//! The hub: config, secrets, one SQLite file and two routers.

pub mod admin;
pub mod build_info;
pub mod collectors;
pub mod config;
pub mod db;
pub mod routes;
pub mod secrets;
pub mod sources;
pub mod stream;
pub mod web;

use axum::Router;

use crate::config::Config;
use crate::db::Db;
use crate::secrets::{READ_TOKEN_VAR, Secrets};

/// What `startup` builds: the two routers, ready to be served.
pub struct Hub {
    pub public: Router,
    pub admin: Router,
    /// The handle the stream's pump listens to.
    pub db: Db,
    pub feed: stream::Feed,
    pump: Option<stream::Pump>,
}

impl Hub {
    /// Starts the stream's ticker and pump on the current runtime. Call it once.
    pub fn start_background(&mut self) {
        if let Some(pump) = self.pump.take() {
            stream::spawn(pump);
        }
    }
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
    let (feed, pump) = stream::open(
        db.clone(),
        stream::Intervals::default(),
        stream::Clock::now_ms(&stream::SystemClock),
    )?;
    Ok(Hub {
        public: routes::public_router(db.clone()).merge(stream::router(feed.clone())),
        admin: routes::admin_router(db.clone(), secrets.tokens()),
        db,
        feed,
        pump: Some(pump),
    })
}
