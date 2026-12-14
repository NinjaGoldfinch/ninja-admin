mod common;

use std::fs;
use std::io::Write;
use std::process::Command;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, header};
use contract::server::sha256_hex;
use hub::config::Config;
use hub::secrets::{
    GITHUB_APP_KEY_VAR, GITHUB_CLIENT_ID_VAR, GITHUB_INSTALLATION_ID_VAR, READ_TOKEN_VAR, Secrets,
};
use tower::ServiceExt;

const TOKEN: &str = "read-token-placeholder";
const WRONG: &str = "wrong-token-placeholder";

struct Buf(Arc<Mutex<Vec<u8>>>);

impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The binary with none of the GitHub App variables, so that a test never
/// starts a collector that could reach GitHub.
fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ninja-admin-hub"));
    for var in [
        GITHUB_CLIENT_ID_VAR,
        GITHUB_INSTALLATION_ID_VAR,
        GITHUB_APP_KEY_VAR,
    ] {
        c.env_remove(var);
    }
    c
}

fn lookup(value: &str) -> impl Fn(&str) -> Option<String> + '_ {
    move |k| (k == READ_TOKEN_VAR).then(|| value.to_string())
}

async fn call(router: axum::Router, path: &str, token: Option<&str>) {
    let mut req = Request::builder().uri(path);
    if let Some(t) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let _ = router
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn token_and_digest_never_reach_the_log() {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let writer = buf.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || Buf(writer.clone()))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let dir = common::test_dir("secrets_log");
    let config = Config::parse(&common::config_text(&dir.join("hub.sqlite3")), "t").unwrap();
    let digest = sha256_hex(TOKEN);
    let secrets = Secrets::from_lookup(lookup(&digest)).unwrap();
    let hub = hub::startup(&config, &secrets).unwrap();

    call(hub.admin.clone(), "/admin/v1/manifest", Some(TOKEN)).await;
    call(hub.admin.clone(), "/admin/v1/manifest", Some(WRONG)).await;
    call(hub.admin.clone(), "/admin/v1/status", None).await;
    call(hub.public.clone(), "/readyz", None).await;

    let log = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
    assert!(log.contains("admin read token is set"), "{log}");
    for needle in [TOKEN, WRONG, digest.as_str(), &digest[..16], &digest[48..]] {
        assert!(!log.contains(needle), "log holds {needle}");
    }
}

#[test]
fn invalid_value_error_names_the_variable_not_the_value() {
    let bad = "not-a-digest-value-placeholder";
    let err = Secrets::from_lookup(lookup(bad)).expect_err("must fail");
    for text in [err.to_string(), format!("{err:?}")] {
        assert!(text.contains(READ_TOKEN_VAR), "{text}");
        assert!(!text.contains(bad), "{text}");
    }
}

#[test]
fn unset_or_blank_value_means_no_token() {
    assert!(!Secrets::from_lookup(|_| None).unwrap().read_token_set());
    assert!(
        !Secrets::from_lookup(lookup("  \n"))
            .unwrap()
            .read_token_set()
    );
}

#[test]
fn debug_shows_only_set_or_unset() {
    let digest = sha256_hex(TOKEN);
    let set = format!("{:?}", Secrets::from_lookup(lookup(&digest)).unwrap());
    assert!(set.contains("<set>"), "{set}");
    assert!(!set.contains(&digest) && !set.contains(TOKEN), "{set}");
    let unset = format!("{:?}", Secrets::from_lookup(|_| None).unwrap());
    assert!(unset.contains("<unset>"), "{unset}");
}

#[test]
fn binary_check_never_prints_the_value() {
    let dir = common::test_dir("secrets_bin");
    let cfg = dir.join("hub.toml");
    fs::write(&cfg, common::config_text(&dir.join("hub.sqlite3"))).unwrap();
    let digest = sha256_hex(TOKEN);
    for (value, ok) in [
        (digest.as_str(), true),
        ("invalid-value-placeholder", false),
    ] {
        let o = bin()
            .arg("--config")
            .arg(&cfg)
            .arg("--check")
            .env(READ_TOKEN_VAR, value)
            .env("NINJA_ADMIN_HUB_LOG", "trace")
            .output()
            .unwrap();
        assert_eq!(o.status.success(), ok);
        let all = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        assert!(!all.contains(value), "{all}");
        if !ok {
            assert!(all.contains(READ_TOKEN_VAR), "{all}");
        }
    }
}

