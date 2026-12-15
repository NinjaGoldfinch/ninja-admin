//! P1-07: sign-in. Everything goes through `hub::startup_with`'s public router
//! with a fake clock and a fake random source, and a made-up authenticator
//! (`tests/common`). Nothing starts a browser or a socket.

mod common;

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use hub::config::Config;
use hub::secrets::Secrets;
use serde_json::{Value, json};
use tower::ServiceExt;

use common::{
    Authenticator, COOKIE, DAY, FakeRandom, HOST, ORIGIN, SETUP_CODE, T0, TestClock, b64, get_as,
    login, post_as, register_first_run, send,
};

struct Buf(Arc<Mutex<Vec<u8>>>);

impl Write for Buf {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Everything any test of this file logs, at TRACE. One global subscriber,
/// installed before the first test logs.
fn log_buffer() -> &'static Arc<Mutex<Vec<u8>>> {
    static LOG: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOG.get_or_init(|| {
        let log = Arc::new(Mutex::new(Vec::new()));
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || Buf(writer.clone()))
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("one global subscriber");
        log
    })
}

struct Rig {
    hub: hub::Hub,
    clock: Arc<TestClock>,
    random: Arc<FakeRandom>,
    db_path: PathBuf,
}

fn rig_with(name: &str, auth: bool, setup_code: bool) -> Rig {
    log_buffer();
    let dir = common::test_dir(name);
    let db_path = dir.join("hub.sqlite3");
    let mut text = common::config_text(&db_path);
    if auth {
        text += &common::auth_config_text();
    }
    let config = Config::parse(&text, "t").unwrap();
    let secrets = if setup_code {
        common::secrets_with_setup_code()
    } else {
        Secrets::from_lookup(|_| None).unwrap()
    };
    let clock = TestClock::new(T0);
    let random = FakeRandom::new();
    let hub = hub::startup_with(&config, &secrets, clock.clone(), random.clone()).unwrap();
    Rig {
        hub,
        clock,
        random,
        db_path,
    }
}

fn rig(name: &str) -> Rig {
    rig_with(name, true, true)
}

impl Rig {
    fn router(&self) -> &Router {
        &self.hub.public
    }

    /// Registers a passkey and signs in. Returns the authenticator and cookie.
    async fn signed_in(&self) -> (Authenticator, String) {
        let a = Authenticator::new();
        assert_eq!(
            register_first_run(self.router(), &a).await.status,
            StatusCode::OK
        );
        let res = login(self.router(), &a, None).await;
        assert_eq!(res.status, StatusCode::OK);
        (a, res.cookie().unwrap())
    }

    async fn api(&self, cookie: &str) -> StatusCode {
        get_as(self.router(), "/api/session", Some(cookie))
            .await
            .status
    }

    async fn state(&self) -> Value {
        get_as(self.router(), "/auth/state", None).await.json()
    }
}

fn value_of(cookie: &str) -> &str {
    cookie.split_once('=').unwrap().1
}

fn raw_id(cookie: &str) -> Vec<u8> {
    hub::base64::decode_url(value_of(cookie)).unwrap()
}

// ---- box 1: every /api route needs a session ----

#[tokio::test]
async fn every_api_path_is_401_with_an_empty_body_and_no_store_without_a_session() {
    let r = rig("auth_api_401");
    for path in [
        "/api/stream",
        "/api/deploys",
        "/api/session",
        "/api",
        "/api/",
        "/api/stream/",
        "/api/nope",
        "/api/%73tream",
        "/api/sign-out",
        "/api/sign-out-everywhere",
    ] {
        let res = get_as(r.router(), path, None).await;
        assert_eq!(res.status, StatusCode::UNAUTHORIZED, "{path}");
        assert!(res.body.is_empty(), "{path}");
        assert_eq!(res.headers["cache-control"], "no-store", "{path}");
        assert!(res.headers.get("set-cookie").is_none());
    }
    // A POST with no session is 401 too, with or without the right headers.
    let res = post_as(r.router(), "/api/nope", None, &json!({})).await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);
    assert!(res.body.is_empty());
    let res = send(r.router(), "POST", "/api/nope", &[("host", HOST)], vec![]).await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn paths_that_are_not_api_paths_are_404_and_give_no_data() {
    let r = rig("auth_api_404");
    let (_, cookie) = r.signed_in().await;
    for path in [
        "//api/stream",
        "/API/stream",
        "/%61pi/stream",
        "/x/../api/stream",
    ] {
        let res = get_as(r.router(), path, Some(&cookie)).await;
        assert_eq!(res.status, StatusCode::NOT_FOUND, "{path}");
        assert!(!res.text().contains("\"items\""), "{path}");
    }
}

