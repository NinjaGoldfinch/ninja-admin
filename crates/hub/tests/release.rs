//! Checks on the release and deploy workflows (P0-08) and on the scripts they
//! call. They read files and run the scripts on small inputs; they open no
//! socket and need no network. The smoke script is not run here.

mod common;

use std::fs;
use std::path::PathBuf;

fn repo_file(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(name);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The text of each job under `jobs:`, as (id, text).
fn jobs(workflow: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, Vec<&str>)> = Vec::new();
    let mut in_jobs = false;
    for line in workflow.lines() {
        if line.starts_with("jobs:") {
            in_jobs = true;
            continue;
        }
        if !in_jobs {
            continue;
        }
        if !line.is_empty() && indent_of(line) == 0 && !line.starts_with('#') {
            break;
        }
        if indent_of(line) == 2 && line.trim_end().ends_with(':') && !line.trim().starts_with('#') {
            out.push((line.trim().trim_end_matches(':').to_string(), Vec::new()));
        } else if let Some((_, lines)) = out.last_mut() {
            lines.push(line);
        }
    }
    out.into_iter().map(|(id, l)| (id, l.join("\n"))).collect()
}

fn job(workflow: &str, id: &str) -> String {
    jobs(workflow)
        .into_iter()
        .find(|(i, _)| i == id)
        .unwrap_or_else(|| panic!("no job `{id}`"))
        .1
}

/// The body of every `run:` step in the text.
fn run_blocks(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i].trim_start();
        let t = t.strip_prefix("- ").unwrap_or(t);
        if let Some(rest) = t.strip_prefix("run:") {
            let rest = rest.trim();
            if rest == "|" || rest == ">" {
                let base = indent_of(lines[i]);
                let mut body = Vec::new();
                i += 1;
                while i < lines.len() && (lines[i].trim().is_empty() || indent_of(lines[i]) > base)
                {
                    body.push(lines[i].trim());
                    i += 1;
                }
                out.push(body.join("\n"));
                continue;
            }
            out.push(rest.to_string());
        }
        i += 1;
    }
    out
}

fn position(text: &str, needle: &str) -> usize {
    text.find(needle)
        .unwrap_or_else(|| panic!("`{needle}` not found"))
}

#[test]
fn text_helpers_split_jobs_and_run_blocks() {
    let wf = "name: x\njobs:\n  a:\n    runs-on: y\n    steps:\n      - run: echo one\n      - name: n\n        run: |\n          echo two\n          echo three\n        env:\n          K: v\n  b:\n    steps:\n      - run: echo four\n";
    let js = jobs(wf);
    assert_eq!(js.len(), 2);
    assert_eq!(js[0].0, "a");
    assert_eq!(js[1].0, "b");
    assert_eq!(run_blocks(&js[0].1), ["echo one", "echo two\necho three"]);
    assert_eq!(run_blocks(&js[1].1), ["echo four"]);
}

fn release() -> String {
    repo_file(".github/workflows/release.yml")
}
fn deploy() -> String {
    repo_file(".github/workflows/deploy.yml")
}
fn ci() -> String {
    repo_file(".github/workflows/ci.yml")
}

const HOSTED: &str = "runs-on: ubuntu-24.04";
const SELF_HOSTED: &str = "runs-on: [self-hosted, linux, proxmox]";

/// The trimmed `runs-on:` lines of a job.
fn runs_on_lines(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim)
        .filter(|l| l.starts_with("runs-on:"))
        .collect()
}

const SCRIPTS: [&str; 5] = [
    "scripts/bump-version.sh",
    "scripts/release-version.sh",
    "scripts/release-check-version.sh",
    "scripts/release-smoke.sh",
    "scripts/release-package.sh",
];

// ---- Box 1: the tag must match the workspace version ----

#[test]
fn release_runs_on_v_tags() {
    let wf = release();
    assert!(wf.contains("tags: ['v*']"));
}

#[test]
fn tag_check_runs_before_the_build() {
    let build = job(&release(), "build");
    let check = position(&build, "scripts/release-version.sh");
    assert!(check < position(&build, "cargo build"));
    assert!(check < position(&build, "just npm-install build-web"));
}

#[test]
fn gate_runs_before_anything_is_published() {
    let wf = release();
    let ci = job(&wf, "ci");
    assert!(ci.contains("uses: ./.github/workflows/ci.yml"));
    assert!(ci.contains("if: github.event_name == 'push'"));
    assert!(job(&wf, "release").contains("needs: [ci, build]"));
    assert!(repo_file(".github/workflows/ci.yml").contains("  workflow_call:"));
}

// ---- Box 2: a static musl build, packaged ----

#[test]
fn build_is_static_musl_and_checked_before_packaging() {
    let build = job(&release(), "build");
    assert!(build.contains("rustup target add x86_64-unknown-linux-musl"));
    assert!(build.contains("musl-tools"));
    assert!(build.contains("--target x86_64-unknown-linux-musl"));
    assert!(build.contains("--release --locked -p ninja-admin-hub"));
    assert!(build.contains("static(ally|-pie) linked"));
    assert!(position(&build, "static(ally|-pie)") < position(&build, "release-package.sh"));
    assert!(!build.contains("stable"));
}

#[test]
fn publish_step_names_the_tarball_and_checksums() {
    let rel = job(&release(), "release");
    assert!(rel.contains("gh release create"));
    assert!(rel.contains("ninja-admin-hub-x86_64-linux.tar.gz SHA256SUMS"));
    assert!(rel.contains("--verify-tag"));
    assert!(rel.contains("sha256sum --strict -c SHA256SUMS"));
    assert!(rel.contains("name: release-files"));
}

