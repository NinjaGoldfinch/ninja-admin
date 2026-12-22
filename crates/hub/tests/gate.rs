//! Checks on the repository's gate: the toolchain pin, the justfile and
//! CLAUDE.md. They read files only and need no network.

use std::fs;
use std::path::PathBuf;

fn repo_file(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(name);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

/// The lines of one justfile recipe body, without indentation.
fn recipe_lines(justfile: &str, name: &str) -> Vec<String> {
    let header = format!("{name}:");
    let mut lines = justfile.lines();
    let found = lines.by_ref().any(|l| l.starts_with(&header));
    assert!(found, "recipe `{name}` is missing");
    lines
        .take_while(|l| l.is_empty() || l.starts_with(' ') || l.starts_with('\t'))
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

#[test]
fn toolchain_channel_is_an_exact_version() {
    let toml = repo_file("rust-toolchain.toml");
    let channel = toml
        .lines()
        .find_map(|l| l.trim().strip_prefix("channel"))
        .expect("no channel line")
        .trim_start_matches([' ', '='])
        .trim()
        .trim_matches('"')
        .to_string();
    let parts: Vec<&str> = channel.split('.').collect();
    assert_eq!(parts.len(), 3, "channel {channel:?} is not X.Y.Z");
    assert!(
        parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())),
        "channel {channel:?} is not X.Y.Z"
    );
}

#[test]
fn justfile_defines_setup_check_and_dev() {
    let justfile = repo_file("justfile");
    for name in ["setup", "check", "dev"] {
        assert!(
            justfile.lines().any(|l| l.starts_with(&format!("{name}:"))),
            "recipe `{name}` is missing"
        );
    }
}

#[test]
fn check_runs_every_step_in_order() {
    let justfile = repo_file("justfile");
    let header = justfile
        .lines()
        .find(|l| l.starts_with("check:"))
        .expect("recipe `check` is missing");
    let steps: Vec<&str> = header
        .trim_start_matches("check:")
        .split_whitespace()
        .collect();
    assert_eq!(
        steps,
        [
            "fmt",
            "lint",
            "typecheck",
            "test-frontend",
            "test-screenshots",
            "build-web",
            "test-rust",
            "clippy"
        ]
    );
    for step in steps {
        assert!(
            justfile.lines().any(|l| l.starts_with(&format!("{step}:"))),
            "recipe `{step}` is missing"
        );
    }
}

/// The recipes that one recipe depends on, from its header line.
fn recipe_steps(justfile: &str, name: &str) -> Vec<String> {
    let header = format!("{name}:");
    justfile
        .lines()
        .find_map(|l| l.strip_prefix(&header))
        .unwrap_or_else(|| panic!("recipe `{name}` is missing"))
        .split_whitespace()
        .map(String::from)
        .collect()
}

#[test]
fn check_ci_runs_the_steps_of_check_with_the_rust_tests_once() {
    let justfile = repo_file("justfile");
    let expected: Vec<String> = recipe_steps(&justfile, "check")
        .into_iter()
        .flat_map(|step| match step.as_str() {
            "test-rust" => vec!["test-rust-ci".to_string(), "test-doc".to_string()],
            _ => vec![step],
        })
        .collect();
    let steps = recipe_steps(&justfile, "check-ci");
    assert_eq!(steps, expected);
    for step in steps {
        // Panics if the recipe does not exist.
        recipe_steps(&justfile, &step);
    }
}

#[test]
fn test_doc_is_the_rust_test_command_for_doctests() {
    let justfile = repo_file("justfile");
    let test = recipe_lines(&justfile, "test-rust");
    assert_eq!(test.len(), 1, "{test:?}");
    assert_eq!(
        recipe_lines(&justfile, "test-doc"),
        [format!("{} --doc", test[0])]
    );
}

