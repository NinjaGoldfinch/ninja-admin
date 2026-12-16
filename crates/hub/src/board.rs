//! The deploy board (P1-05).
//!
//! The hub works out one row per configured service from snapshots it already
//! stores, and makes no GitHub call of its own. A row is stored under the
//! source `board`, the key `deploys/{service name}` and the stream topic
//! `deploys`, so the stream carries it. `GET /api/deploys` returns the same
//! stored bodies.
//!
//! A row's body is a pure function of the service's registry entry and of the
//! bodies of its input rows (`release/{repo}`, `statuses/{repo}` and
//! `deployments/{repo}/{env}` of `github`, and `service/{name}` of `contract`).
//! It holds no time and no counter, so unchanged inputs give a byte-identical
//! body, `Db::put_snapshot` does not count it as a change, and the stream sends
//! no event. The row's `fetched_at_ms` is the oldest fetch time among the
//! service's own GitHub inputs, so a row goes stale with its oldest input.
//!
//! Each stored body also holds `offers` (P2-04): one entry for each configured
//! environment among `staging` and `prod`, in that order, saying whether a
//! deploy of the latest release is allowed now and, if not, the refusal name.
//! It is [`deploy_checks::check`] over the same inputs, with the step-up
//! treated as fresh (the button asks for it at the click) and no break-glass
//! text, so it makes no GitHub call and holds no time. It is a preview: the
//! `POST /api/deploys` stays the real check, and reads the tag's statuses live.
//!
//! Every rule needs all of its inputs. Anything unknown gives no mark, never a
//! false one. The board never reads the `error` column, and no URL, error
//! text, header or token reaches a body or a log line.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::collectors::contract::{self, Liveness, ServiceView};
use crate::collectors::github::{self, ReleaseStatuses};
use crate::db::{Db, Snapshot};
use crate::deploy_checks::{self, Refusal};
use crate::registry::Service;
use crate::sources::github::{DeploymentState, DeploymentView, Release, StatusState, live_entry};
use crate::stream::Clock;

/// The `source` column of the board's rows.
pub const SOURCE: &str = "board";

/// The prefix of a board row's key: `deploys/{service name}`.
pub const KEY_PREFIX: &str = "deploys/";

/// The environment `ngf-deploy` and `deploy.yml` call staging.
pub const STAGING: &str = "staging";

/// The environment `ngf-deploy` and `deploy.yml` call production.
pub const PROD: &str = "prod";

/// How often the board is derived again whatever changed, so a row's fetch
/// time follows quiet re-fetches of its inputs. It is an internal re-derive
/// time with no outside call, not a collection interval.
pub const REFRESH: Duration = Duration::from_secs(15);

/// The key of one service's row.
pub fn key_of(service: &str) -> String {
    format!("{KEY_PREFIX}{service}")
}

/// The latest release, and whether it passed the staging smoke test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatestRelease {
    pub tag: String,
    pub staging_smoke: Option<StatusState>,
}

/// What is live in staging. A `sha` is copied as given: 40 or 64 characters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Staging {
    pub version: String,
    pub sha: String,
    pub smoke: Option<StatusState>,
}

/// What is live in production.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Production {
    pub version: String,
    pub sha: String,
}

/// A deployment that has not finished.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InProgress {
    pub environment: String,
    pub version: Option<String>,
    pub state: DeploymentState,
}

/// One row of the board, which is also the body of one stored row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployRow {
    pub service: String,
    pub repo: String,
    pub latest_release: Option<LatestRelease>,
    pub staging: Option<Staging>,
    pub production: Option<Production>,
    pub in_progress: Vec<InProgress>,
    /// The version the contract status reports, exactly as reported.
    pub contract_version: Option<String>,
    pub behind: bool,
    pub mismatch: bool,
}

/// What one environment offers: whether a deploy of the latest release would
/// pass the hub's checks now. `refusal` is `None` when it would.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Offer {
    pub environment: String,
    /// The latest release's tag, or `None` when there is none.
    pub version: Option<String>,
    pub refusal: Option<Refusal>,
}

