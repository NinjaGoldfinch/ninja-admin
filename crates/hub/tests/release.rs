//! Checks on the release and deploy workflows (P0-08) and on the scripts they
//! call. GitHub cannot run in a test, so the workflows are read as text, as
//! `gate.rs` does for ci.yml, and the scripts are run on files under the test
//! directory. No test opens a socket or writes an executable file; the smoke
//! script, which binds loopback ports, is run by the release workflow only.
//!
//! Each test names the box of task P0-08 it proves, or `[requirement]`.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn repo_file(name: &str) -> String {
    let path = root().join(name);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

fn release() -> String {
    repo_file(".github/workflows/release.yml")
}

fn deploy() -> String {
    repo_file(".github/workflows/deploy.yml")
}

/// The `jobs:` block split into (name, body), at two-space indentation.
fn jobs(yaml: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut in_jobs = false;
    for line in yaml.lines() {
        if line == "jobs:" {
            in_jobs = true;
            continue;
        }
        if !in_jobs {
            continue;
        }
        let is_header = line.starts_with("  ")
            && !line.starts_with("   ")
            && !line.trim_start().starts_with('#')
            && line.trim_end().ends_with(':');
        if is_header {
            out.push((line.trim().trim_end_matches(':').to_string(), String::new()));
        } else if let Some((_, body)) = out.last_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    out
}

fn job(yaml: &str, name: &str) -> String {
    jobs(yaml)
        .into_iter()
        .find(|(n, _)| n == name)
        .unwrap_or_else(|| panic!("no job `{name}`"))
        .1
}

/// The text of every `run:` block, inline or multi-line.
fn run_blocks(yaml: &str) -> Vec<String> {
    let lines: Vec<&str> = yaml.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let indent = line.len() - line.trim_start().len();
        let trimmed = line.trim_start();
        let key = trimmed.strip_prefix("- ").unwrap_or(trimmed);
        let key_indent = indent + (trimmed.len() - key.len());
        i += 1;
        let Some(rest) = key.strip_prefix("run:") else {
            continue;
        };
        let rest = rest.trim();
        if rest == "|" || rest == ">" {
            let mut block = String::new();
            while i < lines.len() {
                let l = lines[i];
                let ind = l.len() - l.trim_start().len();
                if !l.trim().is_empty() && ind <= key_indent {
                    break;
                }
                block.push_str(l.trim());
                block.push('\n');
                i += 1;
            }
            out.push(block);
        } else {
            out.push(rest.to_string());
        }
    }
    out
}

fn pos(text: &str, needle: &str) -> usize {
    text.find(needle)
        .unwrap_or_else(|| panic!("`{needle}` not found"))
}

fn scripts() -> Vec<PathBuf> {
    let dir = root().join("scripts");
    let mut v: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("scripts dir")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "sh"))
        .collect();
    v.sort();
    v
}

const BIN: &str = "target/x86_64-unknown-linux-musl/release/ninja-admin-hub";

// ---- helper self-checks

#[test]
fn helpers_split_jobs_and_run_blocks() {
    let yaml = "name: x\njobs:\n  # note\n  a:\n    steps:\n      - run: one\n      - name: n\n        run: |\n          two\n          three\n        env:\n          K: v\n  b:\n    x: y\n";
    let j = jobs(yaml);
    assert_eq!(j.len(), 2);
    assert_eq!(j[0].0, "a");
    assert_eq!(j[1].0, "b");
    assert_eq!(run_blocks(yaml), ["one", "two\nthree\n"]);
}

// ---- scripts

#[cfg(target_os = "linux")]
mod scripts_run {
    use super::*;
    use std::process::{Command, Output};