#[test]
fn test_rust_ci_writes_fresh_reports_and_fails_on_a_failed_test() {
    let justfile = repo_file("justfile");
    let lines = recipe_lines(&justfile, "test-rust-ci");
    let at = |prefix: &str| {
        lines
            .iter()
            .position(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("no `{prefix}` line in {lines:?}"))
    };
    let cargo = at("cargo ");
    assert_eq!(lines.iter().filter(|l| l.starts_with("cargo ")).count(), 1);
    let command = format!("{} ", lines[cargo]);
    let mut needed = vec![
        "llvm-cov nextest".to_string(),
        "--profile ci".to_string(),
        "--ignore-run-fail".to_string(),
        "--cobertura".to_string(),
        "--output-path reports/coverage.xml".to_string(),
    ];
    let test = recipe_lines(&justfile, "test-rust");
    needed.extend(
        test[0]
            .split_whitespace()
            .filter(|w| w.starts_with("--"))
            .map(String::from),
    );
    for flag in needed {
        assert!(
            command.contains(&format!(" {flag} ")),
            "no {flag}: {command}"
        );
    }

    let remove = at("rm -f ");
    assert!(remove < cargo, "old reports are removed too late");
    for report in [
        "target/nextest/ci/junit.xml",
        "reports/junit.xml",
        "reports/coverage.xml",
    ] {
        assert!(lines[remove].contains(report), "{report} is not removed");
    }
    assert!(at("mkdir -p reports") < cargo);
    assert!(at("cp target/nextest/ci/junit.xml reports/junit.xml") > cargo);
    assert_eq!(
        lines.last().map(String::as_str),
        Some(r#"! grep -qE '<testsuites[^>]* (failures|errors)="[1-9]' reports/junit.xml"#),
        "the failure check must be the last line"
    );
}

#[test]
fn clippy_treats_warnings_as_errors() {
    let justfile = repo_file("justfile");
    let body = recipe_lines(&justfile, "clippy").join("\n");
    assert!(body.contains("cargo clippy"));
    assert!(body.contains("-D warnings"));
}

#[test]
fn cargo_test_and_clippy_run_offline_and_locked() {
    let justfile = repo_file("justfile");
    for recipe in ["test-rust", "clippy"] {
        for line in recipe_lines(&justfile, recipe) {
            assert!(line.contains("--offline"), "{recipe}: {line}");
            assert!(line.contains("--locked"), "{recipe}: {line}");
        }
    }
    let fmt = recipe_lines(&justfile, "fmt");
    assert_eq!(fmt, ["cargo fmt --all --check"]);
}

#[test]
fn test_and_clippy_switch_on_every_feature() {
    let justfile = repo_file("justfile");
    let test = recipe_lines(&justfile, "test-rust");
    assert!(test[0].contains("--all-features"), "{}", test[0]);
    let clippy = recipe_lines(&justfile, "clippy");
    assert!(clippy[0].contains("--all-features"), "{}", clippy[0]);
}

#[test]
fn claude_md_commands_section_names_the_gate() {
    let claude = repo_file("CLAUDE.md");
    let section = claude
        .split("\n## ")
        .find(|s| s.starts_with("Commands"))
        .expect("no Commands section");
    assert!(
        section.contains("`just check` is the gate."),
        "the Commands section does not name `just check` as the gate"
    );
}

fn workflow_files() -> Vec<(String, String)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows");
    let mut files = Vec::new();
    for entry in fs::read_dir(&dir).unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
    {
        let path = entry.expect("directory entry").path();
        let ext = path.extension().and_then(|e| e.to_str());
        if matches!(ext, Some("yml" | "yaml")) {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let text = fs::read_to_string(&path).expect("workflow is readable");
            files.push((name, text));
        }
    }
    files
}

/// Whether one `uses:` line is pinned the way this repository allows.
fn uses_is_pinned(line: &str) -> bool {
    let (value, comment) = match line.split_once('#') {
        Some((v, c)) => (v.trim(), Some(c.trim())),
        None => (line.trim(), None),
    };
    let value = value.trim_matches(['"', '\'']);
    if value.starts_with("./") {
        return true;
    }
    if value.starts_with("NinjaGoldfinch/ninja-actions/") && value.ends_with("@v1") {
        return true;
    }
    let Some((name, sha)) = value.rsplit_once('@') else {
        return false;
    };
    let version = comment
        .and_then(|c| c.strip_prefix('v'))
        .is_some_and(|c| c.starts_with(|ch: char| ch.is_ascii_digit()));
    name.contains('/') && sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit()) && version
}

#[test]
fn workflow_actions_are_pinned() {
    let files = workflow_files();
    assert!(
        !files.is_empty(),
        "no workflow file under .github/workflows"
    );
    for (name, text) in files {
        for line in text.lines() {
            let trimmed = line.trim_start().trim_start_matches("- ").trim_start();
            if let Some(rest) = trimmed.strip_prefix("uses:") {
                assert!(uses_is_pinned(rest), "{name}: unpinned action: {trimmed}");
            }
        }
    }
}

#[test]
fn pin_check_rejects_loose_references() {
    let sha = "3d3c42e5aac5ba805825da76410c181273ba90b1";
    assert!(uses_is_pinned(&format!(" actions/checkout@{sha} # v7.0.1")));
    assert!(uses_is_pinned(
        " NinjaGoldfinch/ninja-actions/test-report@v1"
    ));
    assert!(uses_is_pinned(" ./.github/actions/x"));
    assert!(!uses_is_pinned(" actions/checkout@v7"));
    assert!(!uses_is_pinned(&format!(" actions/checkout@{sha}")));
    assert!(!uses_is_pinned(
        " NinjaGoldfinch/ninja-actions/test-report@main"
    ));
}