/// The stored body of one board row: the row and what each environment offers.
/// `DeployRow` is flattened, so a reader of `DeployRow` ignores `offers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BoardRow {
    #[serde(flatten)]
    pub row: DeployRow,
    pub offers: Vec<Offer>,
}

/// The stored rows the board reads, by source and key. Only rows with a body
/// are kept: the `error` column is never read.
#[derive(Debug, Default)]
pub struct Inputs {
    rows: HashMap<(String, String), (String, i64)>,
}

impl Inputs {
    pub fn from_snapshots(rows: Vec<Snapshot>) -> Inputs {
        let mut map = HashMap::new();
        for r in rows {
            if r.source != github::SOURCE && r.source != contract::SOURCE {
                continue;
            }
            if let (Some(body), Some(at)) = (r.body, r.fetched_at_ms) {
                map.insert((r.source, r.key), (body, at));
            }
        }
        Inputs { rows: map }
    }
}

/// Reads typed values out of [`Inputs`], notes the oldest GitHub fetch time and
/// the bodies that did not parse.
struct Reader<'a> {
    inputs: &'a Inputs,
    oldest: Option<i64>,
    /// Key and body of each row that did not parse.
    bad: &'a mut Vec<(String, String)>,
}

impl Reader<'_> {
    fn read<T: DeserializeOwned>(&mut self, source: &str, key: &str) -> Option<T> {
        let (body, at) = self
            .inputs
            .rows
            .get(&(source.to_string(), key.to_string()))?;
        if source == github::SOURCE {
            self.oldest = Some(self.oldest.map_or(*at, |o| o.min(*at)));
        }
        match serde_json::from_str(body) {
            Ok(v) => Some(v),
            Err(_) => {
                self.bad.push((format!("{source}/{key}"), body.clone()));
                None
            }
        }
    }
}

/// The version and sha of the live entry, by the rule of `ngf-deploy`.
fn live(views: &[DeploymentView]) -> Option<(String, String)> {
    let v = &views[live_entry(views)?];
    Some((v.job.as_ref()?.version.clone()?, v.deployment.sha.clone()))
}

fn running(state: DeploymentState) -> bool {
    matches!(
        state,
        DeploymentState::Queued
            | DeploymentState::Waiting
            | DeploymentState::Pending
            | DeploymentState::InProgress
    )
}

/// A version as `healthy` in ninja-actions' `infra/deploy.sh` compares it: at
/// most one leading `v` removed, then exact text. A service reports `0.1.0`
/// where the tag is `v0.1.0`. Only the mismatch rule uses it; `behind`
/// compares tags exactly. No version is parsed as semver.
fn bare(version: &str) -> &str {
    version.strip_prefix('v').unwrap_or(version)
}

