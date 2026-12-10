mod common;

use std::fs;
use std::io::Write;
use std::process::Command;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, header};
use contract::server::sha256_hex;
use hub::config::Config;
use hub::secrets::{READ_TOKEN_VAR, Secrets};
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
        let o = Command::new(env!("CARGO_BIN_EXE_ninja-admin-hub"))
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
    let o = Command::new(env!("CARGO_BIN_EXE_ninja-admin-hub"))
        .arg("--config")
        .arg(&cfg)
        .arg("--check")
        .env(READ_TOKEN_VAR, std::ffi::OsStr::from_bytes(b"\xff\xfe"))
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains(READ_TOKEN_VAR));
}
