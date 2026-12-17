//! Following a release from its tag to production (P3-04): the preview's
//! `follow` object. It is read only. Its names are the hub's own and Proposed
//! (docs/ARCHITECTURE.md, "Following a release (P3-04)").
//!
//! The follow is for the service's newest `releases` row in state `tagged`. It
//! has up to five stages in this order: `build`, `published`, `staging`,
//! `smoke` and `production`. Each stage has a fixed state name. `build` and
//! `published` are read from GitHub (one run-list read and one release read);
//! the other three come from the board's stored row, with no new read. Nothing
//! is guessed: what a source does not say is `unknown`.
//!
//! The run link is made from the run id with [`crate::dispatch::run_url`],
//! never taken from GitHub. No log line here holds a tag, a commit, a URL or an
//! asset name. This module is a child of [`crate::release`] so that it can use
//! that module's private state.

use super::*;

use crate::board::{self, InProgress, LatestRelease, Production, Staging};
use crate::deploy_checks::Refusal as DeployRefusal;
use crate::sources::github::DeploymentState;

/// How long the two GitHub reads may take together before the stages they feed
/// are `unknown`. It is shorter than `READ_LIMIT` on purpose: that limit
/// bounds the whole preview, so a slow follow read only leaves its stages
/// `unknown` and the preview still answers. With one 20 s limit, a stuck
/// follow read would make the whole preview `github_unavailable`.
const FOLLOW_READ_LIMIT: Duration = Duration::from_secs(10);

/// What is kept once a release is success-final: the run completed with
/// success and the GitHub release is published. Later previews of the same tag
/// make neither read. In memory only: a restart costs one more read of each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalFollow {
    tag: String,
    commit: String,
    assets: Vec<String>,
    assets_cut: bool,
}

/// What the board's stored row says that the follow needs. Every field is
/// optional: a body that does not parse is `unknown` for all three stages.
#[derive(Deserialize, Default)]
struct BoardView {
    #[serde(default)]
    latest_release: Option<LatestRelease>,
    #[serde(default)]
    staging: Option<Staging>,
    #[serde(default)]
    production: Option<Production>,
    #[serde(default)]
    in_progress: Vec<InProgress>,
    #[serde(default)]
    offers: Vec<OfferView>,
}

#[derive(Deserialize)]
struct OfferView {
    environment: String,
    version: Option<String>,
    refusal: Option<String>,
}

/// The state of the run, as far as the page needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunState {
    NotFound,
    Queued,
    Running,
    Success,
    Failed,
    Unknown,
}

impl RunState {
    fn name(self) -> &'static str {
        match self {
            RunState::NotFound => "not_found_yet",
            RunState::Queued => "queued",
            RunState::Running => "running",
            RunState::Success => "success",
            RunState::Failed => "failed",
            RunState::Unknown => "unknown",
        }
    }
}

/// One stage under way.
struct Stage {
    name: &'static str,
    state: &'static str,
    run_url: Option<String>,
    files: Option<(Vec<String>, bool)>,
    version: Option<String>,
    refusal: Option<&'static str>,
}

impl Stage {
    fn new(name: &'static str, state: &'static str) -> Stage {
        Stage {
            name,
            state,
            run_url: None,
            files: None,
            version: None,
            refusal: None,
        }
    }

    fn json(&self) -> Value {
        let mut v = json!({"name": self.name, "state": self.state});
        if let Some(u) = &self.run_url {
            v["run_url"] = json!(u);
        }
        if let Some((files, cut)) = &self.files {
            v["files"] = json!(files);
            v["files_cut"] = json!(cut);
        }
        if let Some(t) = &self.version {
            v["version"] = json!(t);
        }
        if let Some(r) = self.refusal {
            v["refusal"] = json!(r);
        }
        v
    }

    /// A state that a later failure does not make `skipped`.
    fn is_final(&self) -> bool {
        matches!(
            self.state,
            "success" | "failed" | "published" | "live" | "passed" | "refused" | "skipped"
        )
    }
}

/// The newest (highest id) push run of the tag's commit on the tag's own
/// branch name. The query filters too; this is the check that counts.
fn pick_run<'a>(runs: &'a [WorkflowRun], tag: &str, commit: &str) -> Option<&'a WorkflowRun> {
    runs.iter()
        .filter(|r| {
            r.event == "push" && r.head_sha == commit && r.head_branch.as_deref() == Some(tag)
        })
        .max_by_key(|r| r.id)
}

