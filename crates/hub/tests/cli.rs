mod common;

use std::fs;
use std::process::{Command, Output};

use hub::build_info::COMMIT;

const SECRET: &str = "config-secret-placeholder";

fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ninja-admin-hub"));
    c.env_remove("NINJA_ADMIN_HUB_READ_TOKEN_SHA256");
    c.env_remove("NINJA_ADMIN_HUB_SETUP_CODE_SHA256");
    // None of these may be set, so that no test starts a collector.
    c.env_remove("NINJA_ADMIN_HUB_GITHUB_CLIENT_ID");
    c.env_remove("NINJA_ADMIN_HUB_GITHUB_INSTALLATION_ID");
    c.env_remove("NINJA_ADMIN_HUB_GITHUB_APP_KEY_B64");
    c.env_remove(hub::secrets::CLOUDFLARE_TOKEN_VAR);
    c.env_remove(hub::secrets::RELEASE_SIGNING_KEY_VAR);
    c
}

fn text_of(o: &Output) -> String {
    text(o)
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

#[test]
fn check_says_whether_the_github_app_is_set_and_never_shows_a_value() {
    let dir = common::test_dir("cli_github_app");
    let cfg = dir.join("hub.toml");
    fs::write(&cfg, common::config_text(&dir.join("hub.sqlite3"))).unwrap();
    let check = |envs: &[(&str, &str)]| {
        let mut c = bin();
        c.arg("--config").arg(&cfg).arg("--check");
        for (k, v) in envs {
            c.env(k, v);
        }
        c.output().unwrap()
    };
    let o = check(&[]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("GitHub App unset"), "{}", text(&o));
    // A throwaway key made for the tests: it protects nothing (see keys/README.md).
    let key = hub::base64::encode_std(include_bytes!("keys/throwaway-rsa-2048.pem"));
    let all = [
        ("NINJA_ADMIN_HUB_GITHUB_CLIENT_ID", "Iv1.cli0client0id"),
        ("NINJA_ADMIN_HUB_GITHUB_INSTALLATION_ID", "9001"),
        ("NINJA_ADMIN_HUB_GITHUB_APP_KEY_B64", key.as_str()),
    ];
    let o = check(&all);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("GitHub App set"), "{}", text(&o));
    for (_, value) in all {
        assert!(!text(&o).contains(value), "{}", text(&o));
    }
    // Two of three: the hub refuses and names the missing one.
    let o = check(&all[..2]);
    assert!(!o.status.success());
    assert!(
        text(&o).contains("NINJA_ADMIN_HUB_GITHUB_APP_KEY_B64"),
        "{}",
        text(&o)
    );
    assert!(!text(&o).contains("Iv1.cli0client0id"), "{}", text(&o));
}

#[test]
fn check_accepts_an_ingest_url_and_refuses_a_bad_one_without_showing_it() {
    // `--check` only reads the config: nothing connects to the URL.
    let dir = common::test_dir("cli_ingest");
    let cfg = dir.join("hub.toml");
    let base = common::config_text(&dir.join("hub.sqlite3"));
    fs::write(
        &cfg,
        format!("{base}\n[ingest]\nurl = \"http://ingest:9091\"\n"),
    )
    .unwrap();
    let o = bin()
        .arg("--config")
        .arg(&cfg)
        .arg("--check")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", text(&o));

    fs::write(
        &cfg,
        format!("{base}\n[ingest]\nurl = \"http://marker-host-q7.example.com\"\n"),
    )
    .unwrap();
    let o = bin()
        .arg("--config")
        .arg(&cfg)
        .arg("--check")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    let t = text(&o);
    assert!(t.contains("ingest.url"), "{t}");
    assert!(!t.contains("marker-host-q7"), "{t}");
}

#[test]
fn check_says_whether_sign_in_and_the_setup_code_are_set_and_never_the_digest() {
    let dir = common::test_dir("cli_check_auth");
    let cfg = dir.join("hub.toml");
    let digest = common::sha256_hex(common::SETUP_CODE);
    let run = |auth: bool, var: Option<&str>| {
        let mut text = common::config_text(&dir.join("hub.sqlite3"));
        if auth {
            text += &common::auth_config_text();
        }
        fs::write(&cfg, text).unwrap();
        let mut c = bin();
        c.arg("--config").arg(&cfg).arg("--check");
        if let Some(v) = var {
            c.env("NINJA_ADMIN_HUB_SETUP_CODE_SHA256", v);
        }
        let o = c.output().unwrap();
        (o.status.success(), text_of(&o))
    };
    let (ok, t) = run(false, None);
    assert!(
        ok && t.contains("sign-in not configured; setup code unset"),
        "{t}"
    );
    let (ok, t) = run(true, Some(&digest));
    assert!(
        ok && t.contains("sign-in configured; setup code set"),
        "{t}"
    );
    assert!(
        !t.contains(&digest) && !t.contains(common::SETUP_CODE),
        "{t}"
    );
    // A value that is not 64 hex characters stops the hub and names the variable only.
    let (ok, t) = run(true, Some("not-a-digest-value"));
    assert!(!ok);
    assert!(t.contains("NINJA_ADMIN_HUB_SETUP_CODE_SHA256"), "{t}");
    assert!(!t.contains("not-a-digest-value"), "{t}");
}