/// Works out one service's row, and the oldest fetch time of its GitHub
/// inputs. Pure: the same registry entry and inputs give the same row.
pub fn derive_row(
    service: &Service,
    inputs: &Inputs,
    bad: &mut Vec<(String, String)>,
) -> (BoardRow, Option<i64>) {
    let repo = &service.repo;
    let envs: &[String] = service.deploy.as_ref().map_or(&[], |d| &d.environments);
    let mut r = Reader {
        inputs,
        oldest: None,
        bad,
    };
    let release: Option<Release> = r
        .read::<Option<Release>>(github::SOURCE, &format!("release/{repo}"))
        .flatten();
    let statuses: Vec<ReleaseStatuses> = r
        .read(github::SOURCE, &format!("statuses/{repo}"))
        .unwrap_or_default();
    let views: Vec<(&String, Option<Vec<DeploymentView>>)> = envs
        .iter()
        .map(|e| {
            (
                e,
                r.read(github::SOURCE, &format!("deployments/{repo}/{e}")),
            )
        })
        .collect();
    let view: Option<ServiceView> = r.read(contract::SOURCE, &format!("service/{}", service.name));
    let oldest = r.oldest;

    let smoke_of = |tag: &str| -> Option<StatusState> {
        statuses
            .iter()
            .find(|s| s.tag == tag)
            .and_then(|s| s.staging_smoke.as_ref())
            .map(|c| c.state)
    };
    let live_of = |env: &str| -> Option<(String, String)> {
        views
            .iter()
            .find(|(e, _)| e.as_str() == env)
            .and_then(|(_, v)| v.as_deref())
            .and_then(live)
    };

    let latest_release = release.as_ref().map(|rel| LatestRelease {
        tag: rel.tag.clone(),
        staging_smoke: smoke_of(&rel.tag),
    });
    let staging = live_of(STAGING).map(|(version, sha)| Staging {
        smoke: smoke_of(&version),
        version,
        sha,
    });
    let prod_live = live_of(PROD);
    let production = prod_live
        .clone()
        .map(|(version, sha)| Production { version, sha });

    let mut in_progress = Vec::new();
    for (env, list) in &views {
        for v in list.iter().flatten() {
            if let Some(s) = v.status.as_ref().filter(|s| running(s.state)) {
                in_progress.push(InProgress {
                    environment: (*env).clone(),
                    version: v.job.as_ref().and_then(|j| j.version.clone()),
                    state: s.state,
                });
            }
        }
    }

    // Behind: production is not the latest release, which passed staging.
    // Exact text, no ordering. Judged against the latest release only, because
    // that is all `statuses/{repo}` holds.
    let behind = match (&latest_release, &prod_live) {
        (Some(rel), Some((prod, _))) => {
            envs.iter().any(|e| e == PROD)
                && rel.staging_smoke == Some(StatusState::Success)
                && *prod != rel.tag
        }
        _ => false,
    };

    // Mismatch (the owner agreed on 2026-12-14 that the contract version is
    // compared against any configured environment): the contract version
    // equals no configured environment's live version and no in-progress
    // version, because the service has one `admin_url` and it is not known
    // which environment answers.
    let reported = view
        .as_ref()
        .filter(|v| v.contract && v.state == Liveness::Fresh)
        .and_then(|v| v.status.as_ref())
        .map(|s| s.version.as_str())
        .filter(|v| !v.is_empty());
    let mismatch = match reported {
        Some(reported) if !envs.is_empty() => {
            let lives: Option<Vec<String>> = envs.iter().map(|e| live_of(e).map(|l| l.0)).collect();
            lives.is_some_and(|lives| {
                let known = lives
                    .iter()
                    .map(String::as_str)
                    .chain(in_progress.iter().filter_map(|p| p.version.as_deref()));
                let mut known = known.map(bare);
                !known.any(|v| v == bare(reported))
            })
        }
        _ => false,
    };

    let row = DeployRow {
        service: service.name.clone(),
        repo: repo.clone(),
        latest_release,
        staging,
        production,
        in_progress,
        contract_version: view.and_then(|v| v.status).map(|s| s.version),
        behind,
        mismatch,
    };
    let offers = offers(service, &row, &statuses);
    (BoardRow { row, offers }, oldest)
}

/// One offer for each configured environment among `staging` and `prod`.
fn offers(service: &Service, row: &DeployRow, statuses: &[ReleaseStatuses]) -> Vec<Offer> {
    let Some(deploy) = service.deploy.as_ref() else {
        return Vec::new();
    };
    let version = row.latest_release.as_ref().map(|r| r.tag.as_str());
    [STAGING, PROD]
        .into_iter()
        .filter(|e| deploy.environments.iter().any(|c| c == e))
        .map(|environment| {
            let req = deploy_checks::Request {
                environment,
                version: version.unwrap_or(""),
                step_up_fresh: true,
                break_glass: None,
            };
            Offer {
                environment: environment.to_string(),
                version: version.map(str::to_string),
                refusal: deploy_checks::check(service, row, statuses, &req).err(),
            }
        })
        .collect()
}

/// Derives and stores the board. Cheap to clone.
#[derive(Clone)]
pub struct Deriver {
    db: Db,
    services: Arc<Vec<Service>>,
    /// The bodies that did not parse at the last pass, by key, so one is
    /// logged once and again only after it changed.
    bad: Arc<Mutex<HashMap<String, String>>>,
}