#[cfg(unix)]
#[test]
fn non_unicode_value_is_an_error_naming_the_variable() {
    use std::os::unix::ffi::OsStrExt;
    let dir = common::test_dir("secrets_non_unicode");
    let cfg = dir.join("hub.toml");
    fs::write(&cfg, common::config_text(&dir.join("hub.sqlite3"))).unwrap();
    let o = bin()
        .arg("--config")
        .arg(&cfg)
        .arg("--check")
        .env(READ_TOKEN_VAR, std::ffi::OsStr::from_bytes(b"\xff\xfe"))
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains(READ_TOKEN_VAR));
}

// ---- the GitHub App variables ----

const CLIENT_ID: &str = "Iv1.planted0client0id";

fn app_lookup<'a>(
    client: Option<&'a str>,
    installation: Option<&'a str>,
    key: Option<&'a str>,
) -> impl Fn(&str) -> Option<String> + 'a {
    move |k| {
        match k {
            GITHUB_CLIENT_ID_VAR => client,
            GITHUB_INSTALLATION_ID_VAR => installation,
            GITHUB_APP_KEY_VAR => key,
            _ => None,
        }
        .map(str::to_string)
    }
}

fn both_texts(e: &hub::secrets::SecretsError) -> [String; 2] {
    [e.to_string(), format!("{e:?}")]
}

#[test]
fn all_three_unset_or_blank_means_no_app() {
    assert!(!Secrets::from_lookup(|_| None).unwrap().github_app_set());
    let s = Secrets::from_lookup(app_lookup(Some(" "), Some(""), Some("\n"))).unwrap();
    assert!(!s.github_app_set() && s.github_app().is_none());
}

#[test]
fn all_three_set_gives_an_app() {
    let key = common::key_b64();
    let s = Secrets::from_lookup(app_lookup(Some(CLIENT_ID), Some("42"), Some(&key))).unwrap();
    assert!(s.github_app_set());
    let app = s.github_app().unwrap();
    assert_eq!(
        (app.client_id.as_str(), app.installation_id),
        (CLIENT_ID, 42)
    );
    let shown = format!("{s:?}");
    assert!(
        shown.contains("github_app") && shown.contains("<set>"),
        "{shown}"
    );
    for secret in [CLIENT_ID, key.as_str()] {
        assert!(!shown.contains(secret), "{shown}");
    }
    let unset = format!("{:?}", Secrets::from_lookup(|_| None).unwrap());
    assert!(
        unset.contains("github_app") && !unset.contains("<set>"),
        "{unset}"
    );
}

#[test]
fn some_but_not_all_is_an_error_naming_the_first_missing_variable() {
    let key = common::key_b64();
    let (c, i, k) = (Some(CLIENT_ID), Some("42"), Some(key.as_str()));
    let cases = [
        (app_lookup(c, None, None), GITHUB_INSTALLATION_ID_VAR),
        (app_lookup(None, i, None), GITHUB_CLIENT_ID_VAR),
        (app_lookup(None, None, k), GITHUB_CLIENT_ID_VAR),
        (app_lookup(c, i, None), GITHUB_APP_KEY_VAR),
        (app_lookup(c, None, k), GITHUB_INSTALLATION_ID_VAR),
        (app_lookup(None, i, k), GITHUB_CLIENT_ID_VAR),
    ];
    for (lookup, missing) in cases {
        let err = Secrets::from_lookup(lookup).unwrap_err();
        assert_eq!(err.variable, missing);
        for text in both_texts(&err) {
            assert!(text.contains(missing), "{text}");
            for value in [CLIENT_ID, "42", key.as_str()] {
                assert!(!text.contains(value), "{text}");
            }
        }
    }
}

#[test]
fn a_bad_value_is_an_error_naming_the_variable_and_never_the_value() {
    let key = common::key_b64();
    let wrong_key = hub::base64::encode_std(b"not a key at all");
    let long_id = "a".repeat(101);
    let cases: [(&str, &str, &str, &str); 8] = [
        ("bad id!", "42", &key, GITHUB_CLIENT_ID_VAR),
        (&long_id, "42", &key, GITHUB_CLIENT_ID_VAR),
        (CLIENT_ID, "forty-two", &key, GITHUB_INSTALLATION_ID_VAR),
        (CLIENT_ID, "0", &key, GITHUB_INSTALLATION_ID_VAR),
        (
            CLIENT_ID,
            "12345678901234567890123",
            &key,
            GITHUB_INSTALLATION_ID_VAR,
        ),
        (CLIENT_ID, "+7", &key, GITHUB_INSTALLATION_ID_VAR),
        (CLIENT_ID, "42", "***not-base64***", GITHUB_APP_KEY_VAR),
        (CLIENT_ID, "42", &wrong_key, GITHUB_APP_KEY_VAR),
    ];
    for (client, installation, key_value, variable) in cases {
        let lookup = app_lookup(Some(client), Some(installation), Some(key_value));
        let err = Secrets::from_lookup(lookup).unwrap_err();
        assert_eq!(err.variable, variable);
        for text in both_texts(&err) {
            assert!(text.contains(variable), "{text}");
            for value in [client, installation, key_value] {
                assert!(!text.contains(value), "{text}");
            }
        }
    }
    // The PKCS#8 file also works.
    let pkcs8 = hub::base64::encode_std(common::KEY_PKCS8.as_bytes());
    assert!(Secrets::from_lookup(app_lookup(Some(CLIENT_ID), Some("7"), Some(&pkcs8))).is_ok());
}

