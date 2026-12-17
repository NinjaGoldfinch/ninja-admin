//! Deploy checks (P2-02): pure, so no database, no fake and no network.

use hub::board::{DeployRow, InProgress, LatestRelease, Production, Staging};
use hub::collectors::github::ReleaseStatuses;
use hub::config::Config;
use hub::deploy_checks::{
    Allowed, BREAK_GLASS_MAX, BREAK_GLASS_MIN, Gate, Refusal, Request, check, is_main_build,
    is_release_tag,
};
use hub::registry::Service;
use hub::sources::github::{CommitStatus, DeploymentState, StatusState};

const BASE: &str = "[server]\nlisten = \"127.0.0.1:1\"\nadmin_listen = \"127.0.0.1:2\"\n[storage]\ndatabase = \"x.db\"\n";
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const MARK: &str = "marker-reason-zq7-text";

fn svc(deploy: &str) -> Service {
    let text = format!("{BASE}\n[[service]]\nname = \"svc\"\nrepo = \"O/svc\"\n{deploy}\n");
    Config::parse(&text, "t.toml").unwrap().services.remove(0)
}

fn both() -> Service {
    svc("deploy = { workflow = \"deploy.yml\", environments = [\"staging\", \"prod\"] }")
}

fn prod_only() -> Service {
    svc("deploy = { workflow = \"deploy.yml\", environments = [\"prod\"] }")
}

fn row() -> DeployRow {
    DeployRow {
        service: "svc".into(),
        repo: "O/svc".into(),
        latest_release: None,
        staging: None,
        production: None,
        in_progress: vec![],
        contract_version: None,
        behind: false,
        mismatch: false,
    }
}

fn status(state: StatusState) -> CommitStatus {
    CommitStatus {
        context: "c".into(),
        state,
        updated_at: "2026-01-01T00:00:00Z".into(),
    }
}

fn rs(tag: &str, smoke: Option<StatusState>, deployed: Option<StatusState>) -> ReleaseStatuses {
    ReleaseStatuses {
        tag: tag.into(),
        sha: SHA.into(),
        staging_smoke: smoke.map(status),
        prod_deployed: deployed.map(status),
    }
}

fn run(env: &str, version: Option<&str>) -> InProgress {
    InProgress {
        environment: env.into(),
        version: version.map(Into::into),
        state: DeploymentState::InProgress,
    }
}

fn req<'a>(env: &'a str, v: &'a str, fresh: bool, bg: Option<&'a str>) -> Request<'a> {
    Request {
        environment: env,
        version: v,
        step_up_fresh: fresh,
        break_glass: bg,
    }
}

fn gate(r: Result<Allowed, Refusal>) -> Gate {
    r.unwrap().gate
}

fn staging_live(v: &str) -> Staging {
    Staging {
        version: v.into(),
        sha: SHA.into(),
        smoke: None,
    }
}

fn prod_live(v: &str) -> Production {
    Production {
        version: v.into(),
        sha: SHA.into(),
    }
}

const V: &str = "v1.2.3";
const GOOD: &str = "the host is down and the fix cannot wait";

fn passed() -> Vec<ReleaseStatuses> {
    vec![rs(V, Some(StatusState::Success), None)]
}

fn unpassed() -> Vec<ReleaseStatuses> {
    vec![rs(V, Some(StatusState::Failure), None)]
}

// Box 1

#[test]
fn already_live_in_that_environment() {
    let mut r = row();
    r.staging = Some(staging_live(V));
    r.production = Some(prod_live(V));
    let s = both();
    assert_eq!(
        check(&s, &r, &[], &req("staging", V, true, None)).unwrap_err(),
        Refusal::AlreadyLive
    );
    assert_eq!(
        check(&s, &r, &passed(), &req("prod", V, true, None)).unwrap_err(),
        Refusal::AlreadyLive
    );
    // Live in staging only: prod is a different question.
    r.production = None;
    assert!(check(&s, &r, &passed(), &req("prod", V, true, None)).is_ok());
}

#[test]
fn unknown_live_version_is_not_a_refusal() {
    assert!(check(&both(), &row(), &[], &req("staging", V, false, None)).is_ok());
}

#[test]
fn run_in_progress_blocks_any_version_in_that_environment() {
    let s = both();
    for v in [Some(V), Some("v9.9.9"), None] {
        let mut r = row();
        r.in_progress = vec![run("staging", v)];
        assert_eq!(
            check(&s, &r, &[], &req("staging", V, true, None)).unwrap_err(),
            Refusal::UnderWay
        );
    }
    let mut r = row();
    r.in_progress = vec![run("prod", Some(V))];
    assert!(check(&s, &r, &[], &req("staging", V, true, None)).is_ok());
}