    fn sh(script: &str, args: &[&str]) -> Output {
        Command::new("bash")
            .arg(root().join("scripts").join(script))
            .args(args)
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

    fn manifest() -> String {
        root().join("Cargo.toml").to_string_lossy().into_owned()
    }

    fn version_tag() -> String {
        format!("v{}", env!("CARGO_PKG_VERSION"))
    }

    const HEX: &str = "0123456789abcdef0123456789abcdef01234567";
    const OTHER: &str = "fedcba9876543210fedcba9876543210fedcba98";
    const WHEN: &str = "2026-12-10T01:02:03Z";

    // [box 1]
    #[test]
    fn version_script_accepts_the_matching_tag() {
        let tag = version_tag();
        let o = sh("release-version.sh", &[&manifest(), &tag]);
        assert!(o.status.success(), "{}", text(&o));
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), tag);
        let o = sh("release-version.sh", &[&manifest()]);
        assert!(o.status.success());
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), tag);
    }

    // [box 1]
    #[test]
    fn version_script_refuses_a_tag_that_does_not_match() {
        for bad in [
            "v9.9.9".to_string(),
            env!("CARGO_PKG_VERSION").to_string(),
            format!("{}-x", version_tag()),
        ] {
            let o = sh("release-version.sh", &[&manifest(), &bad]);
            assert!(!o.status.success(), "{bad} was accepted");
            let t = text(&o);
            assert!(t.contains("::error::"), "{t}");
            assert!(t.contains(&bad), "{t}");
            assert!(t.contains(&version_tag()), "{t}");
        }
    }

    // [box 1]
    #[test]
    fn version_script_reads_the_workspace_package_section_only() {
        let dir = common::test_dir("release_version_section");
        let file = dir.join("Cargo.toml");
        fs::write(
            &file,
            "[workspace.dependencies]\nversion = \"7.7.7\"\n\n[workspace.package]\nedition = \"2024\"\nversion = \"1.2.3\"\n\n[other]\nversion = \"4.4.4\"\n",
        )
        .unwrap();
        let o = sh("release-version.sh", &[&file.to_string_lossy(), "v1.2.3"]);
        assert!(o.status.success(), "{}", text(&o));
        let o = sh("release-version.sh", &[&file.to_string_lossy(), "v7.7.7"]);
        assert!(!o.status.success());
    }

    // [box 1]
    #[test]
    fn version_script_fails_without_a_workspace_version() {
        let dir = common::test_dir("release_version_none");
        let file = dir.join("Cargo.toml");
        fs::write(&file, "[package]\nversion = \"1.0.0\"\n").unwrap();
        let o = sh("release-version.sh", &[&file.to_string_lossy()]);
        assert!(!o.status.success());
        assert!(text(&o).contains("::error::"));
    }

    // [box 5]
    #[test]
    fn check_version_accepts_the_binary_with_its_commit() {
        let bin = env!("CARGO_BIN_EXE_ninja-admin-hub");
        let o = sh(
            "release-check-version.sh",
            &[bin, env!("CARGO_PKG_VERSION"), hub::build_info::COMMIT],
        );
        assert!(o.status.success(), "{}", text(&o));
    }

    // [box 5]
    #[test]
    fn check_version_refuses_another_commit_or_version() {
        let bin = env!("CARGO_BIN_EXE_ninja-admin-hub");
        let o = sh(
            "release-check-version.sh",
            &[bin, env!("CARGO_PKG_VERSION"), OTHER],
        );
        assert!(!o.status.success());
        assert!(text(&o).contains("::error::"));
        let o = sh(
            "release-check-version.sh",
            &[bin, "9.9.9", hub::build_info::COMMIT],
        );
        assert!(!o.status.success());
    }

    fn package(dir: &Path, tag: &str, commit: &str, when: &str) -> (Output, PathBuf) {
        let bin = dir.join("hub-binary");
        fs::write(&bin, b"not really a binary").unwrap();
        let out = dir.join("out");
        let o = sh(
            "release-package.sh",
            &[
                &bin.to_string_lossy(),
                tag,
                commit,
                when,
                &out.to_string_lossy(),
            ],
        );
        (o, out)
    }

    // [box 2]
    #[test]
    fn package_has_one_top_level_directory_with_binary_and_version_json() {
        let dir = common::test_dir("release_package");
        let (o, out) = package(&dir, "v1.2.3", HEX, WHEN);
        assert!(o.status.success(), "{}", text(&o));
        let tar = out.join("ninja-admin-hub-x86_64-linux.tar.gz");
        let list = Command::new("tar").arg("-tzf").arg(&tar).output().unwrap();
        assert!(list.status.success());
        let mut names: Vec<String> = String::from_utf8_lossy(&list.stdout)
            .lines()
            .map(|l| l.trim_end_matches('/').to_string())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "ninja-admin-hub",
                "ninja-admin-hub/ninja-admin-hub",
                "ninja-admin-hub/version.json"
            ]
        );
        let x = dir.join("x");
        fs::create_dir_all(&x).unwrap();
        let un = Command::new("tar")
            .arg("-xzpf")
            .arg(&tar)
            .arg("-C")
            .arg(&x)
            .status()
            .unwrap();
        assert!(un.success());
        let json: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(x.join("ninja-admin-hub/version.json")).unwrap(),
        )
        .unwrap();
        let obj = json.as_object().unwrap();
        assert_eq!(obj.len(), 3);
        assert_eq!(obj["version"], "1.2.3");
        assert_eq!(obj["commit"], HEX);
        assert_eq!(obj["built_at"], WHEN);
        assert_eq!(
            fs::read(x.join("ninja-admin-hub/ninja-admin-hub")).unwrap(),
            b"not really a binary"
        );
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(x.join("ninja-admin-hub/ninja-admin-hub"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
    }

    // [box 2]
    #[test]
    fn package_writes_a_checksums_file_that_verifies() {
        let dir = common::test_dir("release_package_sums");
        let (o, out) = package(&dir, "v1.2.3", HEX, WHEN);
        assert!(o.status.success(), "{}", text(&o));
        let sums = fs::read_to_string(out.join("SHA256SUMS")).unwrap();
        assert_eq!(sums.lines().count(), 1);
        assert!(
            sums.trim_end()
                .ends_with("  ninja-admin-hub-x86_64-linux.tar.gz")
        );
        let c = Command::new("sha256sum")
            .args(["--strict", "-c", "SHA256SUMS"])
            .current_dir(&out)
            .output()
            .unwrap();
        assert!(c.status.success(), "{}", text(&c));
    }

    // [box 2]
    #[test]
    fn package_refuses_bad_inputs() {
        let dir = common::test_dir("release_package_bad");
        for (tag, commit, when) in [
            ("1.2.3", HEX, WHEN),
            ("v1.2", HEX, WHEN),
            ("v1.2.3\"x", HEX, WHEN),
            ("v1.2.3", "abc123", WHEN),
            ("v1.2.3", &HEX.to_uppercase(), WHEN),
            ("v1.2.3", HEX, "yesterday"),
            ("v1.2.3", HEX, "2026-12-10 01:02:03Z"),
        ] {
            let (o, out) = package(&dir, tag, commit, when);
            assert!(!o.status.success(), "{tag} {commit} {when} was accepted");
            assert!(!out.join("SHA256SUMS").exists());
            let _ = fs::remove_dir_all(&out);
        }
        let o = sh(
            "release-package.sh",
            &[
                &dir.join("missing").to_string_lossy(),
                "v1.2.3",
                HEX,
                WHEN,
                &dir.join("out2").to_string_lossy(),
            ],
        );
        assert!(!o.status.success());
    }

    #[test]
    fn every_script_parses_with_bash() {
        for path in super::scripts() {
            let o = Command::new("bash").arg("-n").arg(&path).output().unwrap();
            assert!(o.status.success(), "{}: {}", path.display(), text(&o));
        }
    }
}