#[test]
fn forget_passkeys_deletes_every_passkey_and_session_and_starts_no_listener() {
    let dir = common::test_dir("cli_forget");
    let db_path = dir.join("hub.sqlite3");
    let cfg = dir.join("hub.toml");
    fs::write(
        &cfg,
        common::config_text(&db_path) + &common::auth_config_text(),
    )
    .unwrap();
    {
        let db = hub::db::Db::open(&db_path).unwrap();
        assert!(db.insert_passkey(&[1; 16], &[4; 65], 0, 1, 8).unwrap());
        assert!(db.insert_passkey(&[2; 16], &[4; 65], 0, 1, 8).unwrap());
        db.sign_in(1, 0, &[9; 32], 1, 32).unwrap();
        db.sign_in(2, 0, &[8; 32], 1, 32).unwrap();
        db.sign_in(2, 0, &[7; 32], 1, 32).unwrap();
    }
    let o = bin()
        .arg("--config")
        .arg(&cfg)
        .arg("--forget-passkeys")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", text_of(&o));
    assert_eq!(
        String::from_utf8_lossy(&o.stdout).trim(),
        "removed 2 passkeys and 3 sessions"
    );
    assert!(
        String::from_utf8_lossy(&o.stderr).is_empty(),
        "{}",
        text_of(&o)
    );
    let db = hub::db::Db::open(&db_path).unwrap();
    assert_eq!(db.passkey_count().unwrap(), 0);
    assert!(db.session(&[9; 32]).unwrap().is_none());
    // A second run finds nothing.
    let o = bin()
        .arg("--config")
        .arg(&cfg)
        .arg("--forget-passkeys")
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&o.stdout).trim(),
        "removed 0 passkeys and 0 sessions"
    );
}

#[test]
fn check_says_whether_the_signing_key_and_tagger_are_set_and_shows_only_the_fingerprint() {
    let dir = common::test_dir("cli_release_signing");
    let cfg = dir.join("hub.toml");
    let base = common::config_text(&dir.join("hub.sqlite3"));
    fs::write(&cfg, &base).unwrap();
    let check = |key: Option<&str>| {
        let mut c = bin();
        c.arg("--config").arg(&cfg).arg("--check");
        if let Some(k) = key {
            c.env(hub::secrets::RELEASE_SIGNING_KEY_VAR, k);
        }
        c.output().unwrap()
    };
    let o = check(None);
    assert!(o.status.success(), "{}", text(&o));
    assert!(
        text(&o).contains("release signing key unset; release tagger unset"),
        "{}",
        text(&o)
    );
    // A throwaway key made for the tests: it protects nothing (see keys/README.md).
    let value = hub::base64::encode_std(include_bytes!("keys/throwaway-ed25519-openssh"));
    fs::write(
        &cfg,
        format!("{base}\n[release_signing]\ntagger_name = \"Tagger Name Marker\"\ntagger_email = \"marker@example.com\"\n"),
    )
    .unwrap();
    let o = check(Some(&value));
    assert!(o.status.success(), "{}", text(&o));
    let t = text(&o);
    assert!(
        t.contains("release signing key set (SHA256:QfToW2S+8HcpZ258qUNDfEOtXAPFtqKQgmsDKSZFEo4); release tagger set"),
        "{t}"
    );
    assert!(
        !t.contains(&value)
            && !t.contains("Tagger Name Marker")
            && !t.contains("marker@example.com"),
        "{t}"
    );
    let o = check(Some("bm90IGEga2V5"));
    assert!(!o.status.success());
    let t = text(&o);
    assert!(
        t.contains("NINJA_ADMIN_HUB_RELEASE_SIGNING_KEY_B64") && !t.contains("bm90IGEga2V5"),
        "{t}"
    );
}