#[test]
fn break_glass_never_skips_live_or_under_way() {
    let s = both();
    let mut r = row();
    r.production = Some(prod_live(V));
    assert_eq!(
        check(&s, &r, &[], &req("prod", V, true, Some(GOOD))).unwrap_err(),
        Refusal::AlreadyLive
    );
    let mut r = row();
    r.in_progress = vec![run("prod", Some("v0.0.1"))];
    assert_eq!(
        check(&s, &r, &[], &req("prod", V, true, Some(GOOD))).unwrap_err(),
        Refusal::UnderWay
    );
}

// Box 2

#[test]
fn prod_gate_by_staging_smoke_or_prod_deployed() {
    let s = both();
    let r = row();
    let q = req("prod", V, true, None);
    assert_eq!(gate(check(&s, &r, &passed(), &q)), Gate::Passed);
    let rollback = vec![rs(V, None, Some(StatusState::Success))];
    assert_eq!(gate(check(&s, &r, &rollback, &q)), Gate::Passed);
    let mixed = vec![rs(
        V,
        Some(StatusState::Failure),
        Some(StatusState::Success),
    )];
    assert_eq!(gate(check(&s, &r, &mixed, &q)), Gate::Passed);
}

#[test]
fn prod_refused_unless_success() {
    let s = both();
    let r = row();
    for st in [
        Some(StatusState::Failure),
        Some(StatusState::Error),
        Some(StatusState::Pending),
        Some(StatusState::Other),
        None,
    ] {
        let list = vec![rs(V, st, None)];
        assert_eq!(
            check(&s, &r, &list, &req("prod", V, true, None)).unwrap_err(),
            Refusal::NotPassedStaging
        );
    }
}

/// P3-04, box 2: the page offers "Deploy to production" only after staging
/// passed. `board.rs` builds each environment's offer by calling this same
/// `check` with a request like this one (step-up fresh, no break glass), so a
/// prod offer of a service with staging is refused until the staging smoke of
/// that version is a success.
#[test]
fn prod_offer_waits_for_a_staging_smoke_success_of_that_version() {
    let s = both();
    let r = row();
    let offer = |list: &[ReleaseStatuses]| check(&s, &r, list, &req("prod", V, true, None));
    for st in [
        Some(StatusState::Pending),
        Some(StatusState::Failure),
        Some(StatusState::Error),
    ] {
        assert_eq!(
            offer(&[rs(V, st, None)]).unwrap_err(),
            Refusal::NotPassedStaging
        );
    }
    // A success for another version says nothing about this one.
    assert_eq!(
        offer(&[rs("v9.9.9", Some(StatusState::Success), None)]).unwrap_err(),
        Refusal::StatusesUnknown
    );
    assert_eq!(
        gate(offer(&[rs(V, Some(StatusState::Success), None)])),
        Gate::Passed
    );
}

#[test]
fn prod_with_no_entry_for_the_tag_is_statuses_unknown() {
    let list = vec![rs("v9.9.9", Some(StatusState::Success), None)];
    assert_eq!(
        check(&both(), &row(), &list, &req("prod", V, true, None)).unwrap_err(),
        Refusal::StatusesUnknown
    );
}

#[test]
fn staging_needs_no_gate_and_no_step_up() {
    assert_eq!(
        gate(check(&both(), &row(), &[], &req("staging", V, false, None))),
        Gate::NoGate
    );
}

#[test]
fn no_staging_service_needs_step_up_only() {
    let s = prod_only();
    // Nothing known at all.
    assert_eq!(
        gate(check(&s, &row(), &[], &req("prod", V, true, None))),
        Gate::NoStaging
    );
    assert_eq!(
        check(&s, &row(), &[], &req("prod", V, false, None)).unwrap_err(),
        Refusal::StepUpRequired
    );
    // A row holding a staging value does not change what the registry says.
    let mut r = row();
    r.staging = Some(staging_live("v0.1.0"));
    r.latest_release = Some(LatestRelease {
        tag: V.into(),
        staging_smoke: Some(StatusState::Failure),
    });
    assert_eq!(
        gate(check(&s, &r, &unpassed(), &req("prod", V, true, None))),
        Gate::NoStaging
    );
    // A reason where there is no gate.
    assert_eq!(
        check(&s, &row(), &[], &req("prod", V, true, Some(GOOD))).unwrap_err(),
        Refusal::NoGate
    );
}

#[test]
fn service_with_staging_is_never_no_staging() {
    assert_eq!(
        check(&both(), &row(), &[], &req("prod", V, true, None)).unwrap_err(),
        Refusal::StatusesUnknown
    );
}

