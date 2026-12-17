//! Release rules (P3-01): pure, so no database, no fake and no network.

use hub::config::Config;
use hub::deploy_checks::is_release_tag;
use hub::registry::Service;
use hub::release_rules::{Allowed, Candidate, Refusal, TagPattern, Version, check, stable_tags};
use hub::sources::github::{CheckRun, CommitStatus, RefStatuses, StatusState, Tag};

const BASE: &str = "[server]\nlisten = \"127.0.0.1:1\"\nadmin_listen = \"127.0.0.1:2\"\n[storage]\ndatabase = \"x.db\"\n";

fn svc(extra: &str) -> Service {
    let text = format!("{BASE}\n[[service]]\nname = \"svc\"\nrepo = \"O/svc\"\n{extra}\n");
    Config::parse(&text, "t.toml").unwrap().services.remove(0)
}

fn on() -> Service {
    svc("release = {}")
}

fn c64() -> String {
    "ab".repeat(32)
}

fn c40() -> String {
    "cd".repeat(20)
}

fn tag(name: &str) -> Tag {
    Tag {
        name: name.into(),
        sha: c40(),
    }
}

fn tags(names: &[&str]) -> Vec<Tag> {
    names.iter().map(|n| tag(n)).collect()
}

fn run(name: &str, status: &str, conclusion: Option<&str>) -> CheckRun {
    CheckRun {
        name: name.into(),
        status: status.into(),
        conclusion: conclusion.map(Into::into),
    }
}

fn green(name: &str) -> CheckRun {
    run(name, "completed", Some("success"))
}

fn status(context: &str, state: StatusState) -> CommitStatus {
    CommitStatus {
        context: context.into(),
        state,
        updated_at: "2026-12-16T00:00:00Z".into(),
    }
}

fn statuses(sha: &str, list: Vec<CommitStatus>) -> RefStatuses {
    RefStatuses {
        sha: sha.into(),
        statuses: list,
    }
}

/// What a check is given: everything right unless the test changes it.
struct Case {
    service: Service,
    tags: Vec<Tag>,
    commit: String,
    on_branch: bool,
    runs: Vec<CheckRun>,
    statuses: Vec<CommitStatus>,
    status_sha: Option<String>,
    requested: String,
}

fn case() -> Case {
    Case {
        service: on(),
        tags: tags(&["v1.2.3"]),
        commit: c64(),
        on_branch: true,
        runs: vec![green("check")],
        statuses: vec![],
        status_sha: None,
        requested: "v1.3.0".into(),
    }
}

impl Case {
    fn run(&self) -> Result<Allowed, Refusal> {
        let st = statuses(
            self.status_sha.as_deref().unwrap_or(&self.commit),
            self.statuses.clone(),
        );
        let candidate = Candidate {
            commit: &self.commit,
            on_default_branch: self.on_branch,
            check_runs: &self.runs,
            statuses: &st,
        };
        check(&self.service, &candidate, &self.tags, &self.requested)
    }

    fn refusal(&self) -> Refusal {
        self.run().unwrap_err()
    }
}

// ---- the check passes ----

#[test]
fn a_right_request_is_allowed_with_what_the_signer_needs() {
    let a = case().run().unwrap();
    assert_eq!(a.tag(), "v1.3.0");
    assert_eq!(a.commit(), c64());
    assert_eq!(a.previous(), Some("v1.2.3"));
    assert_eq!(
        a.version(),
        Version {
            major: 1,
            minor: 3,
            patch: 0
        }
    );
    assert!(is_release_tag(a.tag()));
}

#[test]
fn candidates_of_forty_and_of_sixty_four_characters_are_both_allowed() {
    for commit in [c40(), c64()] {
        let c = Case { commit, ..case() };
        assert!(c.run().is_ok());
    }
}

// ---- box 1: the default branch and green checks ----

#[test]
fn a_commit_off_the_default_branch_is_refused() {
    let c = Case {
        on_branch: false,
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::NotOnDefaultBranch);
}