// ---- Box 3: the deploy ----

#[test]
fn deploy_uses_the_ninja_actions_action_with_env_and_version() {
    let wf = deploy();
    assert!(wf.contains("NinjaGoldfinch/ninja-actions/deploy@v1"));
    assert!(wf.contains("workflow_dispatch:"));
    assert!(!wf.contains("workflow_call"));
    let d = job(&wf, "deploy");
    // ngf-deploy and the hub's GitHub collector read the deployed version from
    // the job's name, searching for `Deploy (v[^ ]+) to`.
    assert!(
        d.trim_start()
            .starts_with("name: Deploy ${{ inputs.version }} to ${{ inputs.env }}\n")
    );
    assert!(d.contains("environment: ${{ inputs.env }}"));
    assert!(d.contains("version: ${{ inputs.version }}"));
    assert!(d.contains("group: deploy-${{ inputs.env }}"));
    assert!(d.contains("cancel-in-progress: false"));
    assert!(d.contains("needs: check"));
}

#[test]
fn deploy_asset_matches_the_package() {
    let wf = deploy();
    assert!(wf.contains("ASSET: ninja-admin-hub-x86_64-linux.tar.gz"));
    assert!(wf.contains("SERVICE: ninja-admin-hub"));
    assert!(
        repo_file("scripts/release-package.sh")
            .contains("asset=\"ninja-admin-hub-x86_64-linux.tar.gz\"")
    );
    assert!(job(&release(), "release").contains("ninja-admin-hub-x86_64-linux.tar.gz"));
}

#[test]
fn release_has_no_deploy_job_and_inherits_no_secrets() {
    let wf = release();
    let ids: Vec<String> = jobs(&wf).into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, ["ci", "build", "release"]);
    for (id, text) in jobs(&wf) {
        for bad in ["secrets: inherit", "environment:", "deploy.yml"] {
            assert!(!text.contains(bad), "{id}: {bad}");
        }
    }
    assert!(job(&wf, "release").contains("needs: [ci, build]"));
}

#[test]
fn deploy_statuses_follow_the_environment() {
    let d = job(&deploy(), "deploy");
    assert!(d.contains("set-status: prod/deployed\n"));
    assert!(d.contains("require-status: ''\n"));
    assert!(d.contains("unverified-reason: ''"));
    assert!(!d.contains("break_glass"));
    assert!(d.contains("statuses: write"));
}

#[test]
fn check_job_refuses_other_environments_and_versions() {
    let wf = deploy();
    let c = job(&wf, "check");
    assert!(c.contains("prod) ;;"));
    assert!(!c.contains("staging|prod"));
    assert!(c.contains("^v[0-9]+\\.[0-9]+\\.[0-9]+(-[0-9A-Za-z.]+)?$"));
    assert!(c.contains("ENV_NAME: ${{ inputs.env }}"));
    assert!(c.contains("VERSION: ${{ inputs.version }}"));
    assert!(c.contains("timeout-minutes: 5"));
    assert!(job(&wf, "deploy").contains("needs: check"));
}

#[test]
fn deploys_go_to_prod_only() {
    let wf = deploy();
    assert!(wf.contains("options: [prod]"));
    assert!(wf.contains("default: prod"));
    for (name, text) in [("release", release()), ("deploy", wf)] {
        for bad in [
            "staging",
            "break_glass",
            "inputs.env == 'prod'",
            "env: staging",
        ] {
            assert!(!text.contains(bad), "{name}: {bad}");
        }
    }
}

#[test]
fn deploy_names_no_host() {
    let wf = deploy();
    assert!(wf.contains("host: ${{ vars.DEPLOY_HOST }}"));
    assert!(wf.contains("known-hosts: ${{ vars.DEPLOY_KNOWN_HOSTS }}"));
    assert!(wf.contains("ssh-key: ${{ secrets.DEPLOY_SSH_KEY }}"));
}

/// The lines of the `on:` block, up to the next top-level key.
fn on_block(workflow: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut inside = false;
    for line in workflow.lines() {
        if !inside {
            inside = line.trim_end() == "on:";
            continue;
        }
        if !line.trim().is_empty() && indent_of(line) == 0 && !line.starts_with('#') {
            break;
        }
        out.push(line);
    }
    out
}

// The owner starts every prod deploy by hand: a tag publishes and deploys nothing.
#[test]
fn a_tag_publishes_but_never_deploys() {
    let rel = release();
    for line in rel.lines() {
        let t = line.trim_start().trim_start_matches("- ");
        if t.starts_with("uses:") {
            assert!(!t.contains("deploy.yml"), "{t}");
        }
    }
    assert!(!rel.contains("statuses: write"));
    assert!(on_block(&rel).iter().any(|l| l.trim() == "tags: ['v*']"));

    let dep = deploy();
    let keys: Vec<&str> = on_block(&dep)
        .into_iter()
        .filter(|l| indent_of(l) == 2 && !l.trim().is_empty() && !l.trim().starts_with('#'))
        .map(str::trim)
        .collect();
    assert_eq!(keys, ["workflow_dispatch:"]);
    assert!(!dep.contains("workflow_call"));

    for (name, wf) in [("release", rel), ("ci", ci())] {
        for bad in ["environment:", "ninja-actions/deploy@", "DEPLOY_"] {
            assert!(!wf.contains(bad), "{name}: {bad}");
        }
    }
}

// ---- Box 4: a pull request publishes nothing ----