// ---- release.yml

// [box 1]
#[test]
fn release_checks_the_tag_against_the_workspace_version() {
    let build = job(&release(), "build");
    assert!(build.contains("bash scripts/release-version.sh Cargo.toml \"$REF_NAME\""));
    assert!(build.contains("REF_NAME: ${{ github.ref_name }}"));
    assert!(pos(&build, "release-version.sh") < pos(&build, "cargo build"));
    assert!(release().contains("tags: ['v*']"));
}

#[test]
fn every_script_starts_strict_and_never_traces() {
    let all = scripts();
    assert_eq!(all.len(), 4, "{all:?}");
    for path in all {
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().next(), Some("#!/usr/bin/env bash"));
        assert!(text.contains("\nset -euo pipefail\n"), "{}", path.display());
        assert!(!text.contains("set -x"), "{}", path.display());
        assert!(!text.contains("printenv"), "{}", path.display());
    }
}

// [box 2]
#[test]
fn release_builds_a_static_musl_binary_and_packages_it() {
    let build = job(&release(), "build");
    assert!(build.contains(
        "cargo build --release --locked -p ninja-admin-hub --target x86_64-unknown-linux-musl"
    ));
    assert!(build.contains("rustup target add x86_64-unknown-linux-musl"));
    assert!(build.contains("rustup toolchain install --no-self-update"));
    assert!(!build.contains("stable"));
    assert!(build.contains("sudo apt-get update -qq && sudo apt-get install -y -qq musl-tools"));
    assert!(build.contains("grep -Eq 'static(ally|-pie) linked'"));
    assert!(pos(&build, "cargo build") < pos(&build, "static(ally|-pie)"));
    assert!(pos(&build, "static(ally|-pie)") < pos(&build, "release-package.sh"));
    assert!(build.contains("scripts/release-package.sh"));
    let publish = job(&release(), "release");
    assert!(publish.contains("ninja-admin-hub-x86_64-linux.tar.gz SHA256SUMS"));
    assert!(publish.contains("sha256sum --strict -c SHA256SUMS"));
}

