//! The hub: config, secrets, one SQLite file and two routers.

pub mod admin;
pub mod audit;
pub mod auth;
pub mod base64;
pub mod board;
pub mod build_info;
pub mod bump_edit;
pub mod collectors;
pub mod config;
pub mod db;
pub mod deploy_checks;
pub mod dispatch;
pub mod notify;
pub mod registry;
pub mod release;
pub mod release_rules;
pub mod routes;
pub mod secrets;
pub mod signing;
pub mod sources;
pub mod storage;
pub mod stream;
pub mod traffic;
pub mod trends;
pub mod version_file;
pub mod web;

use std::sync::Arc;

use axum::Router;
use tokio::sync::watch;

use crate::collectors::cloudflare::{self as cloudflare_collector, CloudflareCollector};
use crate::collectors::contract::{self as contract_collector, ContractPoller, Entry};
use crate::collectors::github::{self as github_collector, GitHubCollector, ServiceRepo};
use crate::collectors::hosts::{self as hosts_collector, HostsCollector};
use crate::config::Config;
use crate::db::Db;
use crate::registry::{Service, service_token_var};
use crate::secrets::{CLOUDFLARE_TOKEN_VAR, DISCORD_WEBHOOK_VAR, READ_TOKEN_VAR, Secrets};
use crate::sources::cloudflare_http::HttpCloudflare;
use crate::sources::contract_http::HttpContractService;
use crate::sources::github_rest::RestGitHub;
use crate::sources::https::HttpsTransport;
use crate::sources::ingest_http::HttpIngest;
use crate::sources::service::ContractTarget;

/// The collector `startup` builds when the GitHub App is set.
type RealCollector = GitHubCollector<RestGitHub<Arc<HttpsTransport>>>;

/// The poller `startup` builds when the config has a service.
type RealPoller = ContractPoller<HttpContractService>;

/// The collector `startup` builds when the config has `[ingest]`.
type RealHosts = HostsCollector<HttpIngest>;

/// The collector `startup` builds when `[cloudflare]` and its token are set.
type RealCloudflare = CloudflareCollector<HttpCloudflare>;

/// What `startup` builds: the two routers, ready to be served.
pub struct Hub {
    pub public: Router,
    pub admin: Router,
    /// The handle the stream's pump listens to.
    pub db: Db,
    pub feed: stream::Feed,
    /// The dispatcher and the follower of deploy runs.
    pub dispatch: Arc<dispatch::Dispatch>,
    pub release: Arc<release::Release>,
    /// The sign-in state, when `[auth]` is set.
    pub auth: Option<Arc<auth::Auth>>,
    discord: Option<notify::Sender>,
    board: Option<board::Deriver>,
    pump: Option<stream::Pump>,
    github: Option<RealCollector>,
    contract: Option<RealPoller>,
    hosts: Option<RealHosts>,
    cloudflare: Option<RealCloudflare>,
}

impl Hub {
    /// Whether `startup` built the GitHub collector, that is, whether the
    /// GitHub App is set.
    pub fn runs_github(&self) -> bool {
        self.github.is_some()
    }

    /// Whether `startup` built the contract poller, that is, whether the config
    /// has at least one service.
    pub fn runs_contract(&self) -> bool {
        self.contract.is_some()
    }

    /// Whether `startup` built the hosts collector, that is, whether the config
    /// has an `[ingest]` table.
    pub fn runs_hosts(&self) -> bool {
        self.hosts.is_some()
    }

    /// Whether `startup` built the Cloudflare collector, that is, whether the
    /// config has `[cloudflare]` and the token variable is set.
    pub fn runs_cloudflare(&self) -> bool {
        self.cloudflare.is_some()
    }

    /// How many zones the Cloudflare request collector reads: 0 when it does
    /// not run.
    pub fn cloudflare_zones(&self) -> usize {
        self.cloudflare
            .as_ref()
            .map_or(0, CloudflareCollector::zone_count)
    }

    /// Whether `startup` built the Discord sender, that is, whether the
    /// webhook variable is set.
    pub fn runs_discord(&self) -> bool {
        self.discord.is_some()
    }

