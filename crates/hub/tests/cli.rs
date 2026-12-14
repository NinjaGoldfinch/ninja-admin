mod common;

use std::fs;
use std::process::{Command, Output};

use hub::build_info::COMMIT;

const SECRET: &str = "config-secret-placeholder";

fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ninja-admin-hub"));
    c.env_remove("NINJA_ADMIN_HUB_READ_TOKEN_SHA256");
    c
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[test]
fn version_prints_version_and_commit() {
    for flag in ["--version", "-V"] {
        let o = bin().arg(flag).output().unwrap();
        assert!(o.status.success());
        assert_eq!(
            String::from_utf8_lossy(&o.stdout).trim(),
            format!("ninja-admin-hub {} ({COMMIT})", env!("CARGO_PKG_VERSION"))
        );
    }
}

#[test]
fn version_does_not_read_the_config() {
    let o = bin()
        .args(["--config", "/nonexistent/hub.toml", "--version"])
        .output()
        .unwrap();
    assert!(o.status.success());
}

#[test]
fn check_refuses_an_unknown_key_and_names_it() {
    let dir = common::test_dir("cli_unknown");
    let cfg = dir.join("hub.toml");
    let body = common::config_text(&dir.join("hub.sqlite3")) + "bogus_key = 1\n";
    fs::write(&cfg, body).unwrap();
    let o = bin()
        .arg("--config")
        .arg(&cfg)
        .arg("--check")
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(text(&o).contains("bogus_key"), "{}", text(&o));
}

#[test]
fn check_refuses_a_secret_key_without_printing_its_value() {
    let dir = common::test_dir("cli_secret_key");
    let cfg = dir.join("hub.toml");
    let body = common::config_text(&dir.join("hub.sqlite3")).replace(
        "[storage]",
        &format!("[storage]\nread_token = \"{SECRET}\""),
    );
    fs::write(&cfg, body).unwrap();
    let o = bin()
        .arg(format!("--config={}", cfg.display()))
        .arg("--check")
        .output()
        .unwrap();
    assert!(!o.status.success());
    let t = text(&o);
    assert!(t.contains("read_token"), "{t}");
    assert!(!t.contains(SECRET), "{t}");
}

#[test]
fn check_accepts_a_good_config() {
    let dir = common::test_dir("cli_good");
    let cfg = dir.join("hub.toml");
    fs::write(&cfg, common::config_text(&dir.join("hub.sqlite3"))).unwrap();
    let o = bin()
        .arg("--config")
        .arg(&cfg)
        .arg("--check")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", text(&o));
}

#[test]
fn unknown_argument_is_refused() {
    let o = bin().arg("--token=abc").output().unwrap();
    assert!(!o.status.success());
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(stderr.contains("`--token`"), "{stderr}");
    assert!(!stderr.contains("abc"), "{stderr}");
}

#[test]
fn a_bare_argument_is_refused_without_being_shown() {
    let o = bin().arg("bare-value-placeholder").output().unwrap();
    assert!(!o.status.success());
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(
        stderr.contains("unexpected argument (not shown)"),
        "{stderr}"
    );
    assert!(!stderr.contains("bare-value-placeholder"), "{stderr}");
}

#[test]
fn check_does_not_echo_a_string_given_where_a_table_is_expected() {
    let dir = common::test_dir("cli_wrong_type");
    let cfg = dir.join("hub.toml");
    fs::write(&cfg, format!("storage = \"{SECRET}\"\n[server]\nlisten = \"127.0.0.1:1\"\nadmin_listen = \"127.0.0.1:2\"\n")).unwrap();
    let o = bin()
        .arg("--config")
        .arg(&cfg)
        .arg("--check")
        .output()
        .unwrap();
    assert!(!o.status.success());
    let t = text(&o);
    assert!(!t.contains(SECRET), "{t}");
    assert!(t.contains("expected"), "{t}");
}