// [box 3]
#[test]
fn deploy_uses_the_shared_deploy_action_with_env_and_version() {
    let d = deploy();
    assert!(d.contains("uses: NinjaGoldfinch/ninja-actions/deploy@v1"));
    assert!(d.contains("\n  workflow_dispatch:"));
    assert!(d.contains("\n  workflow_call:"));
    let dispatch = &d[pos(&d, "workflow_dispatch:")..pos(&d, "workflow_call:")];
    assert!(dispatch.contains("      env:"));
    assert!(dispatch.contains("options: [staging, prod]"));
    assert!(dispatch.contains("default: staging"));
    assert!(dispatch.contains("      version:"));
    assert!(dispatch.contains("      break_glass:"));
    let call = &d[pos(&d, "workflow_call:")..pos(&d, "\npermissions:")];
    assert!(call.contains("      env:"));
    assert!(call.contains("      version:"));
    let dep = job(&d, "deploy");
    assert!(dep.contains("environment: ${{ inputs.env }}"));
    assert!(dep.contains("group: deploy-${{ inputs.env }}"));
    assert!(dep.contains("cancel-in-progress: false"));
    assert!(dep.contains("runs-on: [self-hosted, linux, proxmox]"));
    assert!(dep.contains("service: ${{ env.SERVICE }}"));
    assert!(dep.contains("host: ${{ vars.DEPLOY_HOST }}"));
    assert!(dep.contains("known-hosts: ${{ vars.DEPLOY_KNOWN_HOSTS }}"));
    assert!(dep.contains("ssh-key: ${{ secrets.DEPLOY_SSH_KEY }}"));
    assert!(d.contains("SERVICE: ninja-admin-hub"));
}

// [box 3]
#[test]
fn deploy_asset_is_the_one_the_package_script_writes() {
    let script = repo_file("scripts/release-package.sh");
    assert!(script.contains("name=\"ninja-admin-hub\""));
    assert!(script.contains("asset=\"$name-x86_64-linux.tar.gz\""));
    assert!(deploy().contains("ASSET: ninja-admin-hub-x86_64-linux.tar.gz"));
    assert!(release().contains("ninja-admin-hub-x86_64-linux.tar.gz SHA256SUMS"));
}

// [box 3]
#[test]
fn staging_follows_the_release_and_calls_deploy() {
    let s = job(&release(), "staging");
    assert!(s.contains("needs: release"));
    assert!(s.contains("uses: ./.github/workflows/deploy.yml"));
    assert!(s.contains("env: staging"));
    assert!(s.contains("version: ${{ github.ref_name }}"));
    assert!(s.contains("secrets: inherit"));
}

