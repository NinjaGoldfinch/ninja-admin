mod common;

use std::cell::RefCell;
use std::fs;
use std::io::Write;
use std::process::Command;
use std::sync::OnceLock;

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

thread_local! {
    static LOG: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Appends to this thread's log buffer.
struct Buf;

impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        LOG.with_borrow_mut(|l| l.extend_from_slice(b));
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Installs one global TRACE subscriber, once. Under `cargo test` all tests of
/// a file are threads of one process, and a test thread with no subscriber can
/// register a callsite and make tracing cache its interest as off. A global
/// subscriber means no callsite is ever cached as off. Its writer appends to a
/// thread-local buffer, so each test's log stays its own and counts such as
/// "warns once" stay exact. `#[tokio::test]` uses the current-thread runtime,
/// so everything a test logs, spawned tasks included, is written on its own
/// thread.
fn install_log() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(|| Buf)
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("one global subscriber");
    });
}

/// Installs the subscriber if needed and clears this thread's log.
fn capture() {
    install_log();
    LOG.with_borrow_mut(Vec::clear);
}

/// This thread's log since `capture()`.
fn captured() -> String {
    LOG.with_borrow(|l| String::from_utf8(l.clone()).unwrap())
}

/// The binary with none of the GitHub App variables, so that a test never
/// starts a collector that could reach GitHub.
fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ninja-admin-hub"));
    for var in [
        GITHUB_CLIENT_ID_VAR,
        GITHUB_INSTALLATION_ID_VAR,
        GITHUB_APP_KEY_VAR,
        hub::secrets::SETUP_CODE_VAR,
        hub::secrets::CLOUDFLARE_TOKEN_VAR,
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
    capture();

    let dir = common::test_dir("secrets_log");
    let config = Config::parse(&common::config_text(&dir.join("hub.sqlite3")), "t").unwrap();
    let digest = sha256_hex(TOKEN);
    let secrets = Secrets::from_lookup(lookup(&digest)).unwrap();
    let hub = hub::startup(&config, &secrets).unwrap();

    call(hub.admin.clone(), "/admin/v1/manifest", Some(TOKEN)).await;
    call(hub.admin.clone(), "/admin/v1/manifest", Some(WRONG)).await;
    call(hub.admin.clone(), "/admin/v1/status", None).await;
    call(hub.public.clone(), "/readyz", None).await;

    let log = captured();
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

// ---- the Cloudflare analytics token (P4-02) ----

const CF_TOKEN: &str = "cfat_PlantedCloudflareTokenMarker0123456789";

fn cf_lookup(value: &str) -> impl Fn(&str) -> Option<String> + '_ {
    move |k| (k == hub::secrets::CLOUDFLARE_TOKEN_VAR).then(|| value.to_string())
}

#[test]
fn the_cloudflare_token_is_unset_blank_or_held_and_never_shown() {
    use hub::secrets::CLOUDFLARE_TOKEN_VAR;
    assert_eq!(CLOUDFLARE_TOKEN_VAR, "NINJA_ADMIN_HUB_CLOUDFLARE_TOKEN");
    let none = Secrets::from_lookup(|_| None).unwrap();
    assert!(!none.cloudflare_token_set() && none.cloudflare_token().is_none());
    let blank = Secrets::from_lookup(cf_lookup("  \n")).unwrap();
    assert!(!blank.cloudflare_token_set());
    let set = Secrets::from_lookup(cf_lookup(CF_TOKEN)).unwrap();
    assert!(set.cloudflare_token_set() && set.cloudflare_token().is_some());
    let shown = format!("{set:?} {:?}", set.cloudflare_token().unwrap());
    assert!(
        !shown.contains(CF_TOKEN) && !shown.contains("PlantedCloudflare"),
        "{shown}"
    );
    assert!(shown.contains("cloudflare_token: <set>"), "{shown}");
    assert!(format!("{none:?}").contains("cloudflare_token: <unset>"));
}

#[test]
fn a_bad_cloudflare_token_is_an_error_naming_the_variable_and_never_the_value() {
    use hub::secrets::CLOUDFLARE_TOKEN_VAR;
    for bad in [
        "has a space inside",
        "tab\tinside",
        "é-accent",
        &"a".repeat(4097),
    ] {
        let err = Secrets::from_lookup(cf_lookup(bad)).expect_err("must fail");
        for text in [err.to_string(), format!("{err:?}")] {
            assert!(text.contains(CLOUDFLARE_TOKEN_VAR), "{text}");
            assert!(!text.contains(bad) && !text.contains("4097"), "{text}");
        }
    }
    // 4096 visible characters are fine.
    assert!(
        Secrets::from_lookup(cf_lookup(&"a".repeat(4096)))
            .unwrap()
            .cloudflare_token_set()
    );
}