#[test]
fn success_neutral_and_skipped_are_green() {
    let c = Case {
        runs: vec![
            green("a"),
            run("b", "completed", Some("neutral")),
            run("c", "completed", Some("skipped")),
        ],
        statuses: vec![status("s", StatusState::Success)],
        ..case()
    };
    assert!(c.run().is_ok());
}

#[test]
fn every_other_conclusion_is_failed() {
    for conclusion in [
        Some("failure"),
        Some("cancelled"),
        Some("timed_out"),
        Some("action_required"),
        Some("stale"),
        Some("startup_failure"),
        Some("something-new"),
        Some(""),
        Some("SUCCESS"),
        None,
    ] {
        let c = Case {
            runs: vec![green("a"), run("b", "completed", conclusion)],
            ..case()
        };
        assert_eq!(c.refusal(), Refusal::ChecksFailed, "{conclusion:?}");
    }
}

#[test]
fn a_failed_status_is_failed_and_an_unknown_state_is_never_green() {
    for state in [StatusState::Failure, StatusState::Error, StatusState::Other] {
        let c = Case {
            statuses: vec![status("s", state)],
            ..case()
        };
        assert_eq!(c.refusal(), Refusal::ChecksFailed, "{state:?}");
    }
}

#[test]
fn a_run_that_has_not_completed_is_pending() {
    for s in [
        "queued",
        "in_progress",
        "waiting",
        "requested",
        "pending",
        "new-state",
        "",
    ] {
        let c = Case {
            runs: vec![green("a"), run("b", s, None)],
            ..case()
        };
        assert_eq!(c.refusal(), Refusal::ChecksPending, "{s:?}");
    }
}

#[test]
fn a_pending_status_is_pending() {
    let c = Case {
        statuses: vec![status("s", StatusState::Pending)],
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::ChecksPending);
}

#[test]
fn failed_is_told_before_pending() {
    let c = Case {
        runs: vec![
            run("a", "in_progress", None),
            run("b", "completed", Some("failure")),
        ],
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::ChecksFailed);
    let c = Case {
        runs: vec![green("a"), run("b", "queued", None)],
        statuses: vec![status("s", StatusState::Failure)],
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::ChecksFailed);
}

#[test]
fn with_no_required_names_one_check_run_is_needed() {
    let c = Case {
        runs: vec![],
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::ChecksMissing);
    // A status alone, such as one left by an earlier deploy, is not proof of CI.
    let c = Case {
        runs: vec![],
        statuses: vec![status("prod/deployed", StatusState::Success)],
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::ChecksMissing);
}

#[test]
fn a_required_name_must_be_met_by_a_run_or_a_status_exactly() {
    let required = svc("release = { required_checks = [\"check\", \"ci/smoke\"] }");
    let met_by_run_and_status = Case {
        service: required.clone(),
        runs: vec![green("check")],
        statuses: vec![status("ci/smoke", StatusState::Success)],
        ..case()
    };
    assert!(met_by_run_and_status.run().is_ok());
    let met_by_runs = Case {
        service: required.clone(),
        runs: vec![green("check"), green("ci/smoke")],
        ..case()
    };
    assert!(met_by_runs.run().is_ok());
    let met_by_neither = Case {
        service: required.clone(),
        runs: vec![green("check"), green("other")],
        ..case()
    };
    assert_eq!(met_by_neither.refusal(), Refusal::ChecksMissing);
    let wrong_case = Case {
        service: required,
        runs: vec![green("Check"), green("ci/smoke")],
        ..case()
    };
    assert_eq!(wrong_case.refusal(), Refusal::ChecksMissing);
}

#[test]
fn a_run_of_a_required_name_that_has_not_finished_is_pending_not_missing() {
    let c = Case {
        service: svc("release = { required_checks = [\"check\"] }"),
        runs: vec![run("check", "in_progress", None)],
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::ChecksPending);
}

#[test]
fn every_run_counts_so_a_failed_deploy_job_blocks_the_release() {
    let c = Case {
        runs: vec![
            green("check"),
            run("Deploy v0.3.0 to prod", "completed", Some("failure")),
        ],
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::ChecksFailed);
}