// [box 3]
#[test]
fn deploy_sets_and_requires_the_statuses() {
    let dep = job(&deploy(), "deploy");
    assert!(
        dep.contains(
            "set-status: ${{ inputs.env == 'prod' && 'prod/deployed' || 'staging/smoke' }}"
        )
    );
    assert!(dep.contains(
        "require-status: ${{ inputs.env == 'prod' && 'staging/smoke prod/deployed' || '' }}"
    ));
    assert!(
        dep.contains("unverified-reason: ${{ inputs.env == 'prod' && inputs.break_glass || '' }}")
    );
    let d = deploy();
    let comment: Vec<&str> = d.lines().filter_map(|l| l.strip_prefix("# ")).collect();
    assert!(comment.join(" ").contains("no public staging URL"));
}

// [box 3]
#[test]
fn deploy_check_job_refuses_other_environments_and_versions() {
    let check = job(&deploy(), "check");
    assert!(check.contains("staging | prod) ;;"));
    assert!(check.contains("^v[0-9]+\\.[0-9]+\\.[0-9]+(-[0-9A-Za-z.]+)?$"));
    assert!(job(&deploy(), "deploy").contains("needs: check"));
}

// [box 4]
#[test]
fn pull_requests_that_touch_release_run_the_build_only() {
    let r = release();
    let on = &r[pos(&r, "\non:")..pos(&r, "\npermissions:")];
    assert!(on.contains("  pull_request:"));
    assert!(on.contains("- .github/workflows/release.yml"));
    assert!(on.contains("'scripts/release-*.sh'"));
    assert!(!r.contains("pull_request_target"));
    let build = job(&r, "build");
    assert!(build.contains("runs-on: ubuntu-24.04"));
    assert!(!build.contains("self-hosted"));
    assert!(!build.contains("write"));
    assert!(!build.contains("gh release"));
    for name in ["ci", "release", "staging"] {
        assert!(
            job(&r, name).contains("if: github.event_name == 'push'"),
            "{name} is not push-only"
        );
    }
    for name in ["release", "staging"] {
        assert!(job(&r, name).contains("startsWith(github.ref, 'refs/tags/v')"));
    }
    let upload = &build[pos(&build, "Keep the release files")..];
    assert!(upload.contains("if: github.event_name == 'push'"));
    assert!(upload.contains("if-no-files-found: error"));
    for (name, body) in jobs(&r) {
        if name != "release" {
            assert!(!body.contains("gh release"), "{name}");
        }
    }
    assert!(job(&r, "release").contains("gh release create"));
}

// [requirement]
#[test]
fn release_runs_the_gate_before_publishing() {
    let r = release();
    assert!(job(&r, "ci").contains("uses: ./.github/workflows/ci.yml"));
    assert!(job(&r, "release").contains("needs: [ci, build]"));
    let ci = repo_file(".github/workflows/ci.yml");
    assert!(ci.contains("\n  workflow_call:\n"));
}

// [box 5]
#[test]
fn release_sets_the_commit_and_build_time_and_checks_the_version() {
    let build = job(&release(), "build");
    let step = &build[pos(&build, "- name: Build the hub")..];
    let step = &step[..step.find("- name: The binary is static").unwrap()];
    assert!(step.contains("export NINJA_ADMIN_HUB_COMMIT=\"$COMMIT\""));
    assert!(step.contains("export NINJA_ADMIN_HUB_BUILT_AT=\"$BUILT_AT\""));
    assert!(!step.contains("${{ env."));
    assert!(build.contains("COMMIT=$SHA"));
    assert!(build.contains("SHA: ${{ github.sha }}"));
    assert!(build.contains("git rev-parse HEAD"));
    assert!(build.contains("date -u +%Y-%m-%dT%H:%M:%SZ"));
    assert!(build.contains(
        "release-check-version.sh target/x86_64-unknown-linux-musl/release/ninja-admin-hub \"${VERSION#v}\" \"$COMMIT\""
    ));
    assert!(pos(&build, "cargo build") < pos(&build, "release-check-version.sh"));
}