#[test]
fn binary_check_says_only_whether_the_cloudflare_token_and_account_are_set() {
    use hub::secrets::CLOUDFLARE_TOKEN_VAR;
    let dir = common::test_dir("secrets_cf_bin");
    let cfg = dir.join("hub.toml");
    let id = "ab12".repeat(8);
    for (table, value, want) in [
        (
            false,
            None,
            "Cloudflare token unset; Cloudflare account unset; Cloudflare zones 0",
        ),
        (
            false,
            Some(CF_TOKEN),
            "Cloudflare token set; Cloudflare account unset; Cloudflare zones 0",
        ),
        (
            true,
            Some(CF_TOKEN),
            "Cloudflare token set; Cloudflare account set; Cloudflare zones 0",
        ),
        (
            true,
            None,
            "Cloudflare token unset; Cloudflare account set; Cloudflare zones 0",
        ),
    ] {
        let mut text = common::config_text(&dir.join("hub.sqlite3"));
        if table {
            text.push_str(&format!("[cloudflare]\naccount_id = \"{id}\"\n"));
        }
        fs::write(&cfg, text).unwrap();
        let mut cmd = bin();
        cmd.arg("--config")
            .arg(&cfg)
            .arg("--check")
            .env("NINJA_ADMIN_HUB_LOG", "trace");
        cmd.env_remove(CLOUDFLARE_TOKEN_VAR);
        if let Some(v) = value {
            cmd.env(CLOUDFLARE_TOKEN_VAR, v);
        }
        let o = cmd.output().unwrap();
        let all = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        assert!(o.status.success() && all.contains(want), "{all}");
        assert!(!all.contains(CF_TOKEN) && !all.contains(&id), "{all}");
    }
    // Zones are counted, never printed.
    let zones = ["cd34".repeat(8), "ef56".repeat(8)];
    let mut text = common::config_text(&dir.join("hub.sqlite3"));
    text.push_str(&format!(
        "[cloudflare]\naccount_id = \"{id}\"\nzones = [\"{}\", \"{}\"]\n",
        zones[0], zones[1]
    ));
    fs::write(&cfg, text).unwrap();
    let o = bin()
        .arg("--config")
        .arg(&cfg)
        .arg("--check")
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(
        o.status.success() && all.contains("Cloudflare zones 2"),
        "{all}"
    );
    assert!(!all.contains(&zones[0]) && !all.contains(&zones[1]) && !all.contains(&id));
    // Names change nothing in the line, and are never printed, not even a
    // bad one.
    for (name, good) in [
        ("planted.example.com", true),
        ("Planted.example.com", false),
    ] {
        let mut text = common::config_text(&dir.join("hub.sqlite3"));
        text.push_str(&format!(
            "[cloudflare]\naccount_id = \"{id}\"\n\
             zones = [{{ id = \"{}\", name = \"{name}\" }}, \"{}\"]\n",
            zones[0], zones[1]
        ));
        fs::write(&cfg, text).unwrap();
        let o = bin()
            .arg("--config")
            .arg(&cfg)
            .arg("--check")
            .output()
            .unwrap();
        let all = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        assert_eq!(o.status.success(), good, "{all}");
        assert_eq!(all.contains("Cloudflare zones 2"), good, "{all}");
        assert!(!all.contains("lanted.example.com"), "{all}");
        assert!(!all.contains(&zones[0]) && !all.contains(&zones[1]));
    }
    // Seven plain ids, as a file written before names, count as they did.
    let seven: Vec<String> = (0..7)
        .map(|i| format!("\"{}\"", i.to_string().repeat(32)))
        .collect();
    let mut text = common::config_text(&dir.join("hub.sqlite3"));
    text.push_str(&format!(
        "[cloudflare]\naccount_id = \"{id}\"\nzones = [{}]\n",
        seven.join(", ")
    ));
    fs::write(&cfg, text).unwrap();
    let o = bin()
        .arg("--config")
        .arg(&cfg)
        .arg("--check")
        .output()
        .unwrap();
    assert!(o.status.success());
    assert!(String::from_utf8_lossy(&o.stdout).contains("Cloudflare zones 7"));
    // A bad value fails and names the variable, not the value.
    fs::write(&cfg, common::config_text(&dir.join("hub.sqlite3"))).unwrap();
    let o = bin()
        .arg("--config")
        .arg(&cfg)
        .arg("--check")
        .env(CLOUDFLARE_TOKEN_VAR, "bad value with spaces")
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(!o.status.success());
    assert!(
        all.contains(CLOUDFLARE_TOKEN_VAR) && !all.contains("bad value"),
        "{all}"
    );
}