#[test]
fn two_runs_of_one_name_are_both_judged() {
    let c = Case {
        runs: vec![run("check", "completed", Some("failure")), green("check")],
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::ChecksFailed);
}

// ---- box 2: the pattern and the order ----

#[test]
fn a_version_off_the_pattern_is_refused() {
    let long_name = format!("v1.{}.0", "9".repeat(70));
    for requested in [
        "",
        " ",
        "1.3.0",
        "V1.3.0",
        "v1.3.0-rc.1",
        "v1.3.0+b",
        "v1.3",
        "v1.3.0.4",
        "v01.3.0",
        "v1.03.0",
        "v1.3.00",
        "v1..0",
        "v1.3.",
        "v.1.3",
        "v1.3.0 ",
        " v1.3.0",
        "v1.3.0\n",
        "v1.3.0\r\n",
        "v１.3.0",
        "v1.3.-1",
        "v+1.3.0",
        "vv1.3.0",
        "v1.3.0x",
        "v18446744073709551616.0.0",
        "main",
        long_name.as_str(),
    ] {
        let c = Case {
            requested: requested.into(),
            ..case()
        };
        assert_eq!(c.refusal(), Refusal::Version, "{requested:?}");
    }
}

#[test]
fn a_custom_prefix_is_matched_exactly() {
    let service = svc("release = { tag_pattern = \"rel-<semver>\" }");
    for (requested, ok) in [
        ("rel-1.3.0", true),
        ("v1.3.0", false),
        ("Rel-1.3.0", false),
        ("1.3.0", false),
    ] {
        let c = Case {
            service: service.clone(),
            tags: vec![],
            requested: requested.into(),
            ..case()
        };
        assert_eq!(c.run().is_ok(), ok, "{requested}");
        if !ok {
            assert_eq!(c.refusal(), Refusal::Version);
        }
    }
    // An empty prefix: the version is the whole name.
    let bare = Case {
        service: svc("release = { tag_pattern = \"<semver>\" }"),
        tags: vec![],
        requested: "1.0.0".into(),
        ..case()
    };
    assert_eq!(bare.run().unwrap().tag(), "1.0.0");
}

#[test]
fn a_tag_of_exactly_sixty_four_bytes_is_allowed_and_sixty_five_is_refused() {
    let prefix = "p".repeat(32);
    let service = svc(&format!(
        "release = {{ tag_pattern = \"{prefix}<semver>\" }}"
    ));
    // 32 bytes of prefix and 32 of version.
    let exact = format!(
        "{prefix}{}.{}.{}",
        "1".repeat(11),
        "2".repeat(11),
        "3".repeat(8)
    );
    assert_eq!(exact.len(), 64);
    let over = format!("{exact}0");
    assert_eq!(over.len(), 65);
    for (requested, ok) in [(&exact, true), (&over, false)] {
        let c = Case {
            service: service.clone(),
            tags: vec![],
            requested: requested.clone(),
            ..case()
        };
        assert_eq!(c.run().is_ok(), ok, "{}", requested.len());
        if !ok {
            assert_eq!(c.refusal(), Refusal::Version);
        }
    }
}

#[test]
fn a_number_equal_to_u64_max_is_allowed_and_one_above_it_is_refused() {
    let max = u64::MAX;
    let c = Case {
        requested: format!("v{max}.0.0"),
        ..case()
    };
    assert_eq!(c.run().unwrap().version().major, max);
    let c = Case {
        requested: format!("v{}.0.0", u128::from(max) + 1),
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::Version);
}

#[test]
fn the_order_is_by_number_and_not_by_text() {
    let c = Case {
        tags: tags(&["v2.13.0", "v2.9.0"]),
        requested: "v2.9.1".into(),
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::NotHigher);
    let c = Case {
        tags: tags(&["v2.13.0"]),
        requested: "v2.9.0".into(),
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::NotHigher);
    let c = Case {
        tags: tags(&["v2.9.0"]),
        requested: "v2.13.0".into(),
        ..case()
    };
    assert!(c.run().is_ok());
}