#[test]
fn every_prod_deploy_needs_a_fresh_step_up() {
    let s = both();
    let r = row();
    for list in [passed(), vec![rs(V, None, Some(StatusState::Success))]] {
        assert_eq!(
            check(&s, &r, &list, &req("prod", V, false, None)).unwrap_err(),
            Refusal::StepUpRequired
        );
        assert_eq!(
            gate(check(&s, &r, &list, &req("prod", V, true, None))),
            Gate::Passed
        );
    }
    // Not passed: told so first, with no passkey prompt.
    assert_eq!(
        check(&s, &r, &unpassed(), &req("prod", V, false, None)).unwrap_err(),
        Refusal::NotPassedStaging
    );
}

// Box 3

#[test]
fn reasons_table() {
    let table: [(Refusal, &str, &str); 10] = [
        (
            Refusal::NoDeploy,
            "no_deploy",
            "the service has no deploy workflow configured",
        ),
        (
            Refusal::Environment,
            "environment",
            "the environment must be staging or prod, and one the service deploys to",
        ),
        (
            Refusal::Version,
            "version",
            "the version must be a release tag such as v1.2.3",
        ),
        (
            Refusal::AlreadyLive,
            "already_live",
            "already live on that environment; nothing to do",
        ),
        (
            Refusal::UnderWay,
            "under_way",
            "a deploy to that environment is already under way; nothing started",
        ),
        (
            Refusal::NotPassedStaging,
            "not_passed_staging",
            "the version has passed neither staging (staging/smoke) nor prod before (prod/deployed)",
        ),
        (
            Refusal::StatusesUnknown,
            "statuses_unknown",
            "the statuses of that version have not been read",
        ),
        (
            Refusal::NoGate,
            "no_gate",
            "a break-glass reason is only for a production deploy with a staging gate",
        ),
        (
            Refusal::BreakGlassReason,
            "break_glass_reason",
            "a break-glass reason needs 10 to 300 printable characters on one line",
        ),
        (
            Refusal::StepUpRequired,
            "step_up_required",
            "a production deploy needs a fresh step-up check",
        ),
    ];
    assert_eq!(Refusal::ALL.len(), table.len());
    for (i, (r, name, meaning)) in table.iter().enumerate() {
        assert_eq!(Refusal::ALL[i], *r);
        assert_eq!(r.name(), *name);
        assert_eq!(r.meaning(), *meaning);
        assert_eq!(serde_json::to_string(r).unwrap(), format!("\"{name}\""));
        assert!(!r.meaning().contains(['{', '$']));
    }
}

#[test]
fn no_deploy_and_environment_and_order() {
    let none = svc("");
    assert_eq!(
        check(&none, &row(), &[], &req("staging", V, true, None)).unwrap_err(),
        Refusal::NoDeploy
    );
    assert_eq!(
        check(&prod_only(), &row(), &[], &req("staging", V, true, None)).unwrap_err(),
        Refusal::Environment
    );
    assert_eq!(
        check(&both(), &row(), &[], &req("qa", V, true, None)).unwrap_err(),
        Refusal::Environment
    );
    // A bad version with a bad environment: the environment first.
    assert_eq!(
        check(&both(), &row(), &[], &req("qa", "x", true, None)).unwrap_err(),
        Refusal::Environment
    );
}

#[test]
fn main_build_shape() {
    for ok in ["v0.5.0-main.0123456789ab", "v1.2.3-main.a"] {
        assert!(is_main_build(ok), "{ok}");
    }
    for bad in [
        "v0.5.0",
        "v0.5.0-alpha.1",
        "v0.5.0-main",
        "v0.5.0-main.",
        "v0.5.0-main.xyz",
        "v0.5.0-main.ABC",
        "v0.5.0-mainline.1",
        "v0.5.0-rc.1-main.ab",
        "main.ab",
        "latest",
        "",
    ] {
        assert!(!is_main_build(bad), "{bad:?}");
    }
}

#[test]
fn version_shape() {
    for ok in ["v1.2.3", "v0.10.0", "v1.2.3-rc.1"] {
        assert!(is_release_tag(ok), "{ok}");
        assert!(check(&both(), &row(), &[], &req("staging", ok, true, None)).is_ok());
    }
    let long = format!("v1.2.3-{}", "a".repeat(58));
    assert_eq!(long.len(), 65);
    for bad in [
        "",
        " v1.2.3",
        "v1.2.3 ",
        "v1.2.3\n",
        "1.2.3",
        "v1.2",
        "v1.2.3.4",
        "v1..3",
        "v1.2.3-",
        "v1.2.3 to prod",
        "v1.2.3/../x",
        "v1.2.3+build",
        "v\u{ff11}.2.3",
        long.as_str(),
    ] {
        assert!(!is_release_tag(bad), "{bad:?}");
        assert_eq!(
            check(&both(), &row(), &[], &req("staging", bad, true, None)).unwrap_err(),
            Refusal::Version
        );
    }
    assert!(is_release_tag(&format!("v1.2.3-{}", "a".repeat(57))));
}