fn run_state(run: &WorkflowRun) -> RunState {
    match run.status.as_str() {
        "queued" | "waiting" | "requested" | "pending" => RunState::Queued,
        "in_progress" => RunState::Running,
        "completed" => match run.conclusion.as_deref() {
            Some("success") => RunState::Success,
            _ => RunState::Failed,
        },
        _ => RunState::Unknown,
    }
}

/// What the two GitHub reads gave.
struct Gh {
    run: RunState,
    run_id: Option<u64>,
    published: &'static str,
    assets: Option<(Vec<String>, bool)>,
}

impl Gh {
    fn unknown() -> Gh {
        Gh {
            run: RunState::Unknown,
            run_id: None,
            published: "unknown",
            assets: None,
        }
    }
}

fn smoke_name(s: Option<StatusState>) -> &'static str {
    match s {
        Some(StatusState::Success) => "passed",
        Some(StatusState::Failure | StatusState::Error) => "failed",
        Some(StatusState::Pending) => "running",
        Some(StatusState::Other) => "unknown",
        None => "waiting",
    }
}

impl Release {
    /// The `follow` object of a service's preview, or `Null` when the service
    /// has no `tagged` row. It never fails: a read that fails is `unknown`.
    pub(super) async fn follow_json(
        &self,
        backend: &dyn Backend,
        service: &Service,
        release: &ReleaseConfig,
    ) -> Value {
        let name = service.name.clone();
        let row = match self.on_db(move |db| db.release_latest_tagged(&name)).await {
            Ok(Some(row)) => row,
            _ => return Value::Null,
        };
        let (tag, commit) = (row.tag, row.commit_id);
        let cached = lock(&self.follow_final)
            .get(&service.name)
            .filter(|f| f.tag == tag && f.commit == commit)
            .cloned();
        let gh = match cached {
            Some(f) => Gh {
                run: RunState::Success,
                run_id: None,
                published: "published",
                assets: Some((f.assets, f.assets_cut)),
            },
            None => {
                let gh = self
                    .follow_reads(backend, service, release, &tag, &commit)
                    .await;
                if gh.run == RunState::Success
                    && gh.published == "published"
                    && let Some((assets, assets_cut)) = gh.assets.clone()
                {
                    lock(&self.follow_final).insert(
                        service.name.clone(),
                        FinalFollow {
                            tag: tag.clone(),
                            commit: commit.clone(),
                            assets,
                            assets_cut,
                        },
                    );
                }
                gh
            }
        };
        let board = self.board_view(&service.name).await;
        let envs: &[String] = service.deploy.as_ref().map_or(&[], |d| &d.environments);
        let has = |e: &str| envs.iter().any(|x| x == e);
        let (has_staging, has_prod) = (has("staging"), has("prod"));
        let link = gh
            .run_id
            .map(|id| crate::dispatch::run_url(&service.repo, id));
        let published_ok = gh.published == "published";

        // Staging, smoke and production, from the board's row.
        let staging_state = match &board {
            None => "unknown",
            Some(b) if b.staging.as_ref().is_some_and(|s| s.version == tag) => "live",
            Some(b)
                if b.in_progress.iter().any(|p| {
                    p.environment == "staging"
                        && p.version.as_deref() == Some(tag.as_str())
                        && !matches!(
                            p.state,
                            DeploymentState::Success
                                | DeploymentState::Inactive
                                | DeploymentState::Failure
                                | DeploymentState::Error
                        )
                }) =>
            {
                "deploying"
            }
            Some(_) => "waiting",
        };
        let smoke_state = match &board {
            None => "unknown",
            Some(b) => {
                let s = match (&b.latest_release, &b.staging) {
                    (Some(l), _) if l.tag == tag => l.staging_smoke,
                    (_, Some(s)) if s.version == tag => s.smoke,
                    _ => None,
                };
                smoke_name(s)
            }
        };

        // The build. A service with staging runs its staging deploy and smoke
        // inside the release run, so after publication the run belongs to
        // staging and the build is done.
        let build_state = if has_staging && published_ok {
            "success"
        } else {
            gh.run.name()
        };
        let mut build = Stage::new("build", build_state);
        let mut published = Stage::new("published", gh.published);
        if published_ok {
            published.files = gh.assets.clone();
        }
        let mut staging = Stage::new("staging", staging_state);
        staging.version = Some(tag.clone());
        let mut smoke = Stage::new("smoke", smoke_state);
        if has_staging && published_ok && gh.run == RunState::Failed && smoke_state != "failed" {
            // The run ended badly: the first stage that explains it carries
            // the failure. A failed smoke is shown below.
            if staging_state != "live" {
                staging.state = "failed";
                staging.run_url = link.clone();
            } else {
                build.state = "failed";
            }
        }
        if smoke.state == "failed" {
            smoke.run_url = link.clone();
        }
        if build.state == "failed" {
            build.run_url = link.clone();
        }
        let mut production = Stage::new("production", "unknown");
        production.version = Some(tag.clone());
        if let Some(b) = &board {
            if b.production.as_ref().is_some_and(|p| p.version == tag) {
                production.state = "live";
            } else if let Some(o) = b
                .offers
                .iter()
                .find(|o| o.environment == board::PROD && o.version.as_deref() == Some(&tag))
            {
                match o.refusal.as_deref() {
                    None => production.state = "ready",
                    Some(r) => {
                        if let Some(known) = DeployRefusal::ALL.iter().find(|k| k.name() == r) {
                            production.state = "refused";
                            production.refusal = Some(known.name());
                        }
                    }
                }
            } else {
                // The board has a row, but its offer is still for an earlier
                // release: it has not caught up with this tag yet.
                production.state = "waiting";
            }
        }

        let mut stages = vec![build, published];
        if has_staging {
            stages.push(staging);
            stages.push(smoke);
        }
        if has_prod {
            stages.push(production);
        }
        // A failure leaves the stages after it that have no final answer
        // `skipped`.
        if let Some(first) = stages.iter().position(|s| s.state == "failed") {
            for s in &mut stages[first + 1..] {
                if !s.is_final() {
                    s.state = "skipped";
                    s.run_url = None;
                    s.refusal = None;
                }
            }
        }
        json!({
            "tag": tag,
            "commit": commit,
            "stages": stages.iter().map(Stage::json).collect::<Vec<_>>(),
        })
    }