#[cfg(unix)]
#[test]
fn a_non_unicode_cloudflare_token_is_an_error_naming_the_variable() {
    use std::os::unix::ffi::OsStrExt;
    let dir = common::test_dir("secrets_cf_non_unicode");
    let cfg = dir.join("hub.toml");
    fs::write(&cfg, common::config_text(&dir.join("hub.sqlite3"))).unwrap();
    let o = bin()
        .arg("--config")
        .arg(&cfg)
        .arg("--check")
        .env(
            hub::secrets::CLOUDFLARE_TOKEN_VAR,
            std::ffi::OsStr::from_bytes(b"\xff\xfe"),
        )
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains(hub::secrets::CLOUDFLARE_TOKEN_VAR));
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
    capture();
    let dir = common::test_dir("secrets_startup_app");
    let config = Config::parse(&common::config_text(&dir.join("hub.sqlite3")), "t").unwrap();

    let none = Secrets::from_lookup(|_| None).unwrap();
    let hub = hub::startup(&config, &none).unwrap();
    assert!(!hub.runs_github());
    let log = captured();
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
    let log = captured();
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

// ---- P1-04: the service tokens ----

const SERVICES: &str = "\n[[service]]\nname = \"riot-proxy\"\nrepo = \"o/riot-proxy\"\nadmin_url = \"http://riot-proxy:9000/admin/v1\"\n\n[[service]]\nname = \"no-contract\"\nrepo = \"o/no-contract\"\ndeploy = { workflow = \"d.yml\", environments = [\"staging\", \"prod\"] }\n";
const SERVICE_TOKEN: &str = "svc-token-placeholder-77";
const SERVICE_VAR: &str = "NINJA_ADMIN_HUB_SERVICE_READ_TOKEN_RIOT_PROXY";

fn config_text_with_services(dir: &std::path::Path) -> String {
    format!(
        "{}{SERVICES}",
        common::config_text(&dir.join("hub.sqlite3"))
    )
}

fn with_services(dir: &std::path::Path) -> Config {
    Config::parse(&config_text_with_services(dir), "t").unwrap()
}

fn token_lookup(value: Option<&str>) -> impl Fn(&str) -> Option<String> + '_ {
    move |k| {
        if k == SERVICE_VAR {
            value.map(str::to_string)
        } else {
            None
        }
    }
}

fn secrets_with(
    config: &Config,
    value: Option<&str>,
) -> Result<Secrets, hub::secrets::ServiceTokenError> {
    let mut s = Secrets::from_lookup(|_| None).unwrap();
    s.read_service_tokens(&config.services, token_lookup(value))?;
    Ok(s)
}

#[test]
fn a_service_with_an_admin_url_needs_its_token_variable() {
    let dir = common::test_dir("secrets_service_missing");
    let config = with_services(&dir);
    let err = secrets_with(&config, None).unwrap_err();
    assert_eq!(err.variable, SERVICE_VAR);
    assert!(err.to_string().starts_with(SERVICE_VAR), "{err}");
    // Only the service with an admin_url needs one.
    let s = secrets_with(&config, Some(SERVICE_TOKEN)).unwrap();
    assert_eq!(s.service_tokens_set(), 1);
    assert!(s.service_token("riot-proxy").is_some());
    assert!(s.service_token("no-contract").is_none());
}

#[test]
fn a_bad_service_token_names_the_variable_and_never_the_value() {
    let dir = common::test_dir("secrets_service_bad");
    let config = with_services(&dir);
    for bad in [
        "".to_string(),
        "   ".to_string(),
        format!("has space {SERVICE_TOKEN}"),
        format!("{SERVICE_TOKEN}é"),
        format!("{SERVICE_TOKEN}{}", "a".repeat(4096)),
    ] {
        let err = secrets_with(&config, Some(&bad)).unwrap_err();
        assert_eq!(err.variable, SERVICE_VAR);
        let text = format!("{err} {err:?}");
        assert!(text.contains(SERVICE_VAR), "{text}");
        assert!(!text.contains(SERVICE_TOKEN), "{text}");
    }
    // The ends are trimmed.
    secrets_with(&config, Some(&format!("  {SERVICE_TOKEN}\n"))).unwrap();
}