#[test]
fn pull_request_trigger_covers_the_release_files() {
    let wf = release();
    let trigger = &wf[position(&wf, "pull_request:")..position(&wf, "permissions:")];
    assert!(trigger.contains(".github/workflows/release.yml"));
    assert!(trigger.contains(".github/workflows/deploy.yml"));
    assert!(trigger.contains("scripts/release-*.sh"));
    assert!(trigger.contains("crates/hub/src/build_info.rs"));
    for path in [
        "rust-toolchain.toml",
        "Cargo.lock",
        "Cargo.toml",
        "'crates/**'",
        "'web/**'",
    ] {
        assert!(trigger.contains(path), "{path}");
    }
}

#[test]
fn only_pushes_run_ci_release_and_upload() {
    let wf = release();
    for id in ["ci", "release"] {
        assert!(
            job(&wf, id).contains("if: github.event_name == 'push'"),
            "{id}"
        );
    }
    let build = job(&wf, "build");
    let upload = &build[position(&build, "Upload the release files")..];
    assert!(upload.contains("if: github.event_name == 'push'"));
    assert!(upload.contains("actions/upload-artifact@"));
}

#[test]
fn build_runs_on_a_hosted_runner_with_read_rights() {
    let build = job(&release(), "build");
    assert!(
        runs_on_lines(&build).contains(&HOSTED),
        "build lacks the hosted runs-on line"
    );
    assert!(build.contains("contents: read"));
    assert!(!build.contains("write"));
}

// Every job a pull request can reach runs on a hosted runner, so that its code
// stays off the self-hosted one. All other jobs stay self-hosted.
#[test]
fn only_jobs_a_pull_request_can_reach_use_a_hosted_runner() {
    let files = [("ci", ci()), ("release", release()), ("deploy", deploy())];
    assert!(!files[2].1.contains("pull_request"));
    let mut with_runner: Vec<(String, String, bool)> = Vec::new();
    for (file, text) in &files {
        for (id, body) in jobs(text) {
            let runs_on = runs_on_lines(&body);
            if runs_on.is_empty() {
                assert!(
                    body.lines().any(|l| l.trim().starts_with("uses: ./")),
                    "{file}/{id} has neither runs-on nor uses"
                );
                continue;
            }
            assert_eq!(runs_on.len(), 1, "{file}/{id}");
            // A job-level `if:` is at indent 4; a step's is deeper.
            let push_only = body.lines().any(|l| {
                indent_of(l) == 4 && l.trim().starts_with("if: github.event_name == 'push'")
            });
            let hosted = text.contains("pull_request") && !push_only;
            let want = if hosted { HOSTED } else { SELF_HOSTED };
            assert_eq!(runs_on[0], want, "{file}/{id}");
            with_runner.push((file.to_string(), id, hosted));
        }
        for bad in ["head.repo.fork", "fromJSON"] {
            assert!(!text.contains(bad), "{file}: {bad}");
        }
        for line in text.lines().filter(|l| l.contains("ubuntu-")) {
            assert_eq!(line.trim(), HOSTED, "{file}");
        }
    }
    let got: Vec<(&str, &str, bool)> = with_runner
        .iter()
        .map(|(f, i, h)| (f.as_str(), i.as_str(), *h))
        .collect();
    assert_eq!(
        got,
        [
            ("ci", "check", true),
            ("release", "build", true),
            ("release", "release", false),
            ("deploy", "check", false),
            ("deploy", "deploy", false),
        ]
    );
}

// Only `main` saves the Rust cache, and nothing that a tag builds reads it.
#[test]
fn the_rust_cache_is_in_ci_only_and_saved_from_main_only() {
    const USES: &str =
        "- uses: Swatinem/rust-cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0 # v2.9.3";
    let wf = ci();
    let lines: Vec<&str> = wf.lines().collect();
    let found: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i].contains("rust-cache"))
        .collect();
    assert_eq!(found.len(), 1, "{found:?}");
    let start = found[0];
    let step: Vec<&str> = std::iter::once(lines[start])
        .chain(
            lines[start + 1..]
                .iter()
                .copied()
                .take_while(|l| l.is_empty() || indent_of(l) > indent_of(lines[start])),
        )
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    assert_eq!(
        step,
        [
            USES,
            "if: ${{ github.ref_type != 'tag' }}",
            "with:",
            "save-if: ${{ github.ref == 'refs/heads/main' }}",
            "cache-bin: false",
        ]
    );

    let cache = position(&wf, "rust-cache");
    assert!(position(&wf, "name: Rust toolchain") < cache);
    assert!(cache < position(&wf, "just setup"));
    for bad in [
        "cache-on-failure",
        "cache-all-crates",
        "cache-workspace-crates",
        "shared-key",
        "cache-directories",
    ] {
        assert!(!wf.contains(bad), "{bad}");
    }

    for (name, text) in [("release", release()), ("deploy", deploy())] {
        for bad in ["rust-cache", "actions/cache"] {
            assert!(!text.contains(bad), "{name}: {bad}");
        }
    }
}