impl Deriver {
    pub fn new(db: Db, services: Vec<Service>) -> Deriver {
        Deriver {
            db,
            services: Arc::new(services),
            bad: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// A deriver that has already stored the board once, so that the rows are
    /// in the stream's first snapshot.
    pub fn started(db: Db, services: Vec<Service>, now_ms: u64) -> Result<Deriver, String> {
        let deriver = Deriver::new(db, services);
        deriver.refresh(now_ms)?;
        Ok(deriver)
    }

    /// Reads every stored input, derives one row per service, stores each and
    /// removes the rows of a service that left the config. It returns whether
    /// anything changed. It blocks: call it in `spawn_blocking`.
    pub fn refresh(&self, now_ms: u64) -> Result<bool, String> {
        let inputs = Inputs::from_snapshots(self.db.all_snapshots()?);
        let now = i64::try_from(now_ms).unwrap_or(i64::MAX);
        let mut bad = Vec::new();
        let mut changed = false;
        let mut keep = Vec::with_capacity(self.services.len());
        for service in self.services.iter() {
            let (row, oldest) = derive_row(service, &inputs, &mut bad);
            let body = serde_json::to_string(&row).map_err(|e| e.to_string())?;
            let key = key_of(&service.name);
            changed |= self
                .db
                .put_snapshot(SOURCE, &key, &body, oldest.unwrap_or(now))?;
            keep.push(key);
        }
        changed |= self.db.prune_snapshots(SOURCE, &keep)? > 0;
        let mut seen = self.bad.lock().unwrap_or_else(|p| p.into_inner());
        for (key, body) in &bad {
            if seen.get(key) != Some(body) {
                tracing::warn!(key = %key, "deploy board: a stored body does not parse, so it counts as missing");
            }
        }
        *seen = bad.into_iter().collect();
        Ok(changed)
    }
}

async fn pass(deriver: &Deriver, now_ms: u64) {
    let d = deriver.clone();
    match tokio::task::spawn_blocking(move || d.refresh(now_ms)).await {
        Ok(Ok(_)) => {}
        Ok(Err(_)) => tracing::warn!("deploy board: a pass failed"),
        Err(_) => tracing::warn!("deploy board: the pass task failed"),
    }
}

/// Derives once, then again on every change to any stored snapshot and every
/// [`REFRESH`], until `stop` turns true or its sender is dropped. A failed pass
/// logs fixed text and the loop goes on. Its own write wakes it once more; that
/// pass changes nothing, so the loop settles.
pub async fn run_loop(deriver: Deriver, clock: impl Clock, mut stop: watch::Receiver<bool>) {
    let mut changes = deriver.db.subscribe_changes();
    loop {
        if *stop.borrow() || stop.has_changed().is_err() {
            return;
        }
        tokio::select! {
            () = pass(&deriver, clock.now_ms()) => {}
            _ = stop.wait_for(|s| *s) => return,
        }
        tokio::select! {
            woke = changes.changed() => {
                if woke.is_err() {
                    return;
                }
            }
            () = tokio::time::sleep(REFRESH) => {}
            _ = stop.wait_for(|s| *s) => return,
        }
    }
}

async fn handler(State(db): State<Db>) -> Response {
    let read = tokio::task::spawn_blocking(move || db.snapshots(SOURCE)).await;
    let Ok(Ok(mut rows)) = read else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "the board is not available",
        )
            .into_response();
    };
    rows.retain(|r| r.key.starts_with(KEY_PREFIX) && r.body.is_some());
    rows.sort_by(|a, b| a.key.cmp(&b.key));
    // The stored bodies are valid JSON that this module wrote: join them as
    // they are, so the text is the same as the stream's.
    let bodies: Vec<&str> = rows.iter().filter_map(|r| r.body.as_deref()).collect();
    let body = format!("{{\"rows\":[{}]}}", bodies.join(","));
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        body,
    )
        .into_response()
}

/// `GET /api/deploys`, for the main listener only.
pub fn router(db: Db) -> Router {
    Router::new()
        .route("/api/deploys", get(handler))
        .with_state(db)
}