#[test]
fn ci_runs_the_gate_on_pull_requests_and_main() {
    let ci = repo_file(".github/workflows/ci.yml");
    assert!(ci.contains("\n  pull_request:"), "no pull_request trigger");
    assert!(!ci.contains("pull_request_target"));
    assert!(ci.contains("branches: [main]"), "no push to main");
    assert!(
        ci.lines().any(|l| l.trim() == "run: just check-ci"),
        "no `just check-ci` step"
    );
    assert!(ci.lines().any(|l| l == "  check:"), "no job `check`");
    for second_run in ["cargo llvm-cov", "cargo test"] {
        assert!(!ci.contains(second_run), "ci.yml runs `{second_run}`");
    }
    assert!(
        ci.contains("if: always()\n        uses: NinjaGoldfinch/ninja-actions/test-report@v1"),
        "no test-report step under `if: always()`"
    );
}

fn package_json() -> String {
    repo_file("web/package.json")
}

#[test]
fn build_web_builds_the_ui_before_the_rust_steps() {
    let justfile = repo_file("justfile");
    assert_eq!(
        recipe_lines(&justfile, "build-web"),
        ["npm --prefix web run build"]
    );
    let header = justfile
        .lines()
        .find(|l| l.starts_with("check:"))
        .expect("recipe `check` is missing");
    let steps: Vec<&str> = header
        .trim_start_matches("check:")
        .split_whitespace()
        .collect();
    let at = |name: &str| steps.iter().position(|s| *s == name).unwrap();
    assert!(at("build-web") < at("test-rust"));
    assert!(at("build-web") < at("clippy"));
    let dev = justfile
        .lines()
        .find(|l| l.starts_with("dev:"))
        .expect("recipe `dev` is missing");
    assert!(dev.contains("build-web"), "{dev}");
}

#[test]
fn setup_installs_only_the_headless_shell() {
    let justfile = repo_file("justfile");
    let header = justfile
        .lines()
        .find(|l| l.starts_with("setup:"))
        .expect("recipe `setup` is missing");
    assert!(header.contains("playwright-browser"), "{header}");
    assert_eq!(
        recipe_lines(&justfile, "playwright-browser"),
        ["npm --prefix web run playwright:install"]
    );
    assert!(package_json().contains("\"playwright install --only-shell chromium\""));
}

#[test]
fn playwright_is_pinned_to_the_browser_on_the_box() {
    assert!(package_json().contains("\"playwright\": \"1.65.2\""));
}

#[test]
fn screenshot_suite_is_strict_and_has_a_reference_image() {
    let config = repo_file("web/vitest.screenshots.config.ts");
    for needle in [
        "...process.env",
        "FONTCONFIG_FILE",
        "headless: true",
        "allowedMismatchedPixels: 0",
        "threshold: 0.1",
    ] {
        assert!(config.contains(needle), "config lacks {needle}");
    }
    let package = package_json();
    let script = package
        .lines()
        .find(|l| l.contains("\"test:screenshots\""))
        .expect("no test:screenshots script");
    assert!(script.contains("--update=none"), "{script}");
    let update = package
        .lines()
        .find(|l| l.contains("\"screenshots\""))
        .expect("no screenshots script");
    assert!(update.contains("--update\""), "{update}");
    let fonts = repo_file("web/fixtures/fonts/screenshots.fonts.conf");
    assert!(!fonts.contains("<dir"), "fontconfig lists a font directory");
    assert!(!fonts.contains("<include"), "fontconfig includes a file");
    let png = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web/screenshots/shell.png");
    assert!(png.is_file(), "web/screenshots/shell.png is missing");
}

/// Whether a recipe line runs `npx`, or `npm` with `ci`, `install` or `i`.
fn installs_or_fetches(line: &str) -> bool {
    let words: Vec<&str> = line
        .split_whitespace()
        .map(|w| w.trim_matches(['"', '\'', '{', '}']))
        .collect();
    words.iter().enumerate().any(|(i, w)| {
        *w == "npx"
            || (*w == "npm"
                && words[i + 1..]
                    .iter()
                    .any(|next| matches!(*next, "ci" | "install" | "i")))
    })
}

#[test]
fn check_recipes_never_install_or_fetch() {
    let justfile = repo_file("justfile");
    let mut recipes = Vec::new();
    for gate in ["check", "check-ci"] {
        recipes.push(gate.to_string());
        recipes.extend(recipe_steps(&justfile, gate));
    }
    for recipe in recipes {
        for line in recipe_lines(&justfile, &recipe) {
            assert!(!installs_or_fetches(&line), "{recipe}: {line}");
        }
    }
}

#[test]
fn install_check_flags_installs_and_passes_runs() {
    for line in [
        "npm --prefix web ci",
        "npm install",
        "npx vitest",
        "npm --prefix web install",
    ] {
        assert!(installs_or_fetches(line), "{line}");
    }
    for line in [
        "npm --prefix web run check",
        "npm --prefix web test",
        "{{ if os() == \"linux\" { \"npm --prefix web run test:screenshots\" } else { \"echo skipped\" } }}",
    ] {
        assert!(!installs_or_fetches(line), "{line}");
    }
}