#[test]
fn a_version_that_is_not_strictly_higher_is_refused() {
    for requested in ["v1.2.2", "v1.1.9", "v0.9.9", "v1.2.0"] {
        let c = Case {
            requested: requested.into(),
            ..case()
        };
        assert_eq!(c.refusal(), Refusal::NotHigher, "{requested}");
    }
    for requested in ["v1.2.4", "v1.3.0", "v2.0.0"] {
        let c = Case {
            requested: requested.into(),
            ..case()
        };
        assert!(c.run().is_ok(), "{requested}");
    }
}

#[test]
fn pre_release_tags_do_not_stop_a_stable_release() {
    for requested in ["v2.13.1", "v2.14.0", "v3.0.0"] {
        let c = Case {
            tags: tags(&["v2.13.0", "v3.0.0-beta.2", "v2.14.0-rc.1"]),
            requested: requested.into(),
            ..case()
        };
        assert_eq!(c.run().unwrap().previous(), Some("v2.13.0"), "{requested}");
    }
    let c = Case {
        tags: tags(&["v1.2.3", "v1.3.0-rc.1"]),
        requested: "v1.2.4".into(),
        ..case()
    };
    assert!(c.run().is_ok());
}

#[test]
fn with_no_stable_tag_any_valid_version_passes() {
    let c = Case {
        tags: tags(&["alpha", "v0.1.0-alpha.4", "v0.1.0-alpha.12"]),
        requested: "v0.1.0".into(),
        ..case()
    };
    assert_eq!(c.run().unwrap().previous(), None);
    let c = Case {
        tags: vec![],
        requested: "v0.0.0".into(),
        ..case()
    };
    assert_eq!(c.run().unwrap().previous(), None);
}

// ---- box 3: an existing tag is never moved ----

#[test]
fn an_existing_tag_is_refused_whatever_it_points_at() {
    for (sha, requested_commit) in [
        (c64(), c64()),
        (c40(), c64()),
        (c40(), c40()),
        (c64(), c40()),
    ] {
        let c = Case {
            tags: vec![Tag {
                name: "v1.3.0".into(),
                sha: sha.clone(),
            }],
            commit: requested_commit,
            ..case()
        };
        assert_eq!(c.refusal(), Refusal::TagExists, "{}", sha.len());
    }
}

#[test]
fn an_existing_pre_release_or_odd_tag_of_that_name_is_refused_too() {
    let service = svc("release = { tag_pattern = \"<semver>\" }");
    // Under an empty prefix a stable name and the request are the same text.
    let c = Case {
        service,
        tags: tags(&["1.3.0"]),
        requested: "1.3.0".into(),
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::TagExists);
}

#[test]
fn a_request_equal_to_the_latest_stable_tag_is_tag_exists_not_not_higher() {
    let c = Case {
        requested: "v1.2.3".into(),
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::TagExists);
}

#[test]
fn the_module_makes_no_call_that_could_create_move_or_delete_a_tag() {
    let text = include_str!("../src/release_rules.rs");
    for word in [
        "async fn",
        ".await",
        "tracing",
        "println",
        "eprintln",
        "dbg!",
        "SystemTime",
        "std::fs",
        "github_rest",
        "https",
        "fake",
    ] {
        assert!(!text.contains(word), "release_rules.rs mentions {word:?}");
    }
}

// ---- box 4: only stable tags are listed ----

#[test]
fn only_stable_tags_are_listed_newest_first() {
    let list = tags(&[
        "v2.9.0",
        "v2.13.0",
        "v2.12.0",
        "v2.14.0-rc.1",
        "v3.0.0-beta.2",
        "docs-1",
        "v01.2.3",
        "alpha",
        "v99999999999999999999.0.0",
        "v1.2.3+build",
        "w9.9.9",
        "v1.2",
    ]);
    let stable = stable_tags(&TagPattern::default(), &list);
    let names: Vec<&str> = stable.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["v2.13.0", "v2.12.0", "v2.9.0"]);
    assert_eq!(stable[0].sha, c40());
    assert!(stable[0].version > stable[2].version);
}

