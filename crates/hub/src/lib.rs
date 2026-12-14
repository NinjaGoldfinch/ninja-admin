//! The hub: config, secrets, one SQLite file and two routers.

pub mod admin;
pub mod base64;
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
use tokio::sync::watch;

use crate::collectors::github::{self as github_collector, GitHubCollector};
use crate::config::Config;
use crate::db::Db;
use crate::secrets::{READ_TOKEN_VAR, Secrets};
use crate::sources::github_rest::RestGitHub;
use crate::sources::https::HttpsTransport;

/// The collector `startup` builds when the GitHub App is set.
type RealCollector = GitHubCollector<RestGitHub<HttpsTransport>>;

/// What `startup` builds: the two routers, ready to be served.
pub struct Hub {
    pub public: Router,
    pub admin: Router,
    /// The handle the stream's pump listens to.
    pub db: Db,
    pub feed: stream::Feed,
    pump: Option<stream::Pump>,
    github: Option<RealCollector>,
}

impl Hub {
    /// Whether `startup` built the GitHub collector, that is, whether the
    /// GitHub App is set.
    pub fn runs_github(&self) -> bool {
        self.github.is_some()
    }

    /// Starts the stream's ticker and pump, and the GitHub collector's loop
    /// when there is one, on the current runtime. The loop stops when `stop`
    /// turns true. Call it once.
    pub fn start_background(&mut self, stop: watch::Receiver<bool>) {
        if let Some(pump) = self.pump.take() {
            stream::spawn(pump);
        }
        if let Some(collector) = self.github.take() {
            tokio::spawn(github_collector::run_loop(
                collector,
                stream::SystemClock,
                stop,
            ));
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
    // The list of services stays empty until the registry is read (P1-04).
    let github = match secrets.github_app() {
        Some(app) => {
            tracing::info!("the GitHub App is set: the GitHub collector runs");
            Some(GitHubCollector::new(
                RestGitHub::new(HttpsTransport::new(app.clone())),
                db.clone(),
                Vec::new(),
            ))
        }
        None => {
            tracing::warn!("the GitHub App is not set: the GitHub collector does not run");
            None
        }
    };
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
        github,
    })
}