    /// The run list and the GitHub release of the tag, read together.
    async fn follow_reads(
        &self,
        backend: &dyn Backend,
        service: &Service,
        release: &ReleaseConfig,
        tag: &str,
        commit: &str,
    ) -> Gh {
        let repo = service.repo.as_str();
        let both = async {
            tokio::join!(
                timed(
                    "workflow_runs",
                    "/repos/{owner}/{repo}/actions/workflows/{workflow}/runs",
                    backend.workflow_runs(repo, &release.workflow, commit)
                ),
                timed(
                    "release_by_tag",
                    "/repos/{owner}/{repo}/releases/tags/{tag}",
                    backend.release_by_tag(repo, tag)
                ),
            )
        };
        let Ok((runs, rel)) = tokio::time::timeout(FOLLOW_READ_LIMIT, both).await else {
            return Gh::unknown();
        };
        let (run, run_id) = match &runs {
            Err(_) => (RunState::Unknown, None),
            Ok(list) => match pick_run(list, tag, commit) {
                None => (RunState::NotFound, None),
                Some(r) => (run_state(r), Some(r.id)),
            },
        };
        let (published, assets) = match rel {
            Err(_) => ("unknown", None),
            Ok(None) => ("not_found_yet", None),
            Ok(Some(r)) if r.tag_name != tag => ("not_found_yet", None),
            Ok(Some(r)) if r.draft => ("draft", None),
            Ok(Some(r)) if r.assets.is_empty() => ("no_assets", None),
            Ok(Some(r)) => ("published", Some((r.assets, r.assets_cut))),
        };
        Gh {
            run,
            run_id,
            published,
            assets,
        }
    }

    /// The board's stored row of the service, or `None` when there is none or
    /// it does not parse.
    async fn board_view(&self, service: &str) -> Option<BoardView> {
        let key = board::key_of(service);
        let snap = self
            .on_db(move |db| db.snapshot(board::SOURCE, &key))
            .await
            .ok()??;
        serde_json::from_str(snap.body.as_deref()?).ok()
    }
}