#[test]
fn a_long_list_has_no_cap() {
    let names: Vec<String> = (0..2500).map(|i| format!("v1.{i}.0")).collect();
    let list: Vec<Tag> = names.iter().map(|n| tag(n)).collect();
    let stable = stable_tags(&TagPattern::default(), &list);
    assert_eq!(stable.len(), 2500);
    assert_eq!(stable[0].name, "v1.2499.0");
}

#[test]
fn pre_releases_never_count_as_the_latest() {
    let c = Case {
        tags: tags(&["v1.2.3", "v9.0.0-rc.1"]),
        requested: "v1.2.4".into(),
        ..case()
    };
    assert_eq!(c.run().unwrap().previous(), Some("v1.2.3"));
}

// ---- the order of refusals ----

#[test]
fn a_service_with_no_release_table_is_refused_first() {
    let c = Case {
        service: svc(""),
        tags: tags(&["v9.0.0"]),
        commit: "main".into(),
        on_branch: false,
        runs: vec![],
        requested: "nonsense".into(),
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::NoRelease);
}

#[test]
fn each_neighbouring_pair_gives_the_earlier_name() {
    // version before tag_exists: "v1.2.3-rc.1" is odd, so make it exist.
    let c = Case {
        tags: tags(&["v1.2.3-rc.1"]),
        requested: "v1.2.3-rc.1".into(),
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::Version);
    // tag_exists before not_higher: v1.2.3 exists and is not above itself.
    let c = Case {
        requested: "v1.2.3".into(),
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::TagExists);
    // not_higher before commit.
    let c = Case {
        requested: "v1.2.2".into(),
        commit: "main".into(),
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::NotHigher);
    // commit before not_on_default_branch.
    let c = Case {
        commit: "main".into(),
        on_branch: false,
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::Commit);
    // not_on_default_branch before checks_failed.
    let c = Case {
        on_branch: false,
        runs: vec![run("a", "completed", Some("failure"))],
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::NotOnDefaultBranch);
    // checks_failed before checks_pending.
    let c = Case {
        runs: vec![
            run("a", "completed", Some("failure")),
            run("b", "queued", None),
        ],
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::ChecksFailed);
    // checks_pending before checks_missing.
    let c = Case {
        service: svc("release = { required_checks = [\"absent\"] }"),
        runs: vec![run("b", "queued", None)],
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::ChecksPending);
}

// ---- the commit ----

#[test]
fn a_commit_that_is_not_a_full_id_is_refused() {
    let bad = [
        "main".to_string(),
        "abcdef0".to_string(),
        "".to_string(),
        c64().to_ascii_uppercase(),
        c40()[..39].to_string(),
        format!("{}a", c40()),
        c64()[..63].to_string(),
        format!("{}a", c64()),
        format!("{}g", &c40()[..39]),
        format!(" {}", &c40()[..39]),
    ];
    for commit in bad {
        let c = Case {
            status_sha: Some(commit.clone()),
            commit: commit.clone(),
            ..case()
        };
        assert_eq!(c.refusal(), Refusal::Commit, "{commit:?}");
    }
}

#[test]
fn statuses_of_another_commit_are_refused() {
    let c = Case {
        status_sha: Some(c40()),
        ..case()
    };
    assert_eq!(c.refusal(), Refusal::Commit);
}

// ---- the refusals themselves ----

#[test]
fn the_refusal_names_are_nine_fixed_unique_texts_equal_to_their_json() {
    assert_eq!(Refusal::ALL.len(), 9);
    let mut seen = Vec::new();
    for r in Refusal::ALL {
        let json = serde_json::to_string(&r).unwrap();
        assert_eq!(json, format!("\"{}\"", r.name()));
        assert!(!seen.contains(&r.name()), "{}", r.name());
        seen.push(r.name());
    }
    assert_eq!(
        seen,
        [
            "no_release",
            "version",
            "tag_exists",
            "not_higher",
            "commit",
            "not_on_default_branch",
            "checks_failed",
            "checks_pending",
            "checks_missing"
        ]
    );
}

