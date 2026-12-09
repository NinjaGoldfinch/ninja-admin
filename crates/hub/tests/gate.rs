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