    /// The services the GitHub collector was given, `None` when it does not
    /// run.
    pub fn github_services(&self) -> Option<&[ServiceRepo]> {
        self.github.as_ref().map(GitHubCollector::services)
    }

    /// Starts the stream's ticker and pump, and the GitHub collector's loop
    /// when there is one, on the current runtime. The loop stops when `stop`
    /// turns true. Call it once.
    pub fn start_background(&mut self, stop: watch::Receiver<bool>) {
        if let Some(auth) = self.auth.clone() {
            tokio::spawn(auth::run_sweep(auth, stop.clone()));
        }
        if let Some(pump) = self.pump.take() {
            stream::spawn(pump);
        }
        if let Some(sender) = self.discord.take() {
            tokio::spawn(notify::run_sender(Arc::new(sender), stop.clone()));
        }
        if self.dispatch.has_backend() {
            tokio::spawn(dispatch::run_follower(self.dispatch.clone(), stop.clone()));
        }
        if self.release.has_backend() {
            tokio::spawn(release::run_follower(self.release.clone(), stop.clone()));
        }
        if let Some(deriver) = self.board.take() {
            tokio::spawn(board::run_loop(deriver, stream::SystemClock, stop.clone()));
        }
        if let Some(collector) = self.github.take() {
            tokio::spawn(github_collector::run_loop(
                collector,
                stream::SystemClock,
                stop.clone(),
            ));
        }
        if let Some(poller) = self.contract.take() {
            tokio::spawn(contract_collector::run_loop(
                poller,
                stream::SystemClock,
                contract_collector::Intervals::default(),
                stop.clone(),
            ));
        }
        if let Some(collector) = self.hosts.take() {
            tokio::spawn(hosts_collector::run_loop(
                collector,
                stream::SystemClock,
                hosts_collector::Intervals::default(),
                stop.clone(),
            ));
        }
        if let Some(collector) = self.cloudflare.take() {
            tokio::spawn(cloudflare_collector::run_loop(
                collector,
                stream::SystemClock,
                cloudflare_collector::Intervals::default(),
                stop,
            ));
        }
    }
}

/// Opens the database and builds both routers. It logs no secret.
pub fn startup(config: &Config, secrets: &Secrets) -> Result<Hub, String> {
    startup_with(
        config,
        secrets,
        Arc::new(stream::SystemClock),
        Arc::new(auth::random::SystemRandom::new()),
    )
}

/// [`startup`] with the clock and the random source given, so a test needs
/// neither waiting nor real randomness.
pub fn startup_with(
    config: &Config,
    secrets: &Secrets,
    clock: Arc<dyn stream::Clock>,
    random: Arc<dyn auth::random::Random>,
) -> Result<Hub, String> {
    let backend = secrets
        .github_app()
        .map(|app| Arc::new(dispatch::RealBackend::new(app.clone())) as Arc<dyn dispatch::Backend>);
    startup_with_backend(config, secrets, clock, random, backend)
}

/// The one read transport of the hub's GitHub App: the collector and the
/// release preview share it, so they share the installation token and the ETag
/// store. Write tokens never go through it.
fn github_transport(secrets: &Secrets) -> Option<Arc<HttpsTransport>> {
    secrets
        .github_app()
        .map(|app| Arc::new(HttpsTransport::new(app.clone())))
}

/// [`startup_with`] with the GitHub backend of the dispatcher given (`None`
/// for none), so a test needs no network. The collector is still built from
/// the secrets alone.
pub fn startup_with_backend(
    config: &Config,
    secrets: &Secrets,
    clock: Arc<dyn stream::Clock>,
    random: Arc<dyn auth::random::Random>,
    backend: Option<Arc<dyn dispatch::Backend>>,
) -> Result<Hub, String> {
    let transport = github_transport(secrets);
    let release_backend = secrets.github_app().zip(transport.clone()).map(|(app, t)| {
        Arc::new(release::RealBackend::new(t, app.clone())) as Arc<dyn release::Backend>
    });
    build(
        config,
        secrets,
        clock,
        random,
        backend,
        release_backend,
        transport,
    )
}