// The self-hosted runner user has no sudo, so the step installs only where
// musl-gcc is missing, as on a hosted runner.
#[test]
fn only_the_guarded_musl_tools_step_uses_sudo() {
    let wf = release();
    let with_sudo: Vec<String> = run_blocks(&wf)
        .into_iter()
        .filter(|b| b.contains("sudo"))
        .collect();
    assert_eq!(with_sudo.len(), 1);
    let build = job(&wf, "build");
    let after = &build[position(&build, "name: Install musl-tools")..];
    let step = run_blocks(after).into_iter().next().expect("a run block");
    assert_eq!(step, with_sudo[0]);
    let lines: Vec<&str> = step.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(
        lines,
        [
            "if command -v musl-gcc >/dev/null 2>&1; then",
            "echo \"musl-tools is already installed\"",
            "else",
            "sudo apt-get update -qq && sudo apt-get install -y -qq musl-tools",
            "fi",
        ]
    );
    assert_eq!(wf.matches("sudo").count(), 2);
    assert!(!ci().contains("sudo"));
    assert!(!deploy().contains("sudo"));
}

#[test]
fn only_the_release_job_runs_gh_release() {
    let wf = release();
    for (id, text) in jobs(&wf) {
        let runs = run_blocks(&text).join("\n");
        assert_eq!(runs.contains("gh release"), id == "release", "{id}");
    }
    assert!(!deploy().contains("gh release"));
}

// ---- Box 5: the commit and the build time ----

#[test]
fn build_step_exports_both_variables_and_checks_the_commit() {
    let build = job(&release(), "build");
    assert!(build.contains("export NINJA_ADMIN_HUB_COMMIT=\"$SHA\""));
    assert!(build.contains("export NINJA_ADMIN_HUB_BUILT_AT=\"$BUILT_AT\""));
    assert!(build.contains("SHA: ${{ github.sha }}"));
    assert!(build.contains("^[0-9a-f]{64}$"));
    assert!(position(&build, "export NINJA_ADMIN_HUB_COMMIT") < position(&build, "cargo build"));
}

#[test]
fn version_check_follows_the_build_then_smoke_then_package() {
    let build = job(&release(), "build");
    let b = position(&build, "cargo build");
    let c = position(&build, "release-check-version.sh");
    let s = position(&build, "release-smoke.sh");
    let p = position(&build, "release-package.sh");
    assert!(b < c && c < s && s < p);
    assert!(build.contains("\"${VERSION#v}\" \"$COMMIT\""));
}

#[test]
fn full_commit_checks_are_64_characters() {
    for file in [
        ".github/workflows/release.yml",
        "scripts/release-package.sh",
    ] {
        let text = repo_file(file);
        assert!(text.contains("^[0-9a-f]{64}$"), "{file}");
        assert!(!text.contains("{40}"), "{file}");
    }
}

// ---- Hygiene ----

#[test]
fn permissions_are_the_narrowest() {
    for (name, wf) in [("release", release()), ("deploy", deploy())] {
        assert!(
            wf.contains("\npermissions:\n  contents: read\n"),
            "{name}: top-level permissions"
        );
        for bad in ["write-all", "id-token", "pull_request_target"] {
            assert!(!wf.contains(bad), "{name}: {bad}");
        }
        for (id, text) in jobs(&wf) {
            assert!(
                text.contains("timeout-minutes:") || text.contains("uses: ./"),
                "{name}/{id}: no timeout"
            );
            let writes = text.matches("contents: write").count();
            assert_eq!(writes, usize::from(name == "release" && id == "release"));
            let statuses = text.matches("statuses: write").count();
            let expect = name == "deploy" && id == "deploy";
            assert_eq!(statuses, usize::from(expect), "{name}/{id}");
        }
    }
}

#[test]
fn no_expression_inside_a_run_block() {
    for (name, wf) in [("release", release()), ("deploy", deploy())] {
        for block in run_blocks(&wf) {
            assert!(!block.contains("${{"), "{name}: {block}");
        }
    }
}

#[test]
fn secrets_are_referenced_once() {
    assert_eq!(deploy().matches("${{ secrets.").count(), 1);
    assert_eq!(release().matches("secrets.").count(), 0);
    assert!(!release().contains("secrets"));
}

#[test]
fn every_action_is_on_the_allowlist() {
    const ALLOWED: [&str; 8] = [
        "./.github/workflows/ci.yml",
        "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1",
        "actions/setup-node@8fccf151e3ba8038c300f83b40c8fd1e94f9c5ce",
        "taiki-e/install-action@682ce6c3c696a4cd5168a05f98e51aa02b877941",
        "actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9",
        "actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333",
        "NinjaGoldfinch/ninja-actions/deploy@v1",
        "NinjaGoldfinch/ninja-actions/test-report@v1",
    ];
    for wf in [release(), deploy()] {
        for line in wf.lines() {
            let t = line.trim_start().trim_start_matches("- ");
            if let Some(rest) = t.strip_prefix("uses:") {
                let used = rest.split('#').next().unwrap().trim();
                assert!(ALLOWED.contains(&used), "not allowed: {used}");
            }
        }
    }
}

#[test]
fn scripts_are_strict_and_quiet() {
    for s in SCRIPTS {
        let text = repo_file(s);
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some("#!/usr/bin/env bash"), "{s}");
        assert!(
            text.lines().any(|l| l == "set -euo pipefail"),
            "{s}: not strict"
        );
        assert!(!text.contains("set -x"), "{s}");
        assert!(!text.contains("printenv"), "{s}");
        assert!(
            !text.lines().any(|l| l.trim() == "env" || l.trim() == "set"),
            "{s}"
        );
    }
}

#[test]
fn smoke_script_is_loopback_and_cleans_up() {
    let t = repo_file("scripts/release-smoke.sh");
    assert!(t.contains("127.0.0.1:18580"));
    assert!(!t.contains("0.0.0.0"));
    assert!(t.contains("unset NINJA_ADMIN_HUB_READ_TOKEN_SHA256"));
    assert!(t.contains("curl --fail --silent --show-error --max-time 5"));
    assert!(t.contains("trap cleanup EXIT"));
    assert!(t.contains("rm -rf \"$tmp\""));
    assert!(t.contains("kill \"$pid\""));
    assert!(t.contains("cmp -s"));
}