// [requirement]
#[test]
fn release_builds_the_ui_first_and_proves_the_binary_serves_it() {
    let build = job(&release(), "build");
    assert!(build.contains("run: just npm-install build-web"));
    assert!(pos(&build, "just npm-install build-web") < pos(&build, "cargo build"));
    let smoke = format!("bash scripts/release-smoke.sh {BIN} web/dist ");
    assert!(build.contains(&smoke), "no smoke step");
    assert!(pos(&build, "cargo build") < pos(&build, "release-smoke.sh"));
    assert!(pos(&build, "release-smoke.sh") < pos(&build, "release-package.sh"));
    let script = repo_file("scripts/release-smoke.sh");
    assert!(script.contains("unset NINJA_ADMIN_HUB_READ_TOKEN_SHA256"));
    assert!(script.contains("curl --fail --silent --show-error --max-time"));
    assert!(script.contains("trap cleanup EXIT"));
    assert!(script.contains("cmp \"$work/index.html\" \"$dist/index.html\""));
    assert!(script.contains("$dist/assets"));
    assert!(script.contains("127.0.0.1:18580"));
    assert!(script.contains("127.0.0.1:18581"));
    assert!(!script.contains("0.0.0.0"));
}

// [requirement]
#[test]
fn permissions_are_the_narrowest_each_job_needs() {
    for (file, text) in [("release.yml", release()), ("deploy.yml", deploy())] {
        let head = &text[..pos(&text, "\njobs:")];
        assert!(
            head.contains("\npermissions:\n  contents: read\n"),
            "{file}: no top-level read-only token"
        );
        for banned in ["write-all", "id-token", "pull_request_target"] {
            assert!(!text.contains(banned), "{file}: {banned}");
        }
        for (name, body) in jobs(&text) {
            assert!(
                body.contains("timeout-minutes:")
                    || body.contains("uses:") && !body.contains("runs-on"),
                "{file}: job {name} has no timeout"
            );
            let writes_contents = body.contains("contents: write");
            assert_eq!(writes_contents, name == "release", "{file}: {name}");
            let writes_status = body.contains("statuses: write");
            assert_eq!(
                writes_status,
                matches!(name.as_str(), "deploy" | "staging"),
                "{file}: {name}"
            );
        }
    }
}

// [requirement]
#[test]
fn run_blocks_hold_no_expressions_and_no_secrets() {
    for (file, text) in [("release.yml", release()), ("deploy.yml", deploy())] {
        for block in run_blocks(&text) {
            assert!(!block.contains("${{"), "{file}: expression in run: {block}");
            assert!(!block.contains("set -x"), "{file}: {block}");
            assert!(!block.contains("printenv"), "{file}: {block}");
            assert!(!block.contains("env |"), "{file}: {block}");
        }
        assert!(!text.contains("set -x"));
        let secret_lines: Vec<&str> = text
            .lines()
            .filter(|l| l.contains("${{ secrets."))
            .collect();
        for l in &secret_lines {
            assert!(
                l.trim_start()
                    .starts_with("ssh-key: ${{ secrets.DEPLOY_SSH_KEY }}"),
                "{file}: {l}"
            );
        }
    }
    assert_eq!(
        deploy().matches("${{ secrets.").count(),
        1,
        "one secret reference in deploy.yml"
    );
    assert_eq!(release().matches("${{ secrets.").count(), 0);
}

// [requirement]
#[test]
fn workflows_name_no_host_and_no_other_outside_action() {
    for text in [release(), deploy()] {
        for line in text.lines() {
            let t = line.trim_start().trim_start_matches("- ").trim_start();
            if let Some(rest) = t.strip_prefix("uses:") {
                let name = rest.trim().split(['@', ' ']).next().unwrap();
                assert!(
                    matches!(
                        name,
                        "actions/checkout"
                            | "actions/setup-node"
                            | "actions/upload-artifact"
                            | "actions/download-artifact"
                            | "taiki-e/install-action"
                            | "NinjaGoldfinch/ninja-actions/deploy"
                    ) || name.starts_with("./.github/workflows/"),
                    "unexpected action {name}"
                );
            }
            assert!(!t.starts_with("host: ") || t == "host: ${{ vars.DEPLOY_HOST }}");
        }
    }
}