#[test]
fn a_variable_for_a_service_with_no_admin_url_is_ignored() {
    let dir = common::test_dir("secrets_service_ignored");
    let config = with_services(&dir);
    let mut s = Secrets::from_lookup(|_| None).unwrap();
    s.read_service_tokens(&config.services, |k| match k {
        SERVICE_VAR => Some(SERVICE_TOKEN.to_string()),
        // Bad, but for a service that has no contract.
        "NINJA_ADMIN_HUB_SERVICE_READ_TOKEN_NO_CONTRACT" => Some("bad token".into()),
        _ => None,
    })
    .unwrap();
    assert_eq!(s.service_tokens_set(), 1);
}

#[test]
fn secrets_debug_counts_service_tokens_and_shows_none() {
    let dir = common::test_dir("secrets_service_debug");
    let config = with_services(&dir);
    let s = secrets_with(&config, Some(SERVICE_TOKEN)).unwrap();
    let debug = format!("{s:?}");
    assert!(debug.contains("service_tokens"), "{debug}");
    assert!(debug.contains("1 set"), "{debug}");
    assert!(!debug.contains(SERVICE_TOKEN), "{debug}");
    let token = format!("{:?}", s.service_token("riot-proxy").unwrap());
    assert!(!token.contains(SERVICE_TOKEN), "{token}");
}

#[test]
fn the_variable_for_a_name_is_upper_case_with_underscores() {
    assert_eq!(hub::registry::service_token_var("riot-proxy"), SERVICE_VAR);
}

#[cfg(unix)]
#[test]
fn a_non_unicode_service_token_variable_is_an_error_naming_it() {
    use std::os::unix::ffi::OsStrExt;
    let dir = common::test_dir("secrets_service_non_unicode");
    let cfg = dir.join("hub.toml");
    fs::write(&cfg, config_text_with_services(&dir)).unwrap();
    let o = bin()
        .arg("--config")
        .arg(&cfg)
        .arg("--check")
        .env(SERVICE_VAR, std::ffi::OsStr::from_bytes(b"\xff\xfe"))
        .output()
        .unwrap();
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains(SERVICE_VAR), "{err}");
}

#[test]
fn binary_check_says_how_many_services_and_never_a_token() {
    let dir = common::test_dir("secrets_service_bin");
    let cfg = dir.join("hub.toml");
    fs::write(&cfg, config_text_with_services(&dir)).unwrap();
    let run = |token: Option<&str>| {
        let mut c = bin();
        c.arg("--config").arg(&cfg).arg("--check");
        c.env_remove(SERVICE_VAR);
        if let Some(t) = token {
            c.env(SERVICE_VAR, t);
        }
        let o = c.env("NINJA_ADMIN_HUB_LOG", "trace").output().unwrap();
        let all = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        (o.status.success(), all)
    };
    let (ok, out) = run(Some(SERVICE_TOKEN));
    assert!(ok, "{out}");
    assert!(out.contains("2 services, 1 with a contract"), "{out}");
    assert!(!out.contains(SERVICE_TOKEN), "{out}");
    let (ok, out) = run(None);
    assert!(!ok && out.contains(SERVICE_VAR), "{out}");
}

#[tokio::test]
async fn startup_gives_the_github_collector_the_services_and_builds_the_poller() {
    install_log();
    let dir = common::test_dir("secrets_startup_services");
    let config = with_services(&dir);
    let key = common::key_b64();
    let mut secrets =
        Secrets::from_lookup(app_lookup(Some(CLIENT_ID), Some("42"), Some(&key))).unwrap();
    secrets
        .read_service_tokens(&config.services, token_lookup(Some(SERVICE_TOKEN)))
        .unwrap();
    // Nothing is started: `start_background` would reach the network.
    let hub = hub::startup(&config, &secrets).unwrap();
    assert!(hub.runs_contract());
    let repos = hub.github_services().expect("the collector runs");
    assert_eq!(repos.len(), 2);
    assert_eq!(repos[0].repo, "o/riot-proxy");
    assert!(repos[0].environments.is_empty());
    assert_eq!(repos[1].name, "no-contract");
    assert_eq!(repos[1].environments, ["staging", "prod"]);
}

#[tokio::test]
async fn startup_with_an_admin_url_and_no_token_is_an_error_not_a_panic() {
    install_log();
    let dir = common::test_dir("secrets_startup_no_token");
    let config = with_services(&dir);
    let secrets = Secrets::from_lookup(|_| None).unwrap();
    let err = hub::startup(&config, &secrets).err().expect("an error");
    assert!(err.contains(SERVICE_VAR), "{err}");
    assert!(!err.contains("riot-proxy:9000"), "{err}");
}