#[test]
fn smoke_script_checks_the_page_headers() {
    use hub::web::{CONTENT_SECURITY_POLICY, REFERRER_POLICY, X_FRAME_OPTIONS};
    let t = repo_file("scripts/release-smoke.sh");
    for (name, value) in [
        ("Content-Security-Policy", CONTENT_SECURITY_POLICY),
        ("X-Frame-Options", X_FRAME_OPTIONS),
        ("Referrer-Policy", REFERRER_POLICY),
    ] {
        assert!(t.contains(value), "{name}: {value}");
        assert!(t.contains(&format!("{name} ")), "{name}");
    }
    let start = t.find("has_header() {").expect("has_header");
    let end = start + t[start..].find("\n}\n").expect("end of has_header") + 3;
    let func = &t[start..end];

    let dir = common::test_dir("smoke_headers");
    let good = format!(
        "HTTP/1.1 200 OK\r\ncontent-security-policy: {CONTENT_SECURITY_POLICY}\r\nX-FRAME-OPTIONS: {X_FRAME_OPTIONS}\r\nReferrer-Policy: {REFERRER_POLICY}\r\n\r\n"
    );
    let bad = good.replace("X-FRAME-OPTIONS: DENY\r\n", "");
    let wrong = good.replace("no-referrer", "origin");
    fs::write(dir.join("good"), good).unwrap();
    fs::write(dir.join("bad"), bad).unwrap();
    fs::write(dir.join("wrong"), wrong).unwrap();
    let run = |file: &str, name: &str, value: &str| {
        std::process::Command::new("bash")
            .arg("-c")
            .arg(format!("{func}\nhas_header \"$1\" \"$2\" \"$3\""))
            .arg("bash")
            .arg(dir.join(file))
            .arg(name)
            .arg(value)
            .status()
            .unwrap()
            .success()
    };
    assert!(run(
        "good",
        "Content-Security-Policy",
        CONTENT_SECURITY_POLICY
    ));
    assert!(run("good", "X-Frame-Options", X_FRAME_OPTIONS));
    assert!(run("good", "Referrer-Policy", REFERRER_POLICY));
    assert!(!run("bad", "X-Frame-Options", X_FRAME_OPTIONS));
    assert!(!run("wrong", "Referrer-Policy", REFERRER_POLICY));
}

#[test]
fn bump_version_never_runs_git_and_has_a_just_recipe() {
    let script = repo_file("scripts/bump-version.sh");
    for l in script.lines() {
        let l = l.trim_start();
        assert!(l.starts_with('#') || !l.starts_with("git "), "{l}");
    }
    let justfile = repo_file("justfile");
    assert!(justfile.contains("\nbump-version version:\n"));
    assert!(justfile.contains("scripts/bump-version.sh"));
}

#[test]
fn the_hub_names_the_contract_crate_by_path_only() {
    let t = repo_file("crates/hub/Cargo.toml");
    let line = t
        .lines()
        .find(|l| l.starts_with("ninja-admin-contract = "))
        .expect("the contract dependency");
    assert!(line.contains("path = \"../contract\""), "{line}");
    assert!(!line.contains("version"), "{line}");
}

// ---- The scripts, run ----

#[cfg(target_os = "linux")]
mod scripts {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::{Command, Output};

    const HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const OTHER: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
    const HEX40: &str = "0123456789abcdef0123456789abcdef01234567";
    const WHEN: &str = "2026-12-10T01:02:03Z";

    fn root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn bash(args: &[&str]) -> Output {
        Command::new("bash")
            .args(args)
            .current_dir(root())
            .output()
            .expect("run bash")
    }