#[tokio::test]
async fn startup_warns_once_without_an_app_and_runs_the_collector_with_one() {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let writer = buf.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || Buf(writer.clone()))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let dir = common::test_dir("secrets_startup_app");
    let config = Config::parse(&common::config_text(&dir.join("hub.sqlite3")), "t").unwrap();

    let none = Secrets::from_lookup(|_| None).unwrap();
    let hub = hub::startup(&config, &none).unwrap();
    assert!(!hub.runs_github());
    let log = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
    let warnings: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("GitHub App is not set"))
        .collect();
    assert_eq!(warnings.len(), 1, "{log}");
    assert!(warnings[0].contains("WARN"), "{log}");
    assert!(!log.contains("GitHub collector runs"), "{log}");
    drop(hub);

    // With the App set, startup builds the collector. It starts nothing and
    // opens no connection: only `start_background` would.
    let key = common::key_b64();
    let set = Secrets::from_lookup(app_lookup(Some(CLIENT_ID), Some("42"), Some(&key))).unwrap();
    let dir = common::test_dir("secrets_startup_app_set");
    let config = Config::parse(&common::config_text(&dir.join("hub.sqlite3")), "t").unwrap();
    let hub = hub::startup(&config, &set).unwrap();
    assert!(hub.runs_github());
    let log = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
    assert!(log.contains("GitHub collector runs"), "{log}");
    for secret in [CLIENT_ID, key.as_str()] {
        assert!(!log.contains(secret), "{log}");
    }
}

#[test]
fn binary_check_says_only_whether_the_app_is_set() {
    let dir = common::test_dir("secrets_bin_app");
    let cfg = dir.join("hub.toml");
    fs::write(&cfg, common::config_text(&dir.join("hub.sqlite3"))).unwrap();
    let key = common::key_b64();
    let run = |client: Option<&str>, installation: Option<&str>, key: Option<&str>| {
        let mut c = bin();
        c.arg("--config").arg(&cfg).arg("--check");
        for (var, value) in [
            (GITHUB_CLIENT_ID_VAR, client),
            (GITHUB_INSTALLATION_ID_VAR, installation),
            (GITHUB_APP_KEY_VAR, key),
        ] {
            if let Some(v) = value {
                c.env(var, v);
            }
        }
        let o = c.env("NINJA_ADMIN_HUB_LOG", "trace").output().unwrap();
        let all = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        (o.status.success(), all)
    };
    let (ok, out) = run(Some(CLIENT_ID), Some("42"), Some(&key));
    assert!(ok, "{out}");
    assert!(out.contains("GitHub App set"), "{out}");
    for secret in [CLIENT_ID, key.as_str(), "42"] {
        assert!(!out.contains(secret), "{out}");
    }
    let (ok, out) = run(None, None, None);
    assert!(ok && out.contains("GitHub App unset"), "{out}");
    let (ok, out) = run(Some(CLIENT_ID), Some("42"), None);
    assert!(!ok && out.contains(GITHUB_APP_KEY_VAR), "{out}");
    assert!(!out.contains(CLIENT_ID), "{out}");
    let (ok, out) = run(Some(CLIENT_ID), Some("x1"), Some(&key));
    assert!(!ok && out.contains(GITHUB_INSTALLATION_ID_VAR), "{out}");
    assert!(!out.contains("x1"), "{out}");
}

#[cfg(unix)]
#[test]
fn a_non_unicode_app_variable_is_an_error_naming_it() {
    use std::os::unix::ffi::OsStrExt;
    let dir = common::test_dir("secrets_non_unicode_app");
    let cfg = dir.join("hub.toml");
    fs::write(&cfg, common::config_text(&dir.join("hub.sqlite3"))).unwrap();
    for var in [
        GITHUB_CLIENT_ID_VAR,
        GITHUB_INSTALLATION_ID_VAR,
        GITHUB_APP_KEY_VAR,
    ] {
        let o = bin()
            .arg("--config")
            .arg(&cfg)
            .arg("--check")
            .env(var, std::ffi::OsStr::from_bytes(b"\xff\xfe"))
            .output()
            .unwrap();
        assert!(!o.status.success());
        assert!(String::from_utf8_lossy(&o.stderr).contains(var));
    }
}