// Box 4

#[test]
fn break_glass_skips_only_the_staging_rule() {
    let s = both();
    let r = row();
    for list in [unpassed(), vec![], vec![rs("v9.9.9", None, None)]] {
        let padded = format!("  {GOOD}  ");
        match gate(check(&s, &r, &list, &req("prod", V, true, Some(&padded)))) {
            Gate::BreakGlass(reason) => assert_eq!(reason.as_str(), GOOD),
            g => panic!("{g:?}"),
        }
        assert_eq!(
            check(&s, &r, &list, &req("prod", V, false, Some(GOOD))).unwrap_err(),
            Refusal::StepUpRequired
        );
    }
}

#[test]
fn passed_version_drops_the_reason() {
    let g = gate(check(
        &both(),
        &row(),
        &passed(),
        &req("prod", V, true, Some(GOOD)),
    ));
    assert_eq!(g, Gate::Passed);
}

#[test]
fn reason_on_staging_is_no_gate() {
    assert_eq!(
        check(&both(), &row(), &[], &req("staging", V, true, Some(GOOD))).unwrap_err(),
        Refusal::NoGate
    );
}

#[test]
fn reason_rule() {
    let s = both();
    let r = row();
    let try_reason = |t: &str| check(&s, &r, &[], &req("prod", V, true, Some(t)));
    let bad = [
        String::new(),
        "          ".into(),
        "123456789".into(),
        "x".repeat(BREAK_GLASS_MAX + 1),
        "line one\nline two".into(),
        "tab\there now".into(),
        "nul\0 in the text".into(),
        "esc\u{1b}[0m in text".into(),
        "bidi \u{202e}override".into(),
        "line sep \u{2028} here".into(),
        "para sep \u{2029} here".into(),
        "no break\u{a0}space".into(),
        "arabic \u{61c} mark".into(),
        "zero \u{200b} width".into(),
        "\u{feff}leading bom text".into(),
        "word joiner \u{2060} x".into(),
    ];
    for b in &bad {
        assert_eq!(
            try_reason(b).unwrap_err(),
            Refusal::BreakGlassReason,
            "{b:?}"
        );
    }
    for n in [BREAK_GLASS_MIN, BREAK_GLASS_MAX] {
        let t = "x".repeat(n);
        assert!(try_reason(&format!(" {t} ")).is_ok());
    }
    assert!(try_reason(&"\u{e9}".repeat(BREAK_GLASS_MAX)).is_ok());
}

#[test]
fn bad_reason_on_a_live_version_is_the_reason_refusal() {
    let mut r = row();
    r.production = Some(prod_live(V));
    assert_eq!(
        check(&both(), &r, &[], &req("prod", V, true, Some("short"))).unwrap_err(),
        Refusal::BreakGlassReason
    );
}

#[test]
fn live_and_in_progress_is_already_live() {
    let mut r = row();
    r.staging = Some(staging_live(V));
    r.in_progress = vec![run("staging", Some(V))];
    assert_eq!(
        check(&both(), &r, &[], &req("staging", V, true, None)).unwrap_err(),
        Refusal::AlreadyLive
    );
}

#[test]
fn the_reason_never_leaks() {
    let text = format!("{MARK} {MARK}");
    let rq = req("prod", V, true, Some(&text));
    assert!(!format!("{rq:?}").contains(MARK));
    let ok = check(&both(), &row(), &[], &rq);
    let dbg = format!("{ok:?}");
    assert!(dbg.contains("BreakGlassReason(<redacted>)"));
    assert!(!dbg.contains(MARK));
    assert!(!format!("{:?}", ok.unwrap()).contains(MARK));
    let refused = check(&both(), &row(), &[], &req("staging", V, true, Some(&text)));
    assert!(!format!("{refused:?}").contains(MARK));
    for r in Refusal::ALL {
        assert!(!serde_json::to_string(&r).unwrap().contains(MARK));
    }
}

#[test]
fn the_module_is_pure() {
    let src = include_str!("../src/deploy_checks.rs");
    for name in ["tracing", "println!", "eprintln!", "dbg!"] {
        assert!(!src.contains(name), "{name}");
    }
}