    fn text(o: &Output) -> String {
        format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )
    }

    fn version_of(manifest: &Path, tag: Option<&str>) -> Output {
        let m = manifest.to_str().unwrap();
        match tag {
            Some(t) => bash(&["scripts/release-version.sh", m, t]),
            None => bash(&["scripts/release-version.sh", m]),
        }
    }

    const CARGO_VERSION: &str = env!("CARGO_PKG_VERSION");

    #[test]
    fn bash_accepts_every_script() {
        for s in SCRIPTS {
            let o = bash(&["-n", s]);
            assert!(o.status.success(), "{s}: {}", text(&o));
        }
    }

    #[test]
    fn version_script_accepts_the_matching_tag() {
        let tag = format!("v{CARGO_VERSION}");
        let o = version_of(&root().join("Cargo.toml"), Some(&tag));
        assert!(o.status.success(), "{}", text(&o));
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), tag);
        let o = version_of(&root().join("Cargo.toml"), None);
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), tag);
    }

    #[test]
    fn version_script_refuses_other_tags() {
        for tag in ["v9.9.9", CARGO_VERSION, &format!("v{CARGO_VERSION}-x")] {
            let o = version_of(&root().join("Cargo.toml"), Some(tag));
            assert_eq!(o.status.code(), Some(1), "{tag}");
            assert!(text(&o).contains("::error::tag"), "{tag}");
        }
    }

    #[test]
    fn version_script_reads_the_workspace_section_only() {
        let dir = common::test_dir("release_version_section");
        let m = dir.join("Cargo.toml");
        fs::write(
            &m,
            "[package]\nversion = \"7.7.7\"\n\n[workspace.package]\nedition = \"2024\"\nversion = \"1.2.3\"\n\n[dependencies]\nversion = \"4.4.4\"\n",
        )
        .unwrap();
        let o = version_of(&m, None);
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "v1.2.3");
        assert!(version_of(&m, Some("v1.2.3")).status.success());
        assert!(!version_of(&m, Some("v7.7.7")).status.success());
    }

    #[test]
    fn version_script_fails_without_a_workspace_version() {
        let dir = common::test_dir("release_version_missing");
        let m = dir.join("Cargo.toml");
        fs::write(
            &m,
            "[package]\nversion = \"7.7.7\"\n\n[workspace.package]\nedition = \"2024\"\n",
        )
        .unwrap();
        let o = version_of(&m, None);
        assert_eq!(o.status.code(), Some(1));
        assert!(text(&o).contains("::error::no version under [workspace.package]"));
        let o = bash(&["scripts/release-version.sh"]);
        assert_eq!(o.status.code(), Some(2));
    }

    fn check_version(version: &str, commit: &str) -> Output {
        bash(&[
            "scripts/release-check-version.sh",
            env!("CARGO_BIN_EXE_ninja-admin-hub"),
            version,
            commit,
        ])
    }

    #[test]
    fn check_version_accepts_the_binary_and_refuses_a_wrong_commit() {
        let o = check_version(CARGO_VERSION, hub::build_info::COMMIT);
        assert!(o.status.success(), "{}", text(&o));
        let o = check_version(CARGO_VERSION, OTHER);
        assert_eq!(o.status.code(), Some(1));
        assert!(text(&o).contains("::error::--version mismatch"));
    }

    #[test]
    fn check_version_refuses_a_wrong_or_empty_version() {
        let o = check_version("9.9.9", hub::build_info::COMMIT);
        assert_eq!(o.status.code(), Some(1));
        assert_eq!(
            check_version("", hub::build_info::COMMIT).status.code(),
            Some(1)
        );
        assert_eq!(check_version(CARGO_VERSION, "").status.code(), Some(1));
    }

    fn package(dir: &Path, bin: &Path, tag: &str, commit: &str, when: &str) -> Output {
        bash(&[
            "scripts/release-package.sh",
            bin.to_str().unwrap(),
            tag,
            commit,
            when,
            dir.join("out").to_str().unwrap(),
        ])
    }

    /// A stand-in binary: a plain file that is never executed.
    fn fake_binary(dir: &Path) -> PathBuf {
        let bin = dir.join("hub-bin");
        fs::write(&bin, "not really a binary\n").unwrap();
        bin
    }

    #[test]
    fn package_holds_one_directory_with_binary_and_version_json() {
        let dir = common::test_dir("release_package_ok");
        let bin = fake_binary(&dir);
        let o = package(&dir, &bin, "v1.2.3", HEX, WHEN);
        assert!(o.status.success(), "{}", text(&o));

        let out = dir.join("out");
        let tar = out.join("ninja-admin-hub-x86_64-linux.tar.gz");
        assert!(tar.is_file());

        let extract = common::test_dir("release_package_ok_extract");
        let o = Command::new("tar")
            .args([
                "-xzpf",
                tar.to_str().unwrap(),
                "-C",
                extract.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", text(&o));

        let top: Vec<_> = fs::read_dir(&extract)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(top, ["ninja-admin-hub"]);
        let inner = extract.join("ninja-admin-hub");
        let mut names: Vec<_> = fs::read_dir(&inner)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["ninja-admin-hub", "version.json"]);
        let mode = fs::metadata(inner.join("ninja-admin-hub"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        assert_eq!(
            fs::read(inner.join("ninja-admin-hub")).unwrap(),
            fs::read(&bin).unwrap()
        );

        let v: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(inner.join("version.json")).unwrap()).unwrap();
        assert_eq!(v["version"], "1.2.3");
        assert_eq!(v["commit"], HEX);
        assert_eq!(v["built_at"], WHEN);
        assert_eq!(v.as_object().unwrap().len(), 3);
    }

    #[test]
    fn package_writes_a_checksums_file_that_verifies() {
        let dir = common::test_dir("release_package_sums");
        let bin = fake_binary(&dir);
        assert!(
            package(&dir, &bin, "v1.2.3-rc.1", HEX, WHEN)
                .status
                .success()
        );
        let out = dir.join("out");
        let sums = fs::read_to_string(out.join("SHA256SUMS")).unwrap();
        assert_eq!(sums.lines().count(), 1);
        assert!(sums.contains("ninja-admin-hub-x86_64-linux.tar.gz"));
        let o = Command::new("sha256sum")
            .args(["--strict", "-c", "SHA256SUMS"])
            .current_dir(&out)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", text(&o));
    }

    #[test]
    fn package_refuses_bad_input_and_writes_nothing() {
        let dir = common::test_dir("release_package_bad");
        let bin = fake_binary(&dir);
        let long = "a".repeat(65);
        let upper = HEX.to_uppercase();
        let cases: Vec<(&str, &str, &str, PathBuf)> = vec![
            ("v1.2.3", HEX40, WHEN, bin.clone()),
            ("v1.2.3", &long, WHEN, bin.clone()),
            ("v1.2.3", &upper, WHEN, bin.clone()),
            ("v1.2.3", "abc123", WHEN, bin.clone()),
            ("1.2.3", HEX, WHEN, bin.clone()),
            ("v1.2", HEX, WHEN, bin.clone()),
            ("v1.2.3", HEX, "2026-12-10 01:02:03", bin.clone()),
            ("v1.2.3", HEX, WHEN, dir.join("missing")),
            ("v1.2.3", HEX, WHEN, dir.clone()),
        ];
        for (tag, commit, when, b) in cases {
            let o = package(&dir, &b, tag, commit, when);
            assert_eq!(o.status.code(), Some(1), "{tag} {commit} {when}");
            assert!(text(&o).contains("::error::"), "{tag} {commit} {when}");
            assert!(!dir.join("out").exists(), "{tag} {commit} {when}");
        }
    }

    #[test]
    fn check_version_reports_a_binary_that_does_not_start() {
        let dir = common::test_dir("release_check_no_start");
        let plain = fake_binary(&dir);
        for bin in [dir.join("missing"), plain] {
            let o = bash(&[
                "scripts/release-check-version.sh",
                bin.to_str().unwrap(),
                CARGO_VERSION,
                HEX,
            ]);
            assert_eq!(o.status.code(), Some(1), "{}", bin.display());
            assert!(
                text(&o).contains("::error::the binary did not start"),
                "{}",
                text(&o)
            );
        }
    }

    #[test]
    fn package_removes_a_partial_package_on_failure() {
        let dir = common::test_dir("release_package_partial");
        let bin = fake_binary(&dir);
        let out = dir.join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("keep.txt"), "kept\n").unwrap();
        // A directory in the way makes the checksums file fail after the
        // tarball is written.
        fs::create_dir(out.join("SHA256SUMS")).unwrap();

        let o = package(&dir, &bin, "v1.2.3", HEX, WHEN);
        assert!(!o.status.success(), "{}", text(&o));
        assert!(out.is_dir());
        assert!(!out.join("ninja-admin-hub-x86_64-linux.tar.gz").exists());
        assert!(out.join("keep.txt").is_file());
        assert!(out.join("SHA256SUMS").is_dir());
    }

    // ---- bump-version.sh, run on a temporary workspace only ----

    fn real_line(file: &str, start: &str) -> String {
        repo_file(file)
            .lines()
            .find(|l| l.starts_with(start))
            .unwrap_or_else(|| panic!("{file}: {start}"))
            .to_string()
    }

    /// A small workspace shaped like the real one, with decoys, and a lock file.
    fn temp_workspace(name: &str) -> PathBuf {
        let dir = common::test_dir(name);
        let rust_version = real_line("Cargo.toml", "rust-version");
        fs::write(
            dir.join("Cargo.toml"),
            format!(
                "[workspace]\nresolver = \"3\"\nmembers = [\"crates/contract\", \"crates/hub\"]\n\n# version = \"0.1.0\"\n\n[workspace.package]\nversion = \"0.1.0\"\nedition = \"2024\"\n{rust_version}\npublish = false\n\n[workspace.metadata.decoy]\nversion = \"0.1.0\"\n"
            ),
        )
        .unwrap();
        let member = |dir_name: &str, package: &str, extra: &str| {
            let m = dir.join("crates").join(dir_name);
            fs::create_dir_all(m.join("src")).unwrap();
            fs::write(m.join("src/lib.rs"), "").unwrap();
            fs::write(
                m.join("Cargo.toml"),
                format!(
                    "[package]\nname = \"{package}\"\nversion.workspace = true\nedition.workspace = true\nrust-version.workspace = true\npublish.workspace = true\n{extra}"
                ),
            )
            .unwrap();
        };
        member(
            "contract",
            "ninja-admin-contract",
            "\n[features]\nserver = []\n",
        );
        let dep = real_line("crates/hub/Cargo.toml", "ninja-admin-contract = ");
        member(
            "hub",
            "ninja-admin-hub",
            &format!("\n[dependencies]\n{dep}\n"),
        );
        let home = common::test_dir(&format!("{name}_cargo_home"));
        let o = Command::new(env!("CARGO"))
            .args(["generate-lockfile", "--offline"])
            .current_dir(&dir)
            .env("CARGO_HOME", &home)
            .output()
            .expect("run cargo");
        assert!(o.status.success(), "{}", text(&o));
        dir
    }

    fn bump_with(dir: &Path, cargo: &str, args: &[&str]) -> Output {
        let name = dir.file_name().unwrap().to_string_lossy().to_string();
        let home = dir.with_file_name(format!("{name}_cargo_home"));
        fs::create_dir_all(&home).unwrap();
        Command::new("bash")
            .arg(root().join("scripts/bump-version.sh"))
            .args(args)
            .current_dir(dir)
            .env("CARGO", cargo)
            .env("CARGO_HOME", &home)
            .output()
            .expect("run bump-version.sh")
    }

    fn bump(dir: &Path, args: &[&str]) -> Output {
        bump_with(dir, env!("CARGO"), args)
    }

    fn listing(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        names
    }

    /// Cargo.toml, Cargo.lock and the names in the directory.
    type Snapshot = (Vec<u8>, Vec<u8>, Vec<String>);

    fn snapshot(dir: &Path) -> Snapshot {
        (
            fs::read(dir.join("Cargo.toml")).unwrap(),
            fs::read(dir.join("Cargo.lock")).unwrap(),
            listing(dir),
        )
    }

    fn lock_version(dir: &Path, package: &str) -> String {
        let lock = fs::read_to_string(dir.join("Cargo.lock")).unwrap();
        let mut lines = lock.lines();
        while let Some(l) = lines.next() {
            if l == format!("name = \"{package}\"") {
                return lines.next().unwrap().to_string();
            }
        }
        panic!("{package} is not in Cargo.lock");
    }

    #[test]
    fn bump_version_sets_one_line_and_the_lock_follows() {
        let repo_before = (
            fs::read(root().join("Cargo.toml")).unwrap(),
            fs::read(root().join("Cargo.lock")).unwrap(),
        );
        let dir = temp_workspace("bump_good");
        let before = fs::read_to_string(dir.join("Cargo.toml")).unwrap();
        let o = bump(&dir, &["0.2.0"]);
        assert!(o.status.success(), "{}", text(&o));
        let out = text(&o);
        assert!(out.contains("0.1.0") && out.contains("0.2.0"), "{out}");
        assert!(!out.contains("git push"), "{out}");
        let first = out
            .find("push the commit to main first")
            .expect("main first");
        let tag = out.find("git tag -s v0.2.0").expect("tag line");
        assert!(first < tag, "{out}");

        let after = fs::read_to_string(dir.join("Cargo.toml")).unwrap();
        let (b, a): (Vec<&str>, Vec<&str>) = (before.lines().collect(), after.lines().collect());
        assert_eq!(b.len(), a.len());
        let changed: Vec<usize> = (0..b.len()).filter(|&i| b[i] != a[i]).collect();
        assert_eq!(changed.len(), 1, "{changed:?}");
        assert_eq!(b[changed[0]], "version = \"0.1.0\"");
        assert_eq!(a[changed[0]], "version = \"0.2.0\"");
        assert_eq!(b[changed[0] - 1], "[workspace.package]");
        assert!(after.contains("# version = \"0.1.0\"\n"));
        assert!(after.contains("[workspace.metadata.decoy]\nversion = \"0.1.0\"\n"));

        assert_eq!(
            lock_version(&dir, "ninja-admin-contract"),
            "version = \"0.2.0\""
        );
        assert_eq!(lock_version(&dir, "ninja-admin-hub"), "version = \"0.2.0\"");
        let o = version_of(&dir.join("Cargo.toml"), None);
        assert_eq!(String::from_utf8_lossy(&o.stdout), "v0.2.0\n");
        assert!(
            version_of(&dir.join("Cargo.toml"), Some("v0.2.0"))
                .status
                .success()
        );
        assert!(!listing(&dir).iter().any(|n| n.starts_with(".Cargo")));

        // Equal, then lower: refused after a real bump.
        let o = bump(&dir, &["0.1.0"]);
        assert_eq!(o.status.code(), Some(2), "{}", text(&o));
        let repo_after = (
            fs::read(root().join("Cargo.toml")).unwrap(),
            fs::read(root().join("Cargo.lock")).unwrap(),
        );
        assert!(repo_before == repo_after, "the real workspace changed");
    }

    #[test]
    fn bump_version_compares_numbers_not_text() {
        let dir = temp_workspace("bump_numeric");
        assert!(bump(&dir, &["0.9.0"]).status.success());
        let o = bump(&dir, &["0.10.0"]);
        assert!(o.status.success(), "{}", text(&o));
        assert_eq!(
            String::from_utf8_lossy(&version_of(&dir.join("Cargo.toml"), None).stdout),
            "v0.10.0\n"
        );
        assert_eq!(bump(&dir, &["0.9.9"]).status.code(), Some(2));
        assert!(bump(&dir, &["1.0.0"]).status.success());
    }

    #[test]
    fn bump_version_refuses_without_changing_anything() {
        let dir = temp_workspace("bump_refuse");
        let before = snapshot(&dir);
        let cases: Vec<Vec<&str>> = vec![
            vec![],
            vec!["0.2.0", "0.3.0"],
            vec!["0.1.0"],
            vec!["0.0.9"],
            vec![""],
            vec!["1.2"],
            vec!["1.2.3.4"],
            vec!["v1.2.3"],
            vec!["01.2.3"],
            vec!["1.02.3"],
            vec!["1.2.03"],
            vec!["1.2.3-rc.1"],
            vec!["-1.2.3"],
            vec!["1.2.x"],
            vec![" 1.2.3"],
            vec!["1.2.3\n"],
            vec!["1.2.3\n4.5.6"],
            vec!["1234567890.0.0"],
        ];
        for args in cases {
            let o = bump(&dir, &args);
            assert_eq!(o.status.code(), Some(2), "{args:?}: {}", text(&o));
            assert!(snapshot(&dir) == before, "{args:?}: something changed");
        }
    }

    #[test]
    fn bump_version_puts_everything_back_when_cargo_fails() {
        let dir = temp_workspace("bump_cargo_fails");
        let fake = dir.with_file_name("bump_cargo_fails_fake_cargo.sh");
        fs::write(&fake, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        let before = snapshot(&dir);
        let o = bump_with(&dir, fake.to_str().unwrap(), &["0.2.0"]);
        assert_eq!(o.status.code(), Some(1), "{}", text(&o));
        assert!(text(&o).contains("just setup"), "{}", text(&o));
        assert!(snapshot(&dir) == before);
    }

    #[test]
    fn bump_version_needs_cargo_toml_and_cargo_lock() {
        let dir = common::test_dir("bump_no_files");
        let o = bump(&dir, &["0.2.0"]);
        assert_eq!(o.status.code(), Some(1), "{}", text(&o));
        assert!(text(&o).contains("Cargo.toml"));
        assert!(listing(&dir).is_empty());

        let dir = temp_workspace("bump_no_lock");
        fs::remove_file(dir.join("Cargo.lock")).unwrap();
        let o = bump(&dir, &["0.2.0"]);
        assert_eq!(o.status.code(), Some(1), "{}", text(&o));
        assert!(text(&o).contains("Cargo.lock"));
    }
}