#[test]
fn no_meaning_holds_a_version_tag_commit_or_check_name() {
    let used = [
        "v1.3.0",
        "v1.2.3",
        "1.3.0",
        "Deploy v0.3.0 to prod",
        &c64(),
        &c40(),
        "zq7-check",
        "staging/smoke",
    ];
    for r in Refusal::ALL {
        let text = r.meaning();
        assert!(!text.is_empty());
        for u in used {
            assert!(!text.contains(u), "{} holds {u}", r.name());
        }
        assert!(!text.bytes().any(|b| b.is_ascii_digit()), "{text}");
    }
}

#[test]
fn every_tag_of_the_default_pattern_passes_the_deploy_rule() {
    let p = TagPattern::default();
    assert_eq!(p.text(), "v<semver>");
    for (a, b, c) in [(0, 0, 0), (1, 2, 3), (10, 200, 3000), (u64::MAX, 0, 1)] {
        let v = Version {
            major: a,
            minor: b,
            patch: c,
        };
        let name = p.tag_for(&v);
        assert_eq!(p.stable_version(&name), Some(v));
        if name.len() <= 64 {
            assert!(is_release_tag(&name), "{name}");
        }
    }
}

#[test]
fn the_pattern_grammar_is_checked_by_parse() {
    for ok in [
        "v<semver>",
        "<semver>",
        "rel-<semver>",
        "a_b<semver>",
        "x-<semver>",
    ] {
        assert!(TagPattern::parse(ok).is_ok(), "{ok}");
    }
    for bad in [
        "v",
        "",
        "v<semver><semver>",
        "v<semver> ",
        "-v<semver>",
        "v1<semver>",
        "v.<semver>",
        "v/<semver>",
        "v <semver>",
        "<v><semver>",
        "v<semver>>",
    ] {
        let err = TagPattern::parse(bad).unwrap_err();
        assert!(err.to_string().contains("release.tag_pattern"));
        assert!(!err.to_string().contains(bad) || bad.is_empty() || bad == "v");
    }
}

// ---- alpha builds ----

#[test]
fn prereleases_are_listed_newest_first_by_label_then_number() {
    let pat = TagPattern::default();
    let core = Version {
        major: 0,
        minor: 1,
        patch: 0,
    };
    let t = tags(&[
        "v0.1.0-alpha.4",
        "v0.1.0-alpha.12",
        "v0.1.0-alpha.23",
        "v0.1.0-beta.1",
        "alpha",
        "v0.1.0",
        "v0.1.0-alpha",
        "v0.1.0-alpha.01",
        "v0.1.0-alpha.1.2",
        "v0.1.0-alpha.1+b",
        "v0.1.1-alpha.9",
        "v0.1.0-alpha.99999999999999999999",
        "v0.1.0-1alpha.1",
        "x0.1.0-alpha.1",
        "v0.1.0-abcdefghijklmnopqrstu.1",
    ]);
    let got: Vec<String> = hub::release_rules::prereleases_of(&pat, &core, &t)
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(
        got,
        [
            "v0.1.0-beta.1",
            "v0.1.0-alpha.23",
            "v0.1.0-alpha.12",
            "v0.1.0-alpha.4"
        ]
    );
    let long = format!("v0.1.0-{}.1", "a".repeat(20));
    assert_eq!(
        hub::release_rules::prereleases_of(&pat, &core, &tags(&[&long])).len(),
        1
    );
}

#[test]
fn the_checks_rule_is_the_one_check_uses() {
    let s = svc("release = { required_checks = [\"ci\"] }");
    let release = s.release.as_ref().unwrap();
    let st = RefStatuses {
        sha: c64(),
        statuses: vec![],
    };
    let cand = |runs: &'static [CheckRun]| Candidate {
        commit: Box::leak(c64().into_boxed_str()),
        on_default_branch: true,
        check_runs: runs,
        statuses: Box::leak(Box::new(st.clone())),
    };
    let ok: &'static [CheckRun] = Box::leak(vec![green("ci")].into_boxed_slice());
    assert_eq!(hub::release_rules::checks(release, &cand(ok)), Ok(()));
    let bad: &'static [CheckRun] =
        Box::leak(vec![green("ci"), run("x", "completed", Some("failure"))].into_boxed_slice());
    assert_eq!(
        hub::release_rules::checks(release, &cand(bad)),
        Err(Refusal::ChecksFailed)
    );
    let pending: &'static [CheckRun] =
        Box::leak(vec![run("ci", "queued", None)].into_boxed_slice());
    assert_eq!(
        hub::release_rules::checks(release, &cand(pending)),
        Err(Refusal::ChecksPending)
    );
    assert_eq!(
        hub::release_rules::checks(release, &cand(&[])),
        Err(Refusal::ChecksMissing)
    );
}