/// [`startup_with_backend`] with the release backend given too.
pub fn startup_with_backends(
    config: &Config,
    secrets: &Secrets,
    clock: Arc<dyn stream::Clock>,
    random: Arc<dyn auth::random::Random>,
    backend: Option<Arc<dyn dispatch::Backend>>,
    release_backend: Option<Arc<dyn release::Backend>>,
) -> Result<Hub, String> {
    let transport = github_transport(secrets);
    build(
        config,
        secrets,
        clock,
        random,
        backend,
        release_backend,
        transport,
    )
}

fn build(
    config: &Config,
    secrets: &Secrets,
    clock: Arc<dyn stream::Clock>,
    random: Arc<dyn auth::random::Random>,
    backend: Option<Arc<dyn dispatch::Backend>>,
    release_backend: Option<Arc<dyn release::Backend>>,
    transport: Option<Arc<HttpsTransport>>,
) -> Result<Hub, String> {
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
    let entries = entries(&config.services, secrets)?;
    let github = match transport {
        Some(t) => {
            tracing::info!("the GitHub App is set: the GitHub collector runs");
            Some(GitHubCollector::new(
                RestGitHub::new(t),
                db.clone(),
                registry::service_repos(&config.services),
            ))
        }
        None => {
            tracing::warn!("the GitHub App is not set: the GitHub collector does not run");
            None
        }
    };
    let now_ms = stream::Clock::now_ms(&stream::SystemClock);
    let board = board::Deriver::started(db.clone(), config.services.clone(), now_ms)?;
    let contract = if entries.is_empty() {
        // No service: rows left from an earlier config go.
        if let Err(e) = db.prune_snapshots(contract_collector::SOURCE, &[]) {
            tracing::error!(error = %e, "cannot prune old service snapshots");
        }
        None
    } else {
        let with_contract = entries.iter().filter(|e| e.target.is_some()).count();
        tracing::info!(
            services = entries.len(),
            with_contract,
            "the contract poller runs"
        );
        Some(ContractPoller::new(
            HttpContractService::new(),
            db.clone(),
            entries,
            now_ms,
        ))
    };
    let hosts = match &config.ingest {
        Some(ingest) => {
            tracing::info!("the hosts collector runs");
            Some(HostsCollector::new(
                HttpIngest::new(ingest.url.clone()),
                db.clone(),
                &config.services,
                now_ms,
            ))
        }
        None => {
            tracing::warn!("[ingest] is not set: the hosts collector does not run");
            if let Err(e) = db.prune_snapshots(hosts_collector::SOURCE, &[]) {
                tracing::error!(error = %e, "cannot prune old host snapshots");
            }
            None
        }
    };
    let cloudflare = match (&config.cloudflare, secrets.cloudflare_token()) {
        (Some(cfg), Some(token)) => {
            tracing::info!("the Cloudflare collector runs");
            let collector = CloudflareCollector::new(
                HttpCloudflare::new(token.clone()),
                db.clone(),
                cfg.account_id.clone(),
            )
            .with_zones(cfg.zones.clone());
            if cfg.zones.is_empty() {
                tracing::info!("no zones are set: the Cloudflare request collector does not run");
                // The R2 snapshot stays; a leftover zone snapshot goes.
                let keep = [cloudflare_collector::KEY.to_string()];
                if let Err(e) = db.prune_snapshots(cloudflare_collector::SOURCE, &keep) {
                    tracing::error!(error = %e, "cannot prune old Cloudflare snapshots");
                }
            } else {
                tracing::info!(
                    zones = cfg.zones.len(),
                    "the Cloudflare request collector reads zones"
                );
            }
            Some(collector)
        }
        (table, token) => {
            match (table.is_some(), token.is_some()) {
                (true, false) => tracing::warn!(
                    "{CLOUDFLARE_TOKEN_VAR} is not set: the Cloudflare collector does not run"
                ),
                (false, true) => {
                    tracing::warn!("[cloudflare] is not set: the Cloudflare collector does not run")
                }
                _ => tracing::info!("Cloudflare is not set: the Cloudflare collector does not run"),
            }
            // The rollups stay; the snapshot of a collector that is off goes.
            if let Err(e) = db.prune_snapshots(cloudflare_collector::SOURCE, &[]) {
                tracing::error!(error = %e, "cannot prune old Cloudflare snapshots");
            }
            None
        }
    };
    let (feed, pump) = stream::open(db.clone(), stream::Intervals::default(), now_ms)?;
    let clock_for_audit = clock.clone();
    let trends = Arc::new(trends::Trends::new(
        db.clone(),
        clock.clone(),
        config
            .cloudflare
            .as_ref()
            .map(|c| c.zones.iter().map(|z| z.id.clone()).collect())
            .unwrap_or_default(),
    ));
    let wake = Arc::new(tokio::sync::Notify::new());
    let discord = match secrets.discord_webhook() {
        Some(webhook) => {
            tracing::info!("Discord lines are on");
            Some(notify::Sender::new(
                db.clone(),
                webhook.clone(),
                clock.clone(),
                wake.clone(),
            ))
        }
        None => {
            tracing::info!("{DISCORD_WEBHOOK_VAR} is not set: no Discord lines");
            None
        }
    };
    let dispatch = dispatch::Dispatch::with_lines(
        db.clone(),
        clock.clone(),
        config.services.clone(),
        backend,
        discord.is_some().then_some(wake),
    );
    let live = dispatch.resume(now_ms)?;
    if live > 0 {
        tracing::info!(live, "following deploy runs left from before the stop");
    }
    let tagger = config.release_signing.as_ref().map(|c| c.tagger());
    if secrets.signing_key_set() != tagger.is_some() {
        tracing::warn!("releases need both the signing key variable and [release_signing]");
    }
    let release = release::Release::new(
        db.clone(),
        clock.clone(),
        config.services.clone(),
        release_backend,
        secrets.signing_key(),
        tagger,
    );
    let unsure = release.resume(now_ms)?;
    if unsure > 0 {
        tracing::info!(unsure, "looking for tags left unsure by the stop");
    }
    let auth = match &config.auth {
        Some(cfg) => {
            let a = Arc::new(auth::Auth::new(
                cfg,
                db.clone(),
                clock,
                random,
                secrets.setup_code_digest(),
            ));
            a.log_state();
            Some(a)
        }
        None => {
            tracing::warn!("[auth] is not set: every /api request will be refused");
            None
        }
    };
    let audit = Arc::new(audit::Audit::new(db.clone(), clock_for_audit));
    let mut public = routes::public_router(db.clone())
        .merge(stream::router(feed.clone()))
        .merge(board::router(db.clone()))
        .merge(trends::router(trends));
    let mut writes = audit::Writes::new();
    if let Some(a) = &auth {
        let (routes, declared) = auth::router(a.clone());
        public = public.merge(routes).merge(audit::router(audit.clone()));
        writes.merge(declared);
        let (routes, declared) = dispatch::router(dispatch.clone());
        public = public.merge(routes);
        writes.merge(declared);
        let (routes, declared) = release::router(release.clone());
        public = public.merge(routes);
        writes.merge(declared);
    }
    // The last layer, over everything merged, so no later route escapes it.
    let public = public.layer(axum::middleware::from_fn_with_state(
        auth::Guard::new(auth.clone(), audit, writes),
        auth::guard,
    ));
    Ok(Hub {
        public,
        auth,
        admin: routes::admin_router(db.clone(), secrets.tokens()),
        db,
        feed,
        dispatch,
        release,
        discord,
        board: Some(board),
        pump: Some(pump),
        github,
        contract,
        hosts,
        cloudflare,
    })
}

/// The poller's entries: each service, with a target when it has an
/// `admin_url`. The target holds that service's own token only. A service
/// with an `admin_url` and no token is an error that names the variable.
fn entries(services: &[Service], secrets: &Secrets) -> Result<Vec<Entry>, String> {
    services
        .iter()
        .map(|service| {
            let target = match &service.admin_url {
                None => None,
                Some(url) => {
                    let token = secrets
                        .service_token(&service.name)
                        .cloned()
                        .ok_or_else(|| {
                            format!(
                                "{}: is not set, but the service has an admin_url",
                                service_token_var(&service.name)
                            )
                        })?;
                    Some(ContractTarget::new(
                        service.name.clone(),
                        url.clone(),
                        Some(token),
                    ))
                }
            };
            Ok(Entry {
                service: service.clone(),
                target,
            })
        })
        .collect()
}