#[tokio::test]
async fn health_ready_and_the_ui_are_open_on_any_host() {
    let r = rig("auth_open");
    for path in ["/healthz", "/readyz", "/"] {
        let res = send(
            r.router(),
            "GET",
            path,
            &[("host", "127.0.0.1:8480")],
            vec![],
        )
        .await;
        assert_ne!(res.status, StatusCode::MISDIRECTED_REQUEST, "{path}");
        assert_ne!(res.status, StatusCode::UNAUTHORIZED, "{path}");
    }
    assert_eq!(
        send(r.router(), "GET", "/healthz", &[], vec![])
            .await
            .status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_forged_malformed_foreign_expired_or_revoked_cookie_is_401() {
    let r = rig("auth_cookies");
    let other = rig("auth_cookies_other");
    let (_, good) = r.signed_in().await;
    assert_eq!(r.api(&good).await, StatusCode::OK);

    let forged = format!("{COOKIE}={}", b64(&[7u8; 32]));
    let short = format!("{COOKIE}={}", b64(&[7u8; 31]));
    let not_b64 = format!("{COOKIE}={}", "!".repeat(43));
    let twice = format!("{good}; {good}");
    let wrong_name = format!("other={}", value_of(&good));
    let no_prefix = format!("ninja-admin-session={}", value_of(&good));
    for bad in [
        forged.as_str(),
        short.as_str(),
        not_b64.as_str(),
        twice.as_str(),
        wrong_name.as_str(),
        no_prefix.as_str(),
        "",
        "garbage",
    ] {
        assert_eq!(r.api(bad).await, StatusCode::UNAUTHORIZED, "{bad}");
    }
    // A cookie from another hub's database.
    let (_, foreign) = other.signed_in().await;
    assert_eq!(other.api(&foreign).await, StatusCode::OK);
    let third = rig("auth_cookies_third");
    assert_eq!(third.api(&foreign).await, StatusCode::UNAUTHORIZED);
    // Extra cookies next to the right one are fine.
    let with_other = format!("a=b; {good}; c=d");
    assert_eq!(r.api(&with_other).await, StatusCode::OK);
    // Expired.
    r.clock.advance(31 * DAY);
    assert_eq!(r.api(&good).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn host_is_checked_before_the_session_and_forwarded_headers_are_never_read() {
    let r = rig("auth_host");
    let (_, cookie) = r.signed_in().await;
    let ok = |host: &'static str| {
        let cookie = cookie.clone();
        let router = r.router().clone();
        async move {
            send(
                &router,
                "GET",
                "/api/session",
                &[("host", host), ("cookie", &cookie)],
                vec![],
            )
            .await
            .status
        }
    };
    assert_eq!(ok("hub.example.test").await, StatusCode::OK);
    assert_eq!(ok("HUB.Example.TEST").await, StatusCode::OK);
    for bad in [
        "evil.example",
        "hub.example.test:8480",
        "127.0.0.1:8480",
        "hub.example.test.",
    ] {
        assert_eq!(ok(bad).await, StatusCode::MISDIRECTED_REQUEST, "{bad}");
    }
    let res = send(
        r.router(),
        "GET",
        "/api/session",
        &[("cookie", &cookie)],
        vec![],
    )
    .await;
    assert_eq!(res.status, StatusCode::MISDIRECTED_REQUEST);
    assert!(res.body.is_empty());
    // A wrong Host with a right X-Forwarded-Host, Forwarded or Tailscale header.
    for (k, v) in [
        ("x-forwarded-host", HOST),
        ("forwarded", "host=hub.example.test"),
        ("tailscale-user-login", "owner@example.test"),
    ] {
        let res = send(
            r.router(),
            "GET",
            "/api/session",
            &[("host", "evil.example"), (k, v), ("cookie", &cookie)],
            vec![],
        )
        .await;
        assert_eq!(res.status, StatusCode::MISDIRECTED_REQUEST, "{k}");
    }
    // Two Host headers, and an absolute-form target.
    let res = send(
        r.router(),
        "GET",
        "/api/session",
        &[("host", HOST), ("host", HOST), ("cookie", &cookie)],
        vec![],
    )
    .await;
    assert_eq!(res.status, StatusCode::MISDIRECTED_REQUEST);
    let res = send(
        r.router(),
        "GET",
        "http://hub.example.test/api/session",
        &[("host", HOST), ("cookie", &cookie)],
        vec![],
    )
    .await;
    assert_eq!(res.status, StatusCode::MISDIRECTED_REQUEST);
    // The same on /auth.
    let res = send(
        r.router(),
        "GET",
        "/auth/state",
        &[("host", "evil.example")],
        vec![],
    )
    .await;
    assert_eq!(res.status, StatusCode::MISDIRECTED_REQUEST);
    // No session and a wrong host: 421, not 401.
    let res = send(
        r.router(),
        "GET",
        "/api/stream",
        &[("host", "evil.example")],
        vec![],
    )
    .await;
    assert_eq!(res.status, StatusCode::MISDIRECTED_REQUEST);
}

#[tokio::test]
async fn a_state_changing_request_needs_origin_json_and_a_same_origin_fetch_site() {
    let r = rig("auth_csrf");
    let (_, cookie) = r.signed_in().await;
    let base = |extra: &[(&str, &str)]| {
        let mut h = vec![("host", HOST), ("cookie", cookie.as_str())];
        h.extend_from_slice(extra);
        h.into_iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect::<Vec<_>>()
    };
    let call = |method: &'static str, path: &'static str, h: Vec<(String, String)>| {
        let router = r.router().clone();
        async move {
            let pairs: Vec<(&str, &str)> =
                h.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
            send(&router, method, path, &pairs, vec![]).await
        }
    };
    let good = [("origin", ORIGIN), ("content-type", "application/json")];
    for (name, h) in [
        ("no origin", base(&[("content-type", "application/json")])),
        (
            "foreign origin",
            base(&[
                ("origin", "https://evil.example"),
                ("content-type", "application/json"),
            ]),
        ),
        (
            "origin null",
            base(&[("origin", "null"), ("content-type", "application/json")]),
        ),
        ("no content type", base(&[("origin", ORIGIN)])),
        (
            "text/plain",
            base(&[("origin", ORIGIN), ("content-type", "text/plain")]),
        ),
        (
            "cross-site",
            base(&[good[0], good[1], ("sec-fetch-site", "cross-site")]),
        ),
        (
            "same-site",
            base(&[good[0], good[1], ("sec-fetch-site", "same-site")]),
        ),
        (
            "none on a POST",
            base(&[good[0], good[1], ("sec-fetch-site", "none")]),
        ),
    ] {
        let res = call("POST", "/api/sign-out", h).await;
        assert_eq!(res.status, StatusCode::FORBIDDEN, "{name}");
        assert!(res.body.is_empty(), "{name}");
    }
    // On a GET, only Sec-Fetch-Site counts.
    for (site, want) in [
        ("cross-site", StatusCode::FORBIDDEN),
        ("same-site", StatusCode::FORBIDDEN),
        ("same-origin", StatusCode::OK),
        ("none", StatusCode::OK),
    ] {
        let res = call("GET", "/api/session", base(&[("sec-fetch-site", site)])).await;
        assert_eq!(res.status, want, "{site}");
    }
    // The session still lives after all these refusals.
    assert_eq!(r.api(&cookie).await, StatusCode::OK);
    // A charset parameter is fine.
    let res = call(
        "POST",
        "/api/sign-out",
        base(&[
            ("origin", ORIGIN),
            ("content-type", "application/json; charset=utf-8"),
            ("sec-fetch-site", "same-origin"),
        ]),
    )
    .await;
    assert_eq!(res.status, StatusCode::OK);
    // No CORS header on any answer.
    assert!(res.headers.get("access-control-allow-origin").is_none());
}

#[tokio::test]
async fn the_admin_listener_ignores_sessions_and_has_no_sign_in_routes() {
    let r = rig("auth_admin");
    let (_, cookie) = r.signed_in().await;
    for path in ["/auth/state", "/api/session", "/api/stream"] {
        let res = get_as(&r.hub.admin, path, Some(&cookie)).await;
        assert_eq!(res.status, StatusCode::NOT_FOUND, "{path}");
    }
    // The contract's own token auth is untouched: a cookie is not a token.
    let res = send(
        &r.hub.admin,
        "GET",
        "/admin/v1/manifest",
        &[("cookie", &cookie), ("host", HOST)],
        vec![],
    )
    .await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn without_an_auth_table_api_is_401_and_auth_is_404() {
    let r = rig_with("auth_none", false, false);
    for path in ["/api/stream", "/api/deploys", "/api/session", "/api/x"] {
        let res = send(r.router(), "GET", path, &[("host", "anything")], vec![]).await;
        assert_eq!(res.status, StatusCode::UNAUTHORIZED, "{path}");
        assert!(res.body.is_empty());
    }
    for path in ["/auth/state", "/auth/login/start", "/auth"] {
        let res = send(r.router(), "GET", path, &[("host", "anything")], vec![]).await;
        assert_eq!(res.status, StatusCode::NOT_FOUND, "{path}");
        assert!(res.body.is_empty());
    }
    let res = send(r.router(), "GET", "/readyz", &[], vec![]).await;
    assert_eq!(res.status, StatusCode::OK);
}

#[tokio::test]
async fn unknown_auth_paths_are_404_and_the_answers_are_no_store() {
    let r = rig("auth_unknown");
    let res = get_as(r.router(), "/auth/nope", None).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    assert!(res.body.is_empty());
    let res = get_as(r.router(), "/auth/state", None).await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(res.headers["cache-control"], "no-store");
    let res = post_as(r.router(), "/auth/login/start", None, &json!({})).await;
    assert_eq!(res.headers["cache-control"], "no-store");
}

// ---- box 2: registration ----

#[tokio::test]
async fn state_says_first_run_and_whether_a_setup_code_is_set_and_nothing_else() {
    let r = rig("auth_state");
    assert_eq!(
        r.state().await,
        json!({"first_run": true, "setup_code_set": true})
    );
    r.signed_in().await;
    assert_eq!(
        r.state().await,
        json!({"first_run": false, "setup_code_set": true})
    );
    let r = rig_with("auth_state_unset", true, false);
    assert_eq!(
        r.state().await,
        json!({"first_run": true, "setup_code_set": false})
    );
}

#[tokio::test]
async fn first_run_registration_needs_the_right_setup_code() {
    let r = rig("auth_first_run");
    let start = |body: Value| {
        let router = r.router().clone();
        async move { post_as(&router, "/auth/register/start", None, &body).await }
    };
    for body in [
        json!({}),
        json!({"setup_code": "wrong"}),
        json!({"setup_code": ""}),
    ] {
        let res = start(body).await;
        assert_eq!(res.status, StatusCode::FORBIDDEN);
        assert!(res.body.is_empty());
    }
    // The typed code is trimmed at its ends, and a long one is refused.
    let res = start(json!({"setup_code": format!("  {SETUP_CODE}\n")})).await;
    assert_eq!(res.status, StatusCode::OK);
    let res = start(json!({"setup_code": format!("{SETUP_CODE}{}", "x".repeat(300))})).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn registration_is_closed_with_no_setup_code_variable() {
    let r = rig_with("auth_first_run_closed", true, false);
    for body in [json!({}), json!({"setup_code": SETUP_CODE})] {
        let res = post_as(r.router(), "/auth/register/start", None, &body).await;
        assert_eq!(res.status, StatusCode::FORBIDDEN);
    }
}

#[tokio::test]
async fn the_options_are_es256_resident_and_verified_with_no_attestation() {
    let r = rig("auth_options");
    let res = post_as(
        r.router(),
        "/auth/register/start",
        None,
        &json!({"setup_code": SETUP_CODE}),
    )
    .await;
    let o = res.json();
    assert_eq!(o["rp"], json!({"id": common::RP_ID, "name": "ninja-admin"}));
    assert_eq!(
        o["pubKeyCredParams"],
        json!([{"type": "public-key", "alg": -7}])
    );
    assert_eq!(o["authenticatorSelection"]["residentKey"], "required");
    assert_eq!(o["authenticatorSelection"]["userVerification"], "required");
    assert_eq!(o["attestation"], "none");
    assert_eq!(o["excludeCredentials"], json!([]));
    assert_eq!(
        hub::base64::decode_url(o["challenge"].as_str().unwrap())
            .unwrap()
            .len(),
        32
    );
    assert_eq!(
        hub::base64::decode_url(o["user"]["id"].as_str().unwrap())
            .unwrap()
            .len(),
        16
    );
    let login = post_as(r.router(), "/auth/login/start", None, &json!({}))
        .await
        .json();
    assert_eq!(login["rpId"], common::RP_ID);
    assert_eq!(login["userVerification"], "required");
    assert_eq!(login["allowCredentials"], json!([]));
    assert_ne!(login["challenge"], o["challenge"]);
}

#[tokio::test]
async fn the_right_code_registers_one_passkey_and_makes_no_session() {
    let r = rig("auth_register_once");
    let a = Authenticator::new();
    let res = register_first_run(r.router(), &a).await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(res.headers.get("set-cookie").is_none());
    assert_eq!(r.hub.db.passkey_count().unwrap(), 1);
    assert_eq!(r.state().await["first_run"], false);
    // The code no longer opens anything.
    let res = post_as(
        r.router(),
        "/auth/register/start",
        None,
        &json!({"setup_code": SETUP_CODE}),
    )
    .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    // Sign-in is what makes a session.
    let res = login(r.router(), &a, None).await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(res.cookie().is_some());
}

#[tokio::test]
async fn two_racing_first_run_finishes_make_exactly_one_passkey() {
    let r = rig("auth_race");
    let (mut a, mut b) = (Authenticator::new(), Authenticator::new());
    b.credential_id = (100u8..132).collect();
    a.counter = 0;
    let sa = post_as(
        r.router(),
        "/auth/register/start",
        None,
        &json!({"setup_code": SETUP_CODE}),
    )
    .await
    .json();
    let sb = post_as(
        r.router(),
        "/auth/register/start",
        None,
        &json!({"setup_code": SETUP_CODE}),
    )
    .await
    .json();
    let (ba, bb) = (
        a.register_body(&sa, Some(SETUP_CODE)),
        b.register_body(&sb, Some(SETUP_CODE)),
    );
    let (ra, rb) = tokio::join!(
        post_as(r.router(), "/auth/register/finish", None, &ba),
        post_as(r.router(), "/auth/register/finish", None, &bb)
    );
    let mut statuses = [ra.status, rb.status];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::FORBIDDEN]);
    assert_eq!(r.hub.db.passkey_count().unwrap(), 1);
}

#[tokio::test]
async fn a_finish_needs_the_setup_code_too() {
    let r = rig("auth_finish_code");
    let a = Authenticator::new();
    let o = post_as(
        r.router(),
        "/auth/register/start",
        None,
        &json!({"setup_code": SETUP_CODE}),
    )
    .await
    .json();
    for code in [None, Some("wrong")] {
        let res = post_as(
            r.router(),
            "/auth/register/finish",
            None,
            &a.register_body(&o, code),
        )
        .await;
        assert_eq!(res.status, StatusCode::FORBIDDEN);
    }
    // The challenge was used up by the first refusal.
    let res = post_as(
        r.router(),
        "/auth/register/finish",
        None,
        &a.register_body(&o, Some(SETUP_CODE)),
    )
    .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(r.hub.db.passkey_count().unwrap(), 0);
}

#[tokio::test]
async fn a_registration_from_a_session_needs_a_fresh_step_up_at_start_and_finish() {
    let r = rig("auth_register_session");
    let (_, cookie) = r.signed_in().await;
    let mut second = Authenticator::new();
    second.credential_id = (50u8..82).collect();
    // No cookie, no code: refused.
    let res = post_as(r.router(), "/auth/register/start", None, &json!({})).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    // A fresh session registers a second key, which then excludes the first.
    let o = post_as(
        r.router(),
        "/auth/register/start",
        Some(&cookie),
        &json!({}),
    )
    .await
    .json();
    assert_eq!(o["excludeCredentials"].as_array().unwrap().len(), 1);
    // Another session (or none) cannot finish it.
    let body = second.register_body(&o, None);
    let res = post_as(r.router(), "/auth/register/finish", None, &body).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    // That consumed the challenge. Start again and let the step-up age.
    let o = post_as(
        r.router(),
        "/auth/register/start",
        Some(&cookie),
        &json!({}),
    )
    .await
    .json();
    r.clock.advance(10 * 60 * 1000);
    let res = post_as(
        r.router(),
        "/auth/register/finish",
        Some(&cookie),
        &second.register_body(&o, None),
    )
    .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    let res = post_as(
        r.router(),
        "/auth/register/start",
        Some(&cookie),
        &json!({}),
    )
    .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(r.hub.db.passkey_count().unwrap(), 1);
    // A new sign-in is a new step-up.
    let a = Authenticator::new();
    let fresh = login(r.router(), &a, Some(&cookie)).await.cookie().unwrap();
    let o = post_as(r.router(), "/auth/register/start", Some(&fresh), &json!({}))
        .await
        .json();
    let res = post_as(
        r.router(),
        "/auth/register/finish",
        Some(&fresh),
        &second.register_body(&o, None),
    )
    .await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(res.headers.get("set-cookie").is_none());
    assert_eq!(r.hub.db.passkey_count().unwrap(), 2);
    // The new key signs in.
    assert_eq!(
        login(r.router(), &second, None).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn at_most_eight_passkeys() {
    let r = rig("auth_eight");
    let (a, mut cookie) = r.signed_in().await;
    for i in 1..8u8 {
        let mut k = Authenticator::new();
        k.credential_id = vec![i; 32];
        let o = post_as(
            r.router(),
            "/auth/register/start",
            Some(&cookie),
            &json!({}),
        )
        .await
        .json();
        let res = post_as(
            r.router(),
            "/auth/register/finish",
            Some(&cookie),
            &k.register_body(&o, None),
        )
        .await;
        assert_eq!(res.status, StatusCode::OK, "{i}");
        // Keep the step-up fresh with a new sign-in, and clear of the limit.
        r.clock.advance(2 * 60 * 1000);
        cookie = login(r.router(), &a, Some(&cookie)).await.cookie().unwrap();
    }
    assert_eq!(r.hub.db.passkey_count().unwrap(), 8);
    let res = post_as(
        r.router(),
        "/auth/register/start",
        Some(&cookie),
        &json!({}),
    )
    .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn forgetting_passkeys_reopens_first_run_without_a_restart() {
    let r = rig("auth_forget");
    let (_, cookie) = r.signed_in().await;
    assert_eq!(r.state().await["first_run"], false);
    assert_eq!(r.hub.db.forget_passkeys().unwrap(), (1, 1));
    assert_eq!(r.state().await["first_run"], true);
    assert_eq!(r.api(&cookie).await, StatusCode::UNAUTHORIZED);
    let a = Authenticator::new();
    assert_eq!(
        register_first_run(r.router(), &a).await.status,
        StatusCode::OK
    );
}

// ---- WebAuthn ceremonies over HTTP ----

async fn login_options(r: &Rig) -> Value {
    post_as(r.router(), "/auth/login/start", None, &json!({}))
        .await
        .json()
}

async fn finish(r: &Rig, body: &Value) -> StatusCode {
    post_as(r.router(), "/auth/login/finish", None, body)
        .await
        .status
}

#[tokio::test]
async fn a_challenge_is_used_once_and_lasts_five_minutes() {
    let r = rig("auth_challenge");
    let a = Authenticator::new();
    register_first_run(r.router(), &a).await;
    let o = login_options(&r).await;
    let body = a.login_body(&o);
    assert_eq!(finish(&r, &body).await, StatusCode::OK);
    assert_eq!(finish(&r, &body).await, StatusCode::FORBIDDEN);
    let o = login_options(&r).await;
    let body = a.login_body(&o);
    r.clock.advance(5 * 60 * 1000 + 1);
    assert_eq!(finish(&r, &body).await, StatusCode::FORBIDDEN);
    // A registration challenge does not serve a sign-in.
    let reg = post_as(r.router(), "/auth/register/start", None, &json!({})).await;
    assert_eq!(reg.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn at_most_sixteen_challenges_wait_and_a_new_one_drops_the_oldest() {
    let r = rig("auth_sixteen");
    let a = Authenticator::new();
    register_first_run(r.router(), &a).await;
    let mut options = Vec::new();
    for _ in 0..17 {
        options.push(login_options(&r).await);
    }
    assert_eq!(
        finish(&r, &a.login_body(&options[0])).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(finish(&r, &a.login_body(&options[1])).await, StatusCode::OK);
    assert_eq!(
        finish(&r, &a.login_body(&options[16])).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_bad_sign_in_gets_one_status_and_an_empty_body() {
    let r = rig("auth_bad_login");
    let a = Authenticator::new();
    register_first_run(r.router(), &a).await;
    type Change = fn(&mut Authenticator);
    let cases: [(&str, Change); 6] = [
        ("no user verification", |x| x.flags = 0x01),
        ("no user presence", |x| x.flags = 0x04),
        ("attested data flag", |x| x.flags = 0x45),
        ("other rp", |x| x.rp_id = "other.example".into()),
        ("other origin", |x| {
            x.origin = "https://other.example".into()
        }),
        ("unknown credential", |x| x.credential_id = vec![1; 32]),
    ];
    for (name, change) in cases {
        // Keep clear of the rate limit and the lockout.
        r.clock.advance(16 * 60 * 1000);
        let mut x = Authenticator::new();
        change(&mut x);
        let o = login_options(&r).await;
        let res = post_as(r.router(), "/auth/login/finish", None, &x.login_body(&o)).await;
        assert_eq!(res.status, StatusCode::FORBIDDEN, "{name}");
        assert!(res.body.is_empty(), "{name}");
        assert!(res.headers.get("set-cookie").is_none());
    }
    // A bad signature: sign with the right key, then change a byte.
    let o = login_options(&r).await;
    let mut body = a.login_body(&o);
    let sig = hub::base64::decode_url(body["response"]["signature"].as_str().unwrap()).unwrap();
    let mut bad = sig.clone();
    *bad.last_mut().unwrap() ^= 1;
    body["response"]["signature"] = json!(b64(&bad));
    assert_eq!(finish(&r, &body).await, StatusCode::FORBIDDEN);
    // Garbage bodies.
    for raw in [
        "",
        "{",
        "[]",
        "{\"rawId\":1}",
        "{\"rawId\":\"!\",\"response\":{}}",
    ] {
        let res = send(
            r.router(),
            "POST",
            "/auth/login/finish",
            &[
                ("host", HOST),
                ("origin", ORIGIN),
                ("content-type", "application/json"),
            ],
            raw.as_bytes().to_vec(),
        )
        .await;
        assert_eq!(res.status, StatusCode::FORBIDDEN, "{raw}");
        assert!(res.body.is_empty());
    }
    // A body over 32 KiB.
    let big = vec![b' '; 40 * 1024];
    let res = send(
        r.router(),
        "POST",
        "/auth/login/finish",
        &[
            ("host", HOST),
            ("origin", ORIGIN),
            ("content-type", "application/json"),
        ],
        big,
    )
    .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    // The right one still works afterwards.
    let o = login_options(&r).await;
    assert_eq!(finish(&r, &a.login_body(&o)).await, StatusCode::OK);
}

#[tokio::test]
async fn the_signature_counter_must_grow_unless_both_are_zero() {
    let r = rig("auth_counter");
    let mut a = Authenticator::new();
    register_first_run(r.router(), &a).await;
    // 0 then 0, twice: a synced passkey.
    assert_eq!(login(r.router(), &a, None).await.status, StatusCode::OK);
    assert_eq!(login(r.router(), &a, None).await.status, StatusCode::OK);
    a.counter = 5;
    assert_eq!(login(r.router(), &a, None).await.status, StatusCode::OK);
    // Equal, lower and zero after a non-zero one are refused.
    for c in [5, 4, 0] {
        a.counter = c;
        let res = login(r.router(), &a, None).await;
        assert_eq!(res.status, StatusCode::FORBIDDEN, "{c}");
        assert!(res.cookie().is_none());
    }
    a.counter = 6;
    assert_eq!(login(r.router(), &a, None).await.status, StatusCode::OK);
    let logged = String::from_utf8(log_buffer().lock().unwrap().clone()).unwrap();
    assert!(logged.contains("counter did not increase (possible cloned authenticator)"));
}

// ---- box 3: sessions ----

#[tokio::test]
async fn a_session_slides_on_use_and_ends_after_thirty_idle_days() {
    let r = rig("auth_sliding");
    let (_, cookie) = r.signed_in().await;
    r.clock.advance(29 * DAY);
    assert_eq!(r.api(&cookie).await, StatusCode::OK);
    r.clock.advance(29 * DAY);
    assert_eq!(r.api(&cookie).await, StatusCode::OK);
    r.clock.advance(30 * DAY - 1);
    assert_eq!(r.api(&cookie).await, StatusCode::OK);
    r.clock.advance(30 * DAY);
    assert_eq!(r.api(&cookie).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_absolute_cap_ends_even_an_active_session() {
    let r = rig("auth_cap");
    let (_, cookie) = r.signed_in().await;
    for _ in 0..4 {
        r.clock.advance(20 * DAY);
        assert_eq!(r.api(&cookie).await, StatusCode::OK);
    }
    // Day 80. Day 89 is inside the cap and day 90 is not.
    r.clock.advance(9 * DAY);
    assert_eq!(r.api(&cookie).await, StatusCode::OK);
    r.clock.advance(DAY);
    assert_eq!(r.api(&cookie).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_clock_that_goes_back_does_not_end_a_session() {
    let r = rig("auth_clock_back");
    let (_, cookie) = r.signed_in().await;
    r.clock.advance(DAY);
    assert_eq!(r.api(&cookie).await, StatusCode::OK);
    r.clock.set(T0 - 5 * DAY);
    assert_eq!(r.api(&cookie).await, StatusCode::OK);
    r.clock.set(T0 + 2 * DAY);
    assert_eq!(r.api(&cookie).await, StatusCode::OK);
}

#[tokio::test]
async fn only_the_digest_of_the_session_id_is_stored() {
    let r = rig("auth_digest");
    let (_, cookie) = r.signed_in().await;
    let raw = raw_id(&cookie);
    assert_eq!(raw.len(), 32);
    assert_eq!(value_of(&cookie).len(), 43);
    let conn = rusqlite::Connection::open(&r.db_path).unwrap();
    let stored: Vec<u8> = conn
        .query_row("SELECT id_hash FROM sessions", [], |row| row.get(0))
        .unwrap();
    assert_eq!(stored, hub::auth::webauthn::sha256(&raw).to_vec());
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
    let mut files = vec![std::fs::read(&r.db_path).unwrap()];
    let mut wal = r.db_path.clone().into_os_string();
    wal.push("-wal");
    files.extend(std::fs::read(&wal));
    assert!(files.iter().map(Vec::len).sum::<usize>() > 0);
    let find = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).any(|w| w == needle);
    for f in &files {
        assert!(!find(f, &raw), "the raw id is in the database");
        assert!(
            !find(f, value_of(&cookie).as_bytes()),
            "the cookie value is in the database"
        );
        assert!(
            !find(f, SETUP_CODE.as_bytes()),
            "the setup code is in the database"
        );
    }
}

#[tokio::test]
async fn sign_out_and_sign_out_everywhere_revoke() {
    let r = rig("auth_sign_out");
    let (a, one) = r.signed_in().await;
    let two = login(r.router(), &a, None).await.cookie().unwrap();
    let three = login(r.router(), &a, None).await.cookie().unwrap();
    let res = post_as(r.router(), "/api/sign-out", Some(&one), &json!({})).await;
    assert_eq!(res.status, StatusCode::OK);
    let set = res.headers["set-cookie"].to_str().unwrap();
    assert!(
        set.starts_with(&format!("{COOKIE}=;")) && set.contains("Max-Age=0"),
        "{set}"
    );
    assert_eq!(r.api(&one).await, StatusCode::UNAUTHORIZED);
    assert_eq!(r.api(&two).await, StatusCode::OK);
    let res = post_as(
        r.router(),
        "/api/sign-out-everywhere",
        Some(&two),
        &json!({}),
    )
    .await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(r.api(&two).await, StatusCode::UNAUTHORIZED);
    assert_eq!(r.api(&three).await, StatusCode::UNAUTHORIZED);
    // The passkey stays: sign-in works again.
    assert_eq!(login(r.router(), &a, None).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_sign_in_ends_the_session_named_by_the_cookie_it_sends() {
    let r = rig("auth_rotate");
    let (a, old) = r.signed_in().await;
    let new = login(r.router(), &a, Some(&old)).await.cookie().unwrap();
    assert_ne!(old, new);
    assert_eq!(r.api(&old).await, StatusCode::UNAUTHORIZED);
    assert_eq!(r.api(&new).await, StatusCode::OK);
}

#[tokio::test]
async fn at_most_thirty_two_sessions_are_kept_and_the_oldest_goes() {
    let r = rig("auth_many");
    let (a, first) = r.signed_in().await;
    let mut last = first.clone();
    for _ in 0..32 {
        r.clock.advance(60_000);
        last = login(r.router(), &a, None).await.cookie().unwrap();
    }
    assert_eq!(r.api(&first).await, StatusCode::UNAUTHORIZED);
    assert_eq!(r.api(&last).await, StatusCode::OK);
    let conn = rusqlite::Connection::open(&r.db_path).unwrap();
    let n: i64 = conn
        .query_row("SELECT count(*) FROM sessions", [], |x| x.get(0))
        .unwrap();
    assert_eq!(n, 32);
}

#[tokio::test]
async fn the_sweep_deletes_expired_sessions_only() {
    let r = rig("auth_sweep");
    let (a, old) = r.signed_in().await;
    r.clock.advance(20 * DAY);
    let young = login(r.router(), &a, None).await.cookie().unwrap();
    r.clock.advance(11 * DAY);
    let auth = r.hub.auth.clone().unwrap();
    assert_eq!(auth.sweep(), 1);
    assert_eq!(r.api(&old).await, StatusCode::UNAUTHORIZED);
    assert_eq!(r.api(&young).await, StatusCode::OK);
    assert_eq!(auth.sweep(), 0);
}

// ---- box 4: the cookie ----

#[tokio::test]
async fn the_cookie_has_the_host_prefix_and_every_protective_attribute() {
    let r = rig("auth_cookie_attrs");
    let a = Authenticator::new();
    register_first_run(r.router(), &a).await;
    let res = login(r.router(), &a, None).await;
    let all: Vec<_> = res.headers.get_all("set-cookie").iter().collect();
    assert_eq!(all.len(), 1);
    let set = all[0].to_str().unwrap();
    let mut parts = set.split("; ");
    let first = parts.next().unwrap();
    assert!(first.starts_with("__Host-ninja-admin-session="));
    assert_eq!(first.len(), "__Host-ninja-admin-session=".len() + 43);
    let rest: Vec<&str> = parts.collect();
    assert_eq!(
        rest,
        [
            "Path=/",
            "Secure",
            "HttpOnly",
            "SameSite=Strict",
            &format!("Max-Age={}", 90 * 86_400)
        ]
    );
    assert!(!set.to_ascii_lowercase().contains("domain"));
    // Only a sign-in sets it: a use of the session does not.
    let cookie = res.cookie().unwrap();
    let used = get_as(r.router(), "/api/session", Some(&cookie)).await;
    assert!(used.headers.get("set-cookie").is_none());
    assert_eq!(used.json(), json!({"signed_in": true}));
    // Two sign-ins give two different ids.
    let again = login(r.router(), &a, None).await.cookie().unwrap();
    assert_ne!(cookie, again);
}

// ---- box 5, the hub's half: an open stream ends with its session ----

async fn open_stream(r: &Rig, cookie: &str) -> Body {
    let res = r
        .router()
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/stream")
                .header("host", HOST)
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    res.into_body()
}

/// `Some(true)`: a frame came. `Some(false)`: the stream ended. `None`: quiet.
async fn next(body: &mut Body, wait_ms: u64) -> Option<bool> {
    match tokio::time::timeout(Duration::from_millis(wait_ms), body.frame()).await {
        Err(_) => None,
        Ok(None) => Some(false),
        Ok(Some(frame)) => {
            frame.unwrap();
            Some(true)
        }
    }
}

#[tokio::test]
async fn a_revoked_session_ends_its_stream_and_the_reconnect_is_401() {
    let r = rig("auth_stream_revoke");
    let (a, cookie) = r.signed_in().await;
    let other = login(r.router(), &a, None).await.cookie().unwrap();
    let mut body = open_stream(&r, &cookie).await;
    let mut other_body = open_stream(&r, &other).await;
    assert_eq!(next(&mut body, 2000).await, Some(true));
    assert_eq!(next(&mut other_body, 2000).await, Some(true));
    let res = post_as(r.router(), "/api/sign-out", Some(&cookie), &json!({})).await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(next(&mut body, 2000).await, Some(false));
    // The other session's stream goes on.
    assert_eq!(next(&mut other_body, 100).await, None);
    let res = get_as(r.router(), "/api/stream", Some(&cookie)).await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn an_expired_session_ends_its_stream_after_a_sweep() {
    let r = rig("auth_stream_expiry");
    let (_, cookie) = r.signed_in().await;
    let mut body = open_stream(&r, &cookie).await;
    assert_eq!(next(&mut body, 2000).await, Some(true));
    r.clock.advance(31 * DAY);
    // Nothing yet: no wake-up has come.
    assert_eq!(next(&mut body, 100).await, None);
    r.hub.auth.clone().unwrap().sweep();
    assert_eq!(next(&mut body, 2000).await, Some(false));
}

#[tokio::test]
async fn a_wake_up_with_the_session_valid_ends_nothing_and_loses_no_event() {
    let r = rig("auth_stream_bump");
    let (_, cookie) = r.signed_in().await;
    let (_stop, rx) = tokio::sync::watch::channel(false);
    let mut hub = r.hub;
    hub.start_background(rx);
    let mut body = open_stream_on(&hub.public, &cookie).await;
    assert_eq!(next(&mut body, 2000).await, Some(true));
    hub.db.bump_sessions();
    hub.db.bump_sessions();
    assert_eq!(next(&mut body, 200).await, None);
    hub.db
        .put_snapshot("github", "repos", "[1]", i64::try_from(T0).unwrap())
        .unwrap();
    assert_eq!(next(&mut body, 2000).await, Some(true));
}

async fn open_stream_on(router: &Router, cookie: &str) -> Body {
    let res = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/stream")
                .header("host", HOST)
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    res.into_body()
}

// ---- limits ----

#[tokio::test]
async fn the_thirty_first_post_in_ten_minutes_is_429_and_the_limit_recovers() {
    let r = rig("auth_rate");
    for _ in 0..30 {
        let res = post_as(r.router(), "/auth/login/start", None, &json!({})).await;
        assert_eq!(res.status, StatusCode::OK);
    }
    let res = post_as(r.router(), "/auth/login/start", None, &json!({})).await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(res.body.is_empty());
    assert_eq!(res.headers["retry-after"], "600");
    // A GET is not counted.
    assert_eq!(
        get_as(r.router(), "/auth/state", None).await.status,
        StatusCode::OK
    );
    r.clock.advance(10 * 60 * 1000);
    let res = post_as(r.router(), "/auth/login/start", None, &json!({})).await;
    assert_eq!(res.status, StatusCode::OK);
}

#[tokio::test]
async fn five_failed_finishes_lock_finishes_for_fifteen_minutes() {
    let r = rig("auth_lockout");
    let a = Authenticator::new();
    register_first_run(r.router(), &a).await;
    let junk = json!({"rawId": "AAAA", "response": {"clientDataJSON": "!", "authenticatorData": "!", "signature": "!"}});
    for _ in 0..5 {
        assert_eq!(finish(&r, &junk).await, StatusCode::FORBIDDEN);
    }
    let o = login_options(&r).await;
    let res = post_as(r.router(), "/auth/login/finish", None, &a.login_body(&o)).await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(res.body.is_empty());
    assert!(res.headers.contains_key("retry-after"));
    // Setup codes are locked out too.
    let res = post_as(
        r.router(),
        "/auth/register/start",
        None,
        &json!({"setup_code": "x"}),
    )
    .await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
    r.clock.advance(15 * 60 * 1000);
    let o = login_options(&r).await;
    assert_eq!(finish(&r, &a.login_body(&o)).await, StatusCode::OK);
}

#[tokio::test]
async fn failed_setup_codes_count_towards_the_lockout() {
    let r = rig("auth_lockout_code");
    for _ in 0..5 {
        let res = post_as(
            r.router(),
            "/auth/register/start",
            None,
            &json!({"setup_code": "wrong"}),
        )
        .await;
        assert_eq!(res.status, StatusCode::FORBIDDEN);
    }
    let res = post_as(
        r.router(),
        "/auth/register/start",
        None,
        &json!({"setup_code": SETUP_CODE}),
    )
    .await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn a_failing_random_source_is_503_and_never_a_weaker_id() {
    let r = rig("auth_random_fail");
    let a = Authenticator::new();
    register_first_run(r.router(), &a).await;
    let start = post_as(r.router(), "/auth/login/start", None, &json!({}))
        .await
        .json();
    let body = a.login_body(&start);
    r.random.fail.store(true, Ordering::SeqCst);
    let res = post_as(r.router(), "/auth/login/finish", None, &body).await;
    assert_eq!(res.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(res.cookie().is_none());
    let res = post_as(r.router(), "/auth/login/start", None, &json!({})).await;
    assert_eq!(res.status, StatusCode::SERVICE_UNAVAILABLE);
    let conn = rusqlite::Connection::open(&r.db_path).unwrap();
    let n: i64 = conn
        .query_row("SELECT count(*) FROM sessions", [], |x| x.get(0))
        .unwrap();
    assert_eq!(n, 0);
}

// ---- what is logged ----

#[tokio::test]
async fn no_log_line_debug_or_answer_holds_a_credential_challenge_cookie_or_code() {
    let r = rig("auth_log");
    let a = Authenticator::new();
    let start = post_as(
        r.router(),
        "/auth/register/start",
        None,
        &json!({"setup_code": SETUP_CODE}),
    )
    .await;
    let reg_challenge = start.json()["challenge"].as_str().unwrap().to_string();
    let user_handle = start.json()["user"]["id"].as_str().unwrap().to_string();
    let body = a.register_body(&start.json(), Some(SETUP_CODE));
    assert_eq!(
        post_as(r.router(), "/auth/register/finish", None, &body)
            .await
            .status,
        StatusCode::OK
    );
    // Refusals of several kinds.
    post_as(
        r.router(),
        "/auth/register/start",
        None,
        &json!({"setup_code": "wrong-code-text"}),
    )
    .await;
    let mut bad = Authenticator::new();
    bad.flags = 0x01;
    let o = login_options(&r).await;
    let login_challenge = o["challenge"].as_str().unwrap().to_string();
    let bad_res = post_as(r.router(), "/auth/login/finish", None, &bad.login_body(&o)).await;
    assert_eq!(bad_res.status, StatusCode::FORBIDDEN);
    let res = login(r.router(), &a, None).await;
    let cookie = res.cookie().unwrap();
    post_as(r.router(), "/api/sign-out", Some(&cookie), &json!({})).await;
    get_as(r.router(), "/api/session", Some(&cookie)).await;
    send(
        r.router(),
        "GET",
        "/api/session",
        &[("host", "evil-host-name.example"), ("cookie", &cookie)],
        vec![],
    )
    .await;

    let logged = String::from_utf8(log_buffer().lock().unwrap().clone()).unwrap();
    assert!(logged.contains("passkey registered"));
    assert!(logged.contains("signed in"));
    assert!(logged.contains("session revoked"));
    let mut secrets = vec![
        SETUP_CODE.to_string(),
        "wrong-code-text".to_string(),
        value_of(&cookie).to_string(),
        reg_challenge,
        login_challenge,
        user_handle,
        b64(&a.credential_id),
        b64(&a.public_key()),
        common::hex(&a.credential_id),
        common::sha256_hex(SETUP_CODE),
        "evil-host-name.example".to_string(),
    ];
    secrets.push(b64(&hub::auth::webauthn::sha256(&raw_id(&cookie))));
    for s in &secrets {
        assert!(
            !logged.contains(s.as_str()),
            "the log holds {}…",
            &s[..6.min(s.len())]
        );
        assert!(!bad_res.text().contains(s.as_str()));
    }
    // Debug output.
    let auth = r.hub.auth.clone().unwrap();
    let debug = format!("{auth:?} {:?}", common::secrets_with_setup_code());
    for s in &secrets {
        assert!(!debug.contains(s.as_str()));
    }
    assert!(debug.contains("<redacted>") || debug.contains("<set>"));
    let cd =
        hub::auth::webauthn::parse_client_data(&a.client_data("webauthn.get", "AAAA")).unwrap();
    assert_eq!(format!("{cd:?}"), "ClientData(<redacted>)");
}

// ---- the tables ----

#[test]
fn the_tables_refuse_bad_lengths_and_deleting_a_passkey_deletes_its_sessions() {
    let dir = common::test_dir("auth_tables");
    let db = hub::db::Db::open(&dir.join("hub.sqlite3")).unwrap();
    assert!(db.insert_passkey(&[1; 16], &[4; 65], 0, 1, 8).unwrap());
    // The same credential id, an empty id and a short key are refused.
    assert!(!db.insert_passkey(&[1; 16], &[4; 65], 0, 1, 8).unwrap());
    assert!(!db.insert_passkey(&[], &[4; 65], 0, 1, 8).unwrap());
    assert!(!db.insert_passkey(&[2; 16], &[4; 64], 0, 1, 8).unwrap());
    assert!(!db.insert_passkey(&[2; 1024], &[4; 65], 0, 1, 8).unwrap());
    // Over the maximum, and at the first-run maximum of one.
    assert!(!db.insert_passkey(&[3; 16], &[4; 65], 0, 1, 1).unwrap());
    let conn = rusqlite::Connection::open(dir.join("hub.sqlite3")).unwrap();
    let short = conn.execute("INSERT INTO sessions VALUES (x'0102', 1, 0, 0, 0)", []);
    assert!(short.is_err());
    db.sign_in(1, 0, &[9; 32], 5, 32).unwrap();
    assert!(db.session(&[9; 32]).unwrap().is_some());
    let conn = rusqlite::Connection::open(dir.join("hub.sqlite3")).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON; DELETE FROM passkeys;")
        .unwrap();
    assert!(db.session(&[9; 32]).unwrap().is_none());
}