#[test]
fn the_alpha_rules_run_in_order() {
    use hub::release::prerelease::{PrereleaseRefusal as P, check_prerelease};
    use hub::version_file::FileRefusal;
    let s = svc("release = { prerelease = { workflow = \"ci.yml\", input = \"p\" } }");
    let release = s.release.as_ref().unwrap();
    let st = RefStatuses {
        sha: c64(),
        statuses: vec![],
    };
    let runs = vec![green("ci")];
    let ok = |t: &[Tag], decl: &str, head: &str, st: &RefStatuses, runs: &[CheckRun]| {
        check_prerelease(release, head, t, runs, st, &Ok(decl.to_string()))
    };
    let none: Vec<Tag> = vec![];
    assert_eq!(
        ok(&none, "0.1.0", &c64(), &st, &runs),
        Ok(Version {
            major: 0,
            minor: 1,
            patch: 0
        })
    );
    // Not a plain MAJOR.MINOR.PATCH.
    for bad in ["0.1", "0.1.0-alpha.1", "01.1.0", "v0.1.0", ""] {
        assert_eq!(ok(&none, bad, &c64(), &st, &runs), Err(P::Version), "{bad}");
    }
    // At or below the latest stable version: refused; above: allowed.
    let t = tags(&["v0.1.0"]);
    assert_eq!(ok(&t, "0.1.0", &c64(), &st, &runs), Err(P::AlreadyReleased));
    assert_eq!(ok(&t, "0.0.9", &c64(), &st, &runs), Err(P::AlreadyReleased));
    assert!(ok(&t, "0.1.1", &c64(), &st, &runs).is_ok());
    // A pre-release tag is never a stable one.
    assert!(ok(&tags(&["v0.1.0-alpha.3"]), "0.1.0", &c64(), &st, &runs).is_ok());
    // The version comes before the commit, the commit before the checks.
    let other = RefStatuses {
        sha: c40(),
        statuses: vec![],
    };
    assert_eq!(ok(&none, "0.1.0", &c64(), &other, &runs), Err(P::Commit));
    assert_eq!(ok(&none, "0.1.0", "short", &st, &runs), Err(P::Commit));
    assert_eq!(ok(&none, "0.1", &c64(), &other, &[]), Err(P::Version));
    assert_eq!(ok(&none, "0.1.0", &c64(), &other, &[]), Err(P::Commit));
    assert_eq!(ok(&none, "0.1.0", &c64(), &st, &[]), Err(P::ChecksMissing));
    assert_eq!(
        ok(&none, "0.1.0", &c64(), &st, &[run("a", "queued", None)]),
        Err(P::ChecksPending)
    );
    assert_eq!(
        ok(
            &none,
            "0.1.0",
            &c64(),
            &st,
            &[run("a", "completed", Some("failure"))]
        ),
        Err(P::ChecksFailed)
    );
    // A file that cannot be read comes first; an unconfigured service before it.
    let file = check_prerelease(
        release,
        &c64(),
        &none,
        &runs,
        &st,
        &Err(FileRefusal::Missing),
    );
    assert!(matches!(file, Err(P::File(_))));
    let off = on();
    let r = check_prerelease(
        off.release.as_ref().unwrap(),
        &c64(),
        &none,
        &runs,
        &st,
        &Err(FileRefusal::Missing),
    );
    assert_eq!(r, Err(P::NoPrerelease));
    assert_eq!(
        [P::NoPrerelease, P::Version, P::AlreadyReleased, P::Commit].map(P::name),
        ["no_prerelease", "version", "already_released", "commit"]
    );
}