#[tokio::test]
async fn startup_with_no_service_runs_no_poller_and_clears_old_rows() {
    install_log();
    let dir = common::test_dir("secrets_startup_no_services");
    let config = Config::parse(&common::config_text(&dir.join("hub.sqlite3")), "t").unwrap();
    {
        let db = hub::db::Db::open(&config.storage.database).unwrap();
        db.put_snapshot("contract", "service/old", "{}", 1).unwrap();
    }
    let secrets = Secrets::from_lookup(|_| None).unwrap();
    let hub = hub::startup(&config, &secrets).unwrap();
    assert!(!hub.runs_contract());
    assert!(hub.github_services().is_none());
    assert!(
        hub.db
            .snapshot("contract", "service/old")
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn startup_logs_counts_but_no_token_or_url() {
    capture();
    let dir = common::test_dir("secrets_startup_services_log");
    let config = with_services(&dir);
    let secrets = secrets_with(&config, Some(SERVICE_TOKEN)).unwrap();
    let _hub = hub::startup(&config, &secrets).unwrap();
    let log = captured();
    assert!(log.contains("contract poller runs"), "{log}");
    for secret in [SERVICE_TOKEN, "riot-proxy:9000", "admin/v1"] {
        assert!(!log.contains(secret), "{log}");
    }
}

// ---- the setup code (P1-07) ----

#[test]
fn the_setup_code_digest_is_64_hex_characters_of_either_case() {
    use hub::secrets::SETUP_CODE_VAR;
    let digest = sha256_hex("a setup code");
    let from = |v: String| Secrets::from_lookup(move |k| (k == SETUP_CODE_VAR).then(|| v.clone()));
    let lower = from(digest.clone()).unwrap();
    let upper = from(digest.to_ascii_uppercase()).unwrap();
    let padded = from(format!("  {digest}\n")).unwrap();
    assert!(lower.setup_code_set());
    assert_eq!(lower.setup_code_digest(), upper.setup_code_digest());
    assert_eq!(lower.setup_code_digest(), padded.setup_code_digest());
    assert_eq!(
        lower.setup_code_digest().unwrap()[0],
        u8::from_str_radix(&digest[..2], 16).unwrap()
    );
    // Unset and blank mean unset.
    assert!(!Secrets::from_lookup(|_| None).unwrap().setup_code_set());
    assert!(!from("  ".into()).unwrap().setup_code_set());
    // Anything else is an error that names the variable and not the value.
    for bad in [
        digest[..63].to_string(),
        format!("{digest}0"),
        format!("{}g", &digest[..63]),
        "plain-code-value".to_string(),
    ] {
        let e = from(bad.clone()).unwrap_err();
        let shown = format!("{e} {e:?}");
        assert!(shown.contains(SETUP_CODE_VAR), "{shown}");
        assert!(!shown.contains(&bad), "{shown}");
    }
    let shown = format!("{lower:?}");
    assert!(
        shown.contains("<set>") && !shown.contains(&digest),
        "{shown}"
    );
}

#[test]
fn the_release_signing_key_is_unset_blank_or_held_and_never_shown() {
    use hub::secrets::{RELEASE_SIGNING_KEY_VAR, SecretsReason};
    assert_eq!(
        RELEASE_SIGNING_KEY_VAR,
        "NINJA_ADMIN_HUB_RELEASE_SIGNING_KEY_B64"
    );
    let value = hub::base64::encode_std(include_bytes!("keys/throwaway-ed25519-openssh"));
    let lookup = |v: String| move |k: &str| (k == RELEASE_SIGNING_KEY_VAR).then(|| v.clone());
    let none = Secrets::from_lookup(|_| None).unwrap();
    assert!(!none.signing_key_set() && none.signing_key().is_none());
    assert!(
        !Secrets::from_lookup(lookup("  \n".into()))
            .unwrap()
            .signing_key_set()
    );
    let set = Secrets::from_lookup(lookup(value.clone())).unwrap();
    assert!(set.signing_key_set());
    let shown = format!("{set:?} {:?}", set.signing_key().unwrap());
    assert!(!shown.contains(&value[..40]), "{shown}");
    assert!(shown.contains("release_signing_key: <set>"), "{shown}");
    assert!(format!("{none:?}").contains("release_signing_key: <unset>"));
    let err = Secrets::from_lookup(lookup("bm90IGEga2V5".into())).unwrap_err();
    assert_eq!(err.variable, RELEASE_SIGNING_KEY_VAR);
    assert_eq!(err.reason, SecretsReason::BadSigningKey);
    let text = format!("{err} {err:?}");
    assert!(text.contains("is not a base64 line of an unencrypted OpenSSH ed25519 private key"));
    assert!(!text.contains("bm90IGEga2V5"), "{text}");
}
