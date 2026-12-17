//! P2-01: the audit log and step-up. Everything goes through
//! `hub::startup_with`'s public router with a fake clock and a fake random
//! source and a made-up authenticator (`tests/common`). The audit table is read
//! through a second SQLite connection to the same file.

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::http::StatusCode;
use axum::routing::{get, post};
use hub::audit::{Audit, Checked, NewRow, Outcome, Reason, Routes, StepUp, Summary};
use hub::config::Config;
use hub::secrets::Secrets;
use rusqlite::Connection;
use serde_json::{Value, json};

use common::{
    Authenticator, DAY, FakeRandom, HOST, ORIGIN, SETUP_CODE, T0, TestClock, b64, get_as, login,
    post_as, register_first_run, send,
};

const MIN: u64 = 60 * 1000;

struct Rig {
    hub: hub::Hub,
    clock: Arc<TestClock>,
    random: Arc<FakeRandom>,
    db_path: PathBuf,
}

fn rig_with(name: &str, auth: bool) -> Rig {
    let dir = common::test_dir(name);
    let db_path = dir.join("hub.sqlite3");
    let mut text = common::config_text(&db_path);
    if auth {
        text += &common::auth_config_text();
    }
    let config = Config::parse(&text, "t").unwrap();
    let secrets = if auth {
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
    rig_with(name, true)
}

#[derive(Debug, Clone, PartialEq)]
struct Row {
    id: i64,
    who: Option<i64>,
    route: String,
    action: String,
    outcome: String,
    reason: Option<String>,
    status: Option<i64>,
    summary: String,
}

impl Rig {
    fn router(&self) -> &Router {
        &self.hub.public
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db_path).unwrap()
    }

    fn rows(&self) -> Vec<Row> {
        let c = self.conn();
        let mut stmt = c
            .prepare(
                "SELECT id, who, route, action, outcome, reason, status, summary \
                 FROM audit ORDER BY id",
            )
            .unwrap();
        stmt.query_map([], |r| {
            Ok(Row {
                id: r.get(0)?,
                who: r.get(1)?,
                route: r.get(2)?,
                action: r.get(3)?,
                outcome: r.get(4)?,
                reason: r.get(5)?,
                status: r.get(6)?,
                summary: r.get(7)?,
            })
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    fn count(&self) -> usize {
        self.rows().len()
    }

    /// The rows added since `before` rows: exactly one, which it returns.
    fn one_new(&self, before: usize) -> Row {
        let rows = self.rows();
        assert_eq!(rows.len(), before + 1, "exactly one new row: {rows:?}");
        rows.last().unwrap().clone()
    }

    fn scalar(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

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

    async fn status_of(&self, path: &str, cookie: &str) -> StatusCode {
        get_as(self.router(), path, Some(cookie)).await.status
    }
}

#[allow(clippy::too_many_arguments)]
fn expect(
    row: &Row,
    route: &str,
    action: &str,
    outcome: &str,
    reason: Option<&str>,
    status: i64,
    who: Option<i64>,
    summary: &str,
) {
    assert_eq!(row.route, route, "{row:?}");
    assert_eq!(row.action, action, "{row:?}");
    assert_eq!(row.outcome, outcome, "{row:?}");
    assert_eq!(row.reason.as_deref(), reason, "{row:?}");
    assert_eq!(row.status, Some(status), "{row:?}");
    assert_eq!(row.who, who, "{row:?}");
    assert_eq!(row.summary, summary, "{row:?}");
}

async fn step_up(r: &Rig, a: &Authenticator, cookie: &str) -> common::Reply {
    let start = post_as(r.router(), "/auth/step-up/start", Some(cookie), &json!({})).await;
    assert_eq!(start.status, StatusCode::OK);
    let body = a.login_body(&start.json());
    post_as(r.router(), "/auth/step-up/finish", Some(cookie), &body).await
}

async fn post_with(
    router: &Router,
    path: &str,
    cookie: Option<&str>,
    extra: &[(&str, &str)],
    body: &Value,
) -> common::Reply {
    let mut h = vec![
        ("host", HOST),
        ("origin", ORIGIN),
        ("content-type", "application/json"),
    ];
    if let Some(c) = cookie {
        h.push(("cookie", c));
    }
    h.extend_from_slice(extra);
    send(router, "POST", path, &h, serde_json::to_vec(body).unwrap()).await
}

// ---- box 1: every write route records one row ----

#[tokio::test]
async fn login_start_and_the_guard_refusals_each_record_one_row() {
    let r = rig("audit_guard_refusals");
    let (_, cookie) = r.signed_in().await;
    let who = Some(1);

    let n = r.count();
    let res = post_as(r.router(), "/auth/login/start", None, &json!({})).await;
    assert_eq!(res.status, StatusCode::OK);
    expect(
        &r.one_new(n),
        "/auth/login/start",
        "login.start",
        "allowed",
        None,
        200,
        None,
        "{}",
    );

    // 421: the Host is wrong. No session is read, so `who` is empty.
    let n = r.count();
    let h = [
        ("host", "other.example"),
        ("origin", ORIGIN),
        ("content-type", "application/json"),
        ("cookie", cookie.as_str()),
    ];
    let res = send(r.router(), "POST", "/auth/login/start", &h, b"{}".to_vec()).await;
    assert_eq!(res.status, StatusCode::MISDIRECTED_REQUEST);
    expect(
        &r.one_new(n),
        "/auth/login/start",
        "login.start",
        "refused",
        Some("wrong_host"),
        421,
        None,
        "{}",
    );

    // 403: no Origin.
    let n = r.count();
    let h = [("host", HOST), ("content-type", "application/json")];
    let res = send(r.router(), "POST", "/auth/login/start", &h, b"{}".to_vec()).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    expect(
        &r.one_new(n),
        "/auth/login/start",
        "login.start",
        "refused",
        Some("csrf"),
        403,
        None,
        "{}",
    );

    // On /api: 401 with no session, 403 for CSRF with one (who is known).
    let n = r.count();
    let res = post_as(r.router(), "/api/sign-out", None, &json!({})).await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);
    expect(
        &r.one_new(n),
        "/api/sign-out",
        "sign_out",
        "refused",
        Some("no_session"),
        401,
        None,
        "{}",
    );
    let n = r.count();
    let h = [("host", HOST), ("cookie", cookie.as_str())];
    let res = send(r.router(), "POST", "/api/sign-out", &h, b"{}".to_vec()).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    expect(
        &r.one_new(n),
        "/api/sign-out",
        "sign_out",
        "refused",
        Some("csrf"),
        403,
        who,
        "{}",
    );
    // A forged cookie is no session.
    let n = r.count();
    let forged = format!("{}={}", common::COOKIE, b64(&[7u8; 32]));
    let res = post_as(
        r.router(),
        "/api/sign-out-everywhere",
        Some(&forged),
        &json!({}),
    )
    .await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);
    expect(
        &r.one_new(n),
        "/api/sign-out-everywhere",
        "sign_out_everywhere",
        "refused",
        Some("no_session"),
        401,
        None,
        "{}",
    );
    // The session is untouched by all of that.
    assert_eq!(r.status_of("/api/session", &cookie).await, StatusCode::OK);
}

#[tokio::test]
async fn the_thirty_first_post_and_a_lockout_are_recorded() {
    let r = rig("audit_429");
    for _ in 0..30 {
        post_as(r.router(), "/auth/login/start", None, &json!({})).await;
    }
    let n = r.count();
    assert_eq!(n, 30);
    let res = post_as(r.router(), "/auth/login/start", None, &json!({})).await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
    expect(
        &r.one_new(n),
        "/auth/login/start",
        "login.start",
        "refused",
        Some("rate_limited"),
        429,
        None,
        "{}",
    );
    r.clock.advance(11 * MIN);
    // Five failed finishes lock finishes; the sixth is a recorded 429.
    let junk = json!({"rawId": "AAAA", "response": {"clientDataJSON": "!", "authenticatorData": "!", "signature": "!"}});
    for _ in 0..5 {
        let n = r.count();
        let res = post_as(r.router(), "/auth/login/finish", None, &junk).await;
        assert_eq!(res.status, StatusCode::FORBIDDEN);
        expect(
            &r.one_new(n),
            "/auth/login/finish",
            "login.finish",
            "refused",
            Some("check_failed"),
            403,
            None,
            r#"{"check":"encoding"}"#,
        );
    }
    let n = r.count();
    let res = post_as(r.router(), "/auth/login/finish", None, &junk).await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
    expect(
        &r.one_new(n),
        "/auth/login/finish",
        "login.finish",
        "refused",
        Some("locked_out"),
        429,
        None,
        "{}",
    );
}

#[tokio::test]
async fn sign_in_and_registration_rows_say_who_and_how() {
    let r = rig("audit_ceremonies");
    // First run: a wrong code, a missing code, then the right one.
    let n = r.count();
    let res = post_as(
        r.router(),
        "/auth/register/start",
        None,
        &json!({"setup_code": "wrong"}),
    )
    .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    expect(
        &r.one_new(n),
        "/auth/register/start",
        "register.start",
        "refused",
        Some("check_failed"),
        403,
        None,
        r#"{"check":"setup code"}"#,
    );
    let n = r.count();
    let res = post_as(r.router(), "/auth/register/start", None, &json!({})).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    expect(
        &r.one_new(n),
        "/auth/register/start",
        "register.start",
        "refused",
        Some("not_allowed"),
        403,
        None,
        r#"{"check":"registration not allowed"}"#,
    );
    let a = Authenticator::new();
    let n = r.count();
    let start = post_as(
        r.router(),
        "/auth/register/start",
        None,
        &json!({"setup_code": SETUP_CODE}),
    )
    .await;
    assert_eq!(start.status, StatusCode::OK);
    expect(
        &r.one_new(n),
        "/auth/register/start",
        "register.start",
        "allowed",
        None,
        200,
        None,
        r#"{"authority":"first_run"}"#,
    );
    let n = r.count();
    let res = post_as(
        r.router(),
        "/auth/register/finish",
        None,
        &a.register_body(&start.json(), Some(SETUP_CODE)),
    )
    .await;
    assert_eq!(res.status, StatusCode::OK);
    expect(
        &r.one_new(n),
        "/auth/register/finish",
        "register.finish",
        "allowed",
        None,
        200,
        None,
        r#"{"authority":"first_run"}"#,
    );
    // Sign in: `who` is the passkey that signed in, though the request had no
    // session.
    let n = r.count();
    let start = post_as(r.router(), "/auth/login/start", None, &json!({})).await;
    let res = post_as(
        r.router(),
        "/auth/login/finish",
        None,
        &a.login_body(&start.json()),
    )
    .await;
    assert_eq!(res.status, StatusCode::OK);
    let cookie = res.cookie().unwrap();
    let rows = r.rows();
    assert_eq!(rows.len(), n + 2);
    expect(
        &rows[n + 1],
        "/auth/login/finish",
        "login.finish",
        "allowed",
        None,
        200,
        Some(1),
        r#"{"passkey":1}"#,
    );
    // A bad sign-in names the check and no passkey.
    let n = r.count();
    let start = post_as(r.router(), "/auth/login/start", None, &json!({})).await;
    let mut bad = Authenticator::new();
    bad.credential_id = vec![9; 32];
    let res = post_as(
        r.router(),
        "/auth/login/finish",
        None,
        &bad.login_body(&start.json()),
    )
    .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    let rows = r.rows();
    expect(
        &rows[n + 1],
        "/auth/login/finish",
        "login.finish",
        "refused",
        Some("check_failed"),
        403,
        None,
        r#"{"check":"unknown credential"}"#,
    );
    // A registration from a session.
    let n = r.count();
    let res = post_as(
        r.router(),
        "/auth/register/start",
        Some(&cookie),
        &json!({}),
    )
    .await;
    assert_eq!(res.status, StatusCode::OK);
    expect(
        &r.one_new(n),
        "/auth/register/start",
        "register.start",
        "allowed",
        None,
        200,
        Some(1),
        r#"{"authority":"session"}"#,
    );
}

#[tokio::test]
async fn sign_out_rows_and_the_step_up_rows() {
    let r = rig("audit_sign_out");
    let (a, one) = r.signed_in().await;
    let two = login(r.router(), &a, None).await.cookie().unwrap();
    let n = r.count();
    let res = post_as(r.router(), "/api/sign-out", Some(&one), &json!({})).await;
    assert_eq!(res.status, StatusCode::OK);
    expect(
        &r.one_new(n),
        "/api/sign-out",
        "sign_out",
        "allowed",
        None,
        200,
        Some(1),
        "{}",
    );
    // No session: step-up/start is a recorded 401.
    let n = r.count();
    let res = post_as(r.router(), "/auth/step-up/start", Some(&one), &json!({})).await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);
    assert!(res.body.is_empty());
    expect(
        &r.one_new(n),
        "/auth/step-up/start",
        "step_up.start",
        "refused",
        Some("no_session"),
        401,
        None,
        "{}",
    );
    let n = r.count();
    let res = post_as(r.router(), "/auth/step-up/finish", None, &json!({})).await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);
    expect(
        &r.one_new(n),
        "/auth/step-up/finish",
        "step_up.finish",
        "refused",
        Some("no_session"),
        401,
        None,
        "{}",
    );
    // A good step-up: two allowed rows.
    let n = r.count();
    let res = step_up(&r, &a, &two).await;
    assert_eq!(res.status, StatusCode::OK);
    let rows = r.rows();
    assert_eq!(rows.len(), n + 2);
    expect(
        &rows[n],
        "/auth/step-up/start",
        "step_up.start",
        "allowed",
        None,
        200,
        Some(1),
        "{}",
    );
    expect(
        &rows[n + 1],
        "/auth/step-up/finish",
        "step_up.finish",
        "allowed",
        None,
        200,
        Some(1),
        r#"{"passkey":1}"#,
    );
    // A bad assertion.
    let n = r.count();
    let start = post_as(r.router(), "/auth/step-up/start", Some(&two), &json!({})).await;
    let mut bad = a.login_body(&start.json());
    bad["response"]["signature"] = json!(b64(&[1, 2, 3]));
    let res = post_as(r.router(), "/auth/step-up/finish", Some(&two), &bad).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    let rows = r.rows();
    expect(
        &rows[n + 1],
        "/auth/step-up/finish",
        "step_up.finish",
        "refused",
        Some("check_failed"),
        403,
        Some(1),
        r#"{"check":"signature"}"#,
    );
    // Sign out everywhere counts the sessions it ended.
    let n = r.count();
    let res = post_as(
        r.router(),
        "/api/sign-out-everywhere",
        Some(&two),
        &json!({}),
    )
    .await;
    assert_eq!(res.status, StatusCode::OK);
    expect(
        &r.one_new(n),
        "/api/sign-out-everywhere",
        "sign_out_everywhere",
        "allowed",
        None,
        200,
        Some(1),
        r#"{"sessions":1}"#,
    );
}

#[tokio::test]
async fn other_methods_an_oversized_body_and_a_handlers_503_are_one_row_each() {
    let r = rig("audit_odd_requests");
    let (_, cookie) = r.signed_in().await;
    let put = |path: &'static str, method: &'static str, cookie: Option<String>| {
        let router = r.router().clone();
        async move {
            let mut h = vec![
                ("host", HOST),
                ("origin", ORIGIN),
                ("content-type", "application/json"),
            ];
            if let Some(c) = cookie.as_deref() {
                h.push(("cookie", c));
            }
            send(&router, method, path, &h, b"{}".to_vec()).await
        }
    };
    let n = r.count();
    let res = put("/api/sign-out", "PUT", Some(cookie.clone())).await;
    assert_eq!(res.status, StatusCode::METHOD_NOT_ALLOWED);
    expect(
        &r.one_new(n),
        "/api/sign-out",
        "sign_out",
        "refused",
        Some("method_not_allowed"),
        405,
        Some(1),
        "{}",
    );
    let n = r.count();
    let res = put("/auth/login/start", "DELETE", None).await;
    assert_eq!(res.status, StatusCode::METHOD_NOT_ALLOWED);
    expect(
        &r.one_new(n),
        "/auth/login/start",
        "login.start",
        "refused",
        Some("method_not_allowed"),
        405,
        None,
        "{}",
    );
    // The session survived the PUT.
    assert_eq!(r.status_of("/api/session", &cookie).await, StatusCode::OK);
    // A body over 32 KiB.
    let n = r.count();
    let big = json!({"pad": "x".repeat(40 * 1024)});
    let res = post_as(r.router(), "/auth/login/finish", None, &big).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    expect(
        &r.one_new(n),
        "/auth/login/finish",
        "login.finish",
        "refused",
        Some("bad_request"),
        403,
        None,
        r#"{"check":"body"}"#,
    );
    // The handler's own 503.
    r.random.fail.store(true, Ordering::SeqCst);
    let n = r.count();
    let res = post_as(r.router(), "/auth/login/start", None, &json!({})).await;
    assert_eq!(res.status, StatusCode::SERVICE_UNAVAILABLE);
    expect(
        &r.one_new(n),
        "/auth/login/start",
        "login.start",
        "refused",
        Some("unavailable"),
        503,
        None,
        "{}",
    );
}

#[tokio::test]
async fn a_post_to_a_read_route_is_405_with_no_handler_and_no_row_on_both_prefixes() {
    let r = rig("audit_405");
    let (_, cookie) = r.signed_in().await;
    // The real `/api/session` is a read route.
    let n = r.count();
    let res = post_as(r.router(), "/api/session", Some(&cookie), &json!({})).await;
    assert_eq!(res.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(r.count(), n);
    // A read route that also has a POST handler, on each prefix.
    let calls = Arc::new(AtomicUsize::new(0));
    let router = custom_router(&r, calls.clone());
    for path in ["/api/dummy", "/auth/dummy"] {
        let res = post_as(&router, path, Some(&cookie), &json!({})).await;
        assert_eq!(res.status, StatusCode::METHOD_NOT_ALLOWED, "{path}");
        let res = send(
            &router,
            "DELETE",
            path,
            &[
                ("host", HOST),
                ("origin", ORIGIN),
                ("content-type", "application/json"),
                ("cookie", cookie.as_str()),
            ],
            vec![],
        )
        .await;
        assert_eq!(res.status, StatusCode::METHOD_NOT_ALLOWED, "{path}");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(r.count(), n);
    // A GET on the same paths runs the handler.
    for path in ["/api/dummy", "/auth/dummy"] {
        let res = get_as(&router, path, Some(&cookie)).await;
        assert_eq!(res.status, StatusCode::OK, "{path}");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    // Any other path of `/auth` is still 404, and of `/api` still needs a session.
    assert_eq!(
        post_as(&router, "/auth/unknown", None, &json!({}))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        post_as(&router, "/api/unknown", Some(&cookie), &json!({}))
            .await
            .status,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(r.count(), n);
}

/// A router with routes the hub does not have, behind the hub's own guard, the
/// same database and the same sessions.
fn custom_router(r: &Rig, calls: Arc<AtomicUsize>) -> Router {
    let h = |calls: Arc<AtomicUsize>| {
        move || {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                "ok"
            }
        }
    };
    let (router, writes) = Routes::<()>::new()
        .read("/api/dummy", get(h(calls.clone())).post(h(calls.clone())))
        .read("/auth/dummy", get(h(calls.clone())).post(h(calls.clone())))
        .write(
            "/api/danger",
            "danger.api",
            StepUp::Required,
            post(h(calls.clone())),
        )
        .write(
            "/auth/danger",
            "danger.auth",
            StepUp::Required,
            post(h(calls.clone())),
        )
        .write(
            "/auth/maybe",
            "maybe.auth",
            StepUp::WhenSignedIn,
            post(h(calls.clone())),
        )
        .into_parts();
    let audit = Arc::new(Audit::new(r.hub.db.clone(), r.clock.clone()));
    router.layer(axum::middleware::from_fn_with_state(
        hub::auth::Guard::new(r.hub.auth.clone(), audit, writes),
        hub::auth::guard,
    ))
}

#[tokio::test]
async fn a_route_marked_step_up_refuses_a_stale_session_with_a_fixed_answer() {
    let r = rig("audit_marker");
    let (_, cookie) = r.signed_in().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let router = custom_router(&r, calls.clone());
    let base = r.rows().len();
    // Fresh: the handler runs.
    let res = post_as(&router, "/api/danger", Some(&cookie), &json!({})).await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    r.clock.advance(10 * MIN - 1);
    let res = post_as(&router, "/auth/danger", Some(&cookie), &json!({})).await;
    assert_eq!(res.status, StatusCode::OK);
    r.clock.advance(1);
    for path in ["/api/danger", "/auth/danger", "/auth/maybe"] {
        let res = post_as(&router, path, Some(&cookie), &json!({})).await;
        assert_eq!(res.status, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(res.body, br#"{"error":"step_up_required"}"#, "{path}");
        assert_eq!(res.headers["content-type"], "application/json");
        assert_eq!(res.headers["cache-control"], "no-store");
        assert!(res.headers.get("set-cookie").is_none());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2, "no handler ran when stale");
    let rows = r.rows();
    assert_eq!(rows.len(), base + 2 + 3);
    expect(
        &rows[base + 2],
        "/api/danger",
        "danger.api",
        "refused",
        Some("step_up_required"),
        403,
        Some(1),
        "{}",
    );
    // `WhenSignedIn` lets a request with no session go on; `Required` does not.
    let res = post_as(&router, "/auth/maybe", None, &json!({})).await;
    assert_eq!(res.status, StatusCode::OK);
    let res = post_as(&router, "/auth/danger", None, &json!({})).await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);
    // The step-up answer is the same function a handler uses.
    let direct = hub::auth::step_up_required();
    assert_eq!(direct.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn without_an_auth_table_nothing_is_recorded_and_every_answer_is_as_before() {
    let r = rig_with("audit_no_auth", false);
    for (method, path, want) in [
        ("POST", "/api/sign-out", StatusCode::UNAUTHORIZED),
        ("POST", "/api/audit", StatusCode::UNAUTHORIZED),
        ("GET", "/api/audit", StatusCode::UNAUTHORIZED),
        ("POST", "/auth/login/start", StatusCode::NOT_FOUND),
        ("POST", "/auth/step-up/finish", StatusCode::NOT_FOUND),
    ] {
        let res = send(r.router(), method, path, &[("host", "anything")], vec![]).await;
        assert_eq!(res.status, want, "{path}");
        assert!(res.body.is_empty());
    }
    assert_eq!(
        send(r.router(), "GET", "/readyz", &[], vec![]).await.status,
        StatusCode::OK
    );
    assert_eq!(r.count(), 0);
}

// ---- fail closed ----

#[tokio::test]
async fn a_row_that_cannot_be_reserved_fails_closed_before_the_handler_acts() {
    let r = rig("audit_fail_insert");
    let (a, cookie) = r.signed_in().await;
    // Make the sign-in options first: its challenge is valid for 5 minutes.
    let start = post_as(r.router(), "/auth/login/start", None, &json!({})).await;
    let body = a.login_body(&start.json());
    r.conn()
        .execute_batch(
            "CREATE TRIGGER no_audit BEFORE INSERT ON audit \
             BEGIN SELECT RAISE(ABORT, 'x'); END;",
        )
        .unwrap();
    let sessions = r.scalar("SELECT count(*) FROM sessions");
    let rows = r.count();
    let res = post_as(r.router(), "/api/sign-out", Some(&cookie), &json!({})).await;
    assert_eq!(res.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(res.body.is_empty());
    assert!(res.headers.get("set-cookie").is_none());
    // The handler did not run: the session still works.
    assert_eq!(r.status_of("/api/session", &cookie).await, StatusCode::OK);
    let res = post_as(r.router(), "/auth/login/finish", None, &body).await;
    assert_eq!(res.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(res.headers.get("set-cookie").is_none());
    assert_eq!(r.scalar("SELECT count(*) FROM sessions"), sessions);
    // A refusal by the guard needs its row too.
    let h = [
        ("host", "other.example"),
        ("origin", ORIGIN),
        ("content-type", "application/json"),
    ];
    let res = send(r.router(), "POST", "/auth/login/start", &h, b"{}".to_vec()).await;
    assert_eq!(res.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r.count(), rows);
    // A read still works.
    assert_eq!(
        get_as(r.router(), "/auth/state", None).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_row_that_cannot_be_finished_gives_a_fresh_503_and_stays_unfinished() {
    let r = rig("audit_fail_update");
    let (a, _) = r.signed_in().await;
    let start = post_as(r.router(), "/auth/login/start", None, &json!({})).await;
    let body = a.login_body(&start.json());
    r.conn()
        .execute_batch(
            "CREATE TRIGGER no_finish BEFORE UPDATE ON audit \
             BEGIN SELECT RAISE(ABORT, 'x'); END;",
        )
        .unwrap();
    let n = r.count();
    let res = post_as(r.router(), "/auth/login/finish", None, &body).await;
    assert_eq!(res.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(res.body.is_empty());
    assert!(res.headers.get("set-cookie").is_none());
    assert!(!res.headers.contains_key("content-type"));
    let row = r.one_new(n);
    assert_eq!(row.route, "/auth/login/finish");
    assert_eq!(row.action, "login.finish");
    assert_eq!(row.outcome, "unfinished");
    assert_eq!((row.reason, row.status, row.who), (None, None, None));
}

// ---- retention ----

fn new_row(action: &'static str, outcome: Outcome, who: Option<i64>) -> NewRow {
    NewRow {
        who,
        route: "/x",
        action,
        outcome,
        reason: (outcome == Outcome::Refused).then_some(Reason::NoSession),
        status: Some(200),
        summary: Summary::new(),
    }
}

struct Store {
    audit: Arc<Audit>,
    conn: Connection,
}

fn store(name: &str, keep: i64) -> Store {
    let path = common::test_dir(name).join("hub.sqlite3");
    let db = hub::db::Db::open(&path).unwrap();
    Store {
        audit: Arc::new(Audit::with_limits(db, TestClock::new(T0), keep)),
        conn: Connection::open(&path).unwrap(),
    }
}

impl Store {
    fn kind(&self, action: &str, outcome: &str, anonymous: bool) -> i64 {
        self.conn
            .query_row(
                "SELECT count(*) FROM audit WHERE action = ?1 AND outcome = ?2 \
                 AND (who IS NULL) = ?3",
                (action, outcome, i64::from(anonymous)),
                |r| r.get(0),
            )
            .unwrap()
    }
}

#[tokio::test]
async fn a_flood_of_one_kind_removes_no_row_of_another() {
    let s = store("audit_retention", 3);
    for _ in 0..2 {
        s.audit
            .record(new_row("login.finish", Outcome::Allowed, Some(1)))
            .await
            .unwrap();
        s.audit
            .record(new_row("step_up.finish", Outcome::Refused, Some(1)))
            .await
            .unwrap();
        s.audit
            .record(new_row("login.start", Outcome::Allowed, Some(1)))
            .await
            .unwrap();
    }
    // (a) A flood of anonymous allowed login.start rows.
    for _ in 0..20 {
        s.audit
            .record(new_row("login.start", Outcome::Allowed, None))
            .await
            .unwrap();
    }
    // (b) A flood of anonymous no_session refusals at step-up/finish.
    for _ in 0..20 {
        s.audit
            .record(new_row("step_up.finish", Outcome::Refused, None))
            .await
            .unwrap();
    }
    // (c) The other actions and the signed-in kinds are whole.
    assert_eq!(s.kind("login.finish", "allowed", false), 2);
    assert_eq!(s.kind("step_up.finish", "refused", false), 2);
    assert_eq!(s.kind("login.start", "allowed", false), 2);
    // (d) The flooded kinds stop at their limit.
    assert_eq!(s.kind("login.start", "allowed", true), 3);
    assert_eq!(s.kind("step_up.finish", "refused", true), 3);
    // `unfinished` is bounded too, and a finish prunes the kind it lands in.
    let mut ids = Vec::new();
    for _ in 0..10 {
        ids.push(
            s.audit
                .record(new_row("sign_out", Outcome::Unfinished, Some(1)))
                .await
                .unwrap(),
        );
    }
    assert_eq!(s.kind("sign_out", "unfinished", false), 3);
    for id in &ids[7..] {
        s.audit
            .finish(*id, Outcome::Allowed, None, 200, Some(1), Summary::new())
            .await
            .unwrap();
    }
    assert_eq!(s.kind("sign_out", "allowed", false), 3);
    assert_eq!(s.kind("sign_out", "unfinished", false), 0);
    // Finishing a row that was pruned is an error, not a silent success.
    assert!(
        s.audit
            .finish(ids[0], Outcome::Allowed, None, 200, Some(1), Summary::new())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn an_id_is_never_used_twice() {
    let s = store("audit_ids", 3);
    let mut last = 0;
    for _ in 0..6 {
        last = s
            .audit
            .record(new_row("a", Outcome::Allowed, None))
            .await
            .unwrap();
    }
    assert_eq!(last, 6);
    // Delete the newest row; the next id is still new.
    s.conn
        .execute("DELETE FROM audit WHERE id = ?1", [last])
        .unwrap();
    let next = s
        .audit
        .record(new_row("a", Outcome::Allowed, None))
        .await
        .unwrap();
    assert_eq!(next, 7);
}

// ---- GET /api/audit ----

#[tokio::test]
async fn the_audit_route_pages_newest_first_and_changes_nothing() {
    let r = rig("audit_get");
    let (_, cookie) = r.signed_in().await;
    // 401 without a session; the answer has no data.
    let res = get_as(r.router(), "/api/audit", None).await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);
    assert!(res.body.is_empty());
    for _ in 0..7 {
        post_as(r.router(), "/auth/login/start", None, &json!({})).await;
    }
    let total = r.count() as i64;
    let all = get_as(r.router(), "/api/audit?limit=200", Some(&cookie))
        .await
        .json();
    let items = all["items"].as_array().unwrap();
    assert_eq!(items.len() as i64, total);
    assert!(all["next_before"].is_null());
    let ids: Vec<i64> = items.iter().map(|i| i["id"].as_i64().unwrap()).collect();
    assert!(ids.windows(2).all(|w| w[0] > w[1]), "newest first");
    let first = &items[0];
    assert_eq!(first["action"], "login.start");
    assert_eq!(first["outcome"], "allowed");
    assert_eq!(first["status"], 200);
    assert!(first["summary"].is_object());
    assert!(first["who"].is_null());
    assert_eq!(first["at_ms"], T0);
    // Three pages of four, with `before`; no row repeats or is skipped.
    let mut seen = Vec::new();
    let mut before: Option<i64> = None;
    let mut pages = 0;
    loop {
        let path = match before {
            Some(b) => format!("/api/audit?limit=4&before={b}"),
            None => "/api/audit?limit=4".to_string(),
        };
        let page = get_as(r.router(), &path, Some(&cookie)).await.json();
        pages += 1;
        for i in page["items"].as_array().unwrap() {
            seen.push(i["id"].as_i64().unwrap());
        }
        match page["next_before"].as_i64() {
            Some(b) => before = Some(b),
            None => break,
        }
    }
    assert_eq!(seen, ids);
    assert_eq!(pages as i64, (total + 3) / 4);
    // The default page size is 50.
    for _ in 0..2 {
        r.clock.advance(11 * MIN);
        for _ in 0..25 {
            post_as(r.router(), "/auth/login/start", None, &json!({})).await;
        }
    }
    assert!(r.count() > 60);
    let page = get_as(r.router(), "/api/audit", Some(&cookie)).await.json();
    assert_eq!(page["items"].as_array().unwrap().len(), 50);
    assert!(page["next_before"].is_i64());
    // Bad queries are an empty 400, never clamped.
    for q in [
        "limit=0",
        "limit=201",
        "limit=abc",
        "limit=-1",
        "limit=%32",
        "before=abc",
        "before=-1",
        "before=%31",
        "before=+1",
        "before=12345678901234567890",
        "nope=1",
        "limit=1&limit=2",
    ] {
        let res = get_as(r.router(), &format!("/api/audit?{q}"), Some(&cookie)).await;
        assert_eq!(res.status, StatusCode::BAD_REQUEST, "{q}");
        assert!(res.body.is_empty(), "{q}");
    }
    let res = get_as(r.router(), "/api/audit?", Some(&cookie)).await;
    assert_eq!(res.status, StatusCode::OK);
    // No other method does anything, and nothing deletes or edits a row.
    let rows = r.rows();
    for method in ["POST", "PUT", "DELETE", "PATCH"] {
        let h = [
            ("host", HOST),
            ("origin", ORIGIN),
            ("content-type", "application/json"),
            ("cookie", cookie.as_str()),
        ];
        let res = send(r.router(), method, "/api/audit", &h, b"{}".to_vec()).await;
        assert_eq!(res.status, StatusCode::METHOD_NOT_ALLOWED, "{method}");
        let res = send(r.router(), method, "/api/audit/1", &h, b"{}".to_vec()).await;
        assert_eq!(res.status, StatusCode::METHOD_NOT_ALLOWED, "{method}");
    }
    assert_eq!(r.rows(), rows);
}

// ---- box 2: step-up ----

#[tokio::test]
async fn a_step_up_lasts_ten_minutes_and_a_new_one_renews_that_session_only() {
    let r = rig("audit_step_up");
    let (a, cookie) = r.signed_in().await;
    let other = login(r.router(), &a, None).await.cookie().unwrap();
    let register = |c: &str| {
        let c = c.to_string();
        let router = r.router().clone();
        async move { post_as(&router, "/auth/register/start", Some(&c), &json!({})).await }
    };
    r.clock.advance(10 * MIN - 1);
    assert_eq!(register(&cookie).await.status, StatusCode::OK);
    r.clock.advance(1);
    let res = register(&cookie).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(res.body, br#"{"error":"step_up_required"}"#);
    assert_eq!(res.headers["content-type"], "application/json");
    assert_eq!(res.headers["cache-control"], "no-store");
    let sessions = r.scalar("SELECT count(*) FROM sessions");
    let res = step_up(&r, &a, &cookie).await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(res.json(), json!({"ok": true}));
    assert!(res.headers.get("set-cookie").is_none());
    assert_eq!(r.scalar("SELECT count(*) FROM sessions"), sessions);
    let rows: Vec<i64> = {
        let c = r.conn();
        let mut s = c
            .prepare("SELECT step_up_at_ms FROM sessions ORDER BY created_at_ms, rowid")
            .unwrap();
        s.query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(rows[0], (T0 + 10 * MIN) as i64, "this session is fresh");
    assert_eq!(rows[1], T0 as i64, "the other session is unchanged");
    assert_eq!(register(&cookie).await.status, StatusCode::OK);
    // The other session still needs its own.
    assert_eq!(register(&other).await.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn step_up_needs_a_session_and_its_own_challenge_kind() {
    let r = rig("audit_step_up_kinds");
    let (a, cookie) = r.signed_in().await;
    let res = post_as(r.router(), "/auth/step-up/start", None, &json!({})).await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);
    // A login challenge is refused at step-up/finish.
    let login_opts = post_as(r.router(), "/auth/login/start", None, &json!({}))
        .await
        .json();
    let res = post_as(
        r.router(),
        "/auth/step-up/finish",
        Some(&cookie),
        &a.login_body(&login_opts),
    )
    .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    // A step-up challenge is refused at login/finish and at register/finish.
    let opts = post_as(r.router(), "/auth/step-up/start", Some(&cookie), &json!({}))
        .await
        .json();
    let res = post_as(r.router(), "/auth/login/finish", None, &a.login_body(&opts)).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(r.scalar("SELECT count(*) FROM sessions"), 1);
    let opts = post_as(r.router(), "/auth/step-up/start", Some(&cookie), &json!({}))
        .await
        .json();
    let mut second = Authenticator::new();
    second.credential_id = (50u8..82).collect();
    let res = post_as(
        r.router(),
        "/auth/register/finish",
        Some(&cookie),
        &second.register_body(&opts, None),
    )
    .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(r.hub.db.passkey_count().unwrap(), 1);
    // A challenge that session A started is refused with session B's cookie.
    let b = login(r.router(), &a, None).await.cookie().unwrap();
    let opts = post_as(r.router(), "/auth/step-up/start", Some(&cookie), &json!({}))
        .await
        .json();
    let res = post_as(
        r.router(),
        "/auth/step-up/finish",
        Some(&b),
        &a.login_body(&opts),
    )
    .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert!(res.headers.get("set-cookie").is_none());
    // That used the challenge up: it does not work for A either.
    let res = post_as(
        r.router(),
        "/auth/step-up/finish",
        Some(&cookie),
        &a.login_body(&opts),
    )
    .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn failed_step_ups_count_towards_the_lockout() {
    let r = rig("audit_step_up_lockout");
    let (a, cookie) = r.signed_in().await;
    let junk = json!({"rawId": "AAAA", "response": {"clientDataJSON": "!", "authenticatorData": "!", "signature": "!"}});
    for _ in 0..5 {
        let res = post_as(r.router(), "/auth/step-up/finish", Some(&cookie), &junk).await;
        assert_eq!(res.status, StatusCode::FORBIDDEN);
    }
    let start = post_as(r.router(), "/auth/step-up/start", Some(&cookie), &json!({})).await;
    assert_eq!(start.status, StatusCode::OK);
    let res = post_as(
        r.router(),
        "/auth/step-up/finish",
        Some(&cookie),
        &a.login_body(&start.json()),
    )
    .await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(res.headers.get("set-cookie").is_none());
    // The shared lockout holds sign-in closed too.
    let start = post_as(r.router(), "/auth/login/start", None, &json!({})).await;
    let res = post_as(
        r.router(),
        "/auth/login/finish",
        None,
        &a.login_body(&start.json()),
    )
    .await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn a_session_that_ends_before_the_finish_is_not_stepped_up_and_the_counter_stays() {
    let r = rig("audit_step_up_revoked");
    let (mut a, cookie) = r.signed_in().await;
    a.counter = 5;
    let start = post_as(r.router(), "/auth/step-up/start", Some(&cookie), &json!({})).await;
    let body = a.login_body(&start.json());
    // Another session ends this one.
    let other = login(r.router(), &Authenticator::new(), None)
        .await
        .cookie()
        .unwrap();
    let res = post_as(
        r.router(),
        "/api/sign-out-everywhere",
        Some(&other),
        &json!({}),
    )
    .await;
    assert_eq!(res.status, StatusCode::OK);
    let res = post_as(r.router(), "/auth/step-up/finish", Some(&cookie), &body).await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);
    assert!(res.headers.get("set-cookie").is_none());
    assert_eq!(r.scalar("SELECT sign_count FROM passkeys"), 0);
    // The store itself rolls back when the session is gone.
    let n = r.hub.db.step_up(1, 9, &[3u8; 32], (T0 + 1) as i64).unwrap();
    assert!(!n);
    assert_eq!(r.scalar("SELECT sign_count FROM passkeys"), 0);
    assert_eq!(
        r.scalar("SELECT count(*) FROM passkeys WHERE last_used_at_ms IS NOT NULL"),
        1
    );
}

#[tokio::test]
async fn a_step_up_on_day_89_does_not_move_the_ninety_day_cap() {
    let r = rig("audit_step_up_cap");
    let (a, cookie) = r.signed_in().await;
    let created = r.scalar("SELECT created_at_ms FROM sessions");
    for _ in 0..8 {
        r.clock.advance(11 * DAY);
        assert_eq!(r.status_of("/api/session", &cookie).await, StatusCode::OK);
    }
    r.clock.advance(DAY);
    assert_eq!(step_up(&r, &a, &cookie).await.status, StatusCode::OK);
    assert_eq!(r.scalar("SELECT created_at_ms FROM sessions"), created);
    r.clock.set(T0 + 90 * DAY);
    assert_eq!(
        r.status_of("/api/session", &cookie).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn after_the_clock_goes_back_a_step_up_makes_the_session_fresh_at_the_new_time() {
    let r = rig("audit_step_up_clock");
    let (a, cookie) = r.signed_in().await;
    r.clock.set(T0 - 60 * MIN);
    // The stored time is in the future, so it is not fresh.
    let res = post_as(
        r.router(),
        "/auth/register/start",
        Some(&cookie),
        &json!({}),
    )
    .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(step_up(&r, &a, &cookie).await.status, StatusCode::OK);
    assert_eq!(
        r.scalar("SELECT step_up_at_ms FROM sessions"),
        (T0 - 60 * MIN) as i64
    );
    let res = post_as(
        r.router(),
        "/auth/register/start",
        Some(&cookie),
        &json!({}),
    )
    .await;
    assert_eq!(res.status, StatusCode::OK);
}

#[tokio::test]
async fn a_step_up_answer_never_sets_a_cookie() {
    let r = rig("audit_step_up_cookie");
    let (a, cookie) = r.signed_in().await;
    let start = post_as(r.router(), "/auth/step-up/start", Some(&cookie), &json!({})).await;
    assert!(start.headers.get("set-cookie").is_none());
    let fin = post_as(
        r.router(),
        "/auth/step-up/finish",
        Some(&cookie),
        &a.login_body(&start.json()),
    )
    .await;
    assert_eq!(fin.status, StatusCode::OK);
    assert!(fin.headers.get("set-cookie").is_none());
    let bad = post_as(
        r.router(),
        "/auth/step-up/finish",
        Some(&cookie),
        &json!({}),
    )
    .await;
    assert!(bad.headers.get("set-cookie").is_none());
    let none = post_as(r.router(), "/auth/step-up/finish", None, &json!({})).await;
    assert!(none.headers.get("set-cookie").is_none());
}

// ---- box 4: no secret reaches a row ----

fn b64std(bytes: &[u8]) -> String {
    hub::base64::encode_std(bytes)
}

fn sha(bytes: &[u8]) -> Vec<u8> {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .to_vec()
}

/// A value as it may be found in a column: raw, base64url, standard base64
/// with and without padding, lower-case hex, and the hex of its SHA-256.
fn spellings(bytes: &[u8]) -> Vec<Vec<u8>> {
    vec![
        bytes.to_vec(),
        b64(bytes).into_bytes(),
        b64std(bytes).into_bytes(),
        b64std(bytes).trim_end_matches('=').as_bytes().to_vec(),
        common::hex(bytes).into_bytes(),
        common::hex(&sha(bytes)).into_bytes(),
    ]
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

#[derive(Default)]
struct Needles {
    list: Vec<(String, Vec<u8>)>,
}

impl Needles {
    fn add(&mut self, name: &str, bytes: &[u8]) {
        assert!(bytes.len() >= 4, "{name} is too short to look for");
        self.list.push((name.to_string(), bytes.to_vec()));
    }

    /// Looks for every spelling of every value in `haystack`.
    fn assert_absent(&self, what: &str, haystack: &[u8]) {
        for (name, bytes) in &self.list {
            for s in spellings(bytes) {
                assert!(
                    !contains(haystack, &s),
                    "{name} found in {what}: {}",
                    String::from_utf8_lossy(haystack)
                );
            }
        }
    }
}

const M_COOKIE: &str = "MARKER-COOKIE-malformed-9c1d";
const M_COOKIE_2: &str = "MARKER-OTHER-COOKIE-4be2";
const M_SETUP: &str = "MARKER-SETUP-CODE-77aa";
const M_ORIGIN: &str = "MARKER-ORIGIN-31f0.example";
const M_EXTRA: &str = "MARKER-EXTRA-FIELD-5d5d";
const M_SIG: &str = "MARKER-SIGNATURE-0e0e";
const M_AUTH_DATA: &str = "MARKER-AUTHDATA-6a6a";
const M_USER_HANDLE: &str = "MARKER-USERHANDLE-2c2c";
const M_RAW_ID: &str = "MARKER-RAWID-8f8f";
const M_HOST: &str = "marker-host-1a1a.example";
const M_UA: &str = "MARKER-USER-AGENT-b3b3";
const M_HEADER: &str = "MARKER-CUSTOM-HEADER-d4d4";
const M_SITE: &str = "MARKER-FETCH-SITE-e5e5";
const M_QUERY: &str = "MARKER-QUERY-f6f6";
const M_CHALLENGE: &str = "MARKER-CHALLENGE-0707";

const WRITE_PATHS: [&str; 8] = [
    "/auth/register/start",
    "/auth/register/finish",
    "/auth/login/start",
    "/auth/login/finish",
    "/auth/step-up/start",
    "/auth/step-up/finish",
    "/api/sign-out",
    "/api/sign-out-everywhere",
];

/// A finish body with a marker in every place a client can put one.
fn marked_body(challenge: &str, credential_id: &[u8]) -> Value {
    let cd = format!(
        "{{\"type\":\"webauthn.get\",\"challenge\":\"{challenge}\",\"origin\":\"https://{M_ORIGIN}\",\
         \"crossOrigin\":false,\"extra\":\"{M_EXTRA}\"}}"
    );
    json!({
        "id": M_RAW_ID,
        "rawId": b64(credential_id),
        "type": "public-key",
        "setup_code": M_SETUP,
        "response": {
            "clientDataJSON": b64(cd.as_bytes()),
            "authenticatorData": b64(M_AUTH_DATA.as_bytes()),
            "attestationObject": b64(M_AUTH_DATA.as_bytes()),
            "signature": b64(M_SIG.as_bytes()),
            "userHandle": b64(M_USER_HANDLE.as_bytes())
        }
    })
}

#[tokio::test]
async fn no_secret_or_request_text_reaches_an_audit_row() {
    let r = rig("audit_secrets");
    let mut secrets = Needles::default();
    for (name, m) in [
        ("cookie marker", M_COOKIE),
        ("cookie marker 2", M_COOKIE_2),
        ("setup marker", M_SETUP),
        ("origin marker", M_ORIGIN),
        ("extra marker", M_EXTRA),
        ("signature marker", M_SIG),
        ("authdata marker", M_AUTH_DATA),
        ("userhandle marker", M_USER_HANDLE),
        ("rawid marker", M_RAW_ID),
        ("host marker", M_HOST),
        ("ua marker", M_UA),
        ("header marker", M_HEADER),
        ("site marker", M_SITE),
        ("query marker", M_QUERY),
        ("challenge marker", M_CHALLENGE),
        ("setup code", SETUP_CODE),
    ] {
        secrets.add(name, m.as_bytes());
    }
    let a = Authenticator::new();
    secrets.add("credential id", &a.credential_id);
    secrets.add("public key", &a.public_key());
    // The marker values in every header a client controls.
    let cookie_markers = format!("{}={M_COOKIE}; other={M_COOKIE_2}", common::COOKIE);
    let well_formed_forged = format!("{}={}", common::COOKIE, b64(&[0xabu8; 32]));
    secrets.add("forged cookie id", &[0xabu8; 32]);
    let noise: Vec<(&str, &str)> = vec![
        ("user-agent", M_UA),
        ("x-marker-header", M_HEADER),
        ("referer", "https://marker-referer-9a9a.example/"),
    ];
    secrets.add("referer", b"marker-referer-9a9a");
    let q = format!("?q={M_QUERY}");

    let challenge_of = |res: &common::Reply| -> String {
        let j = res.json();
        j["challenge"].as_str().unwrap().to_string()
    };
    let note = |secrets: &mut Needles, challenge: &str| {
        secrets.add("challenge", &hub::base64::decode_url(challenge).unwrap());
    };

    // Phase A: every write route, with markers, and no session.
    for path in WRITE_PATHS {
        let url = format!("{path}{q}");
        let body = json!({"marker": M_EXTRA, "setup_code": M_SETUP});
        // A wrong Host, a wrong Origin and a wrong Sec-Fetch-Site.
        let mut h = vec![
            ("host", M_HOST),
            ("origin", ORIGIN),
            ("content-type", "application/json"),
        ];
        h.extend_from_slice(&noise);
        send(
            r.router(),
            "POST",
            &url,
            &h,
            serde_json::to_vec(&body).unwrap(),
        )
        .await;
        let mut h = vec![
            ("host", HOST),
            ("origin", "https://marker-origin-header-c8c8.example"),
            ("content-type", "application/json"),
        ];
        h.extend_from_slice(&noise);
        send(
            r.router(),
            "POST",
            &url,
            &h,
            serde_json::to_vec(&body).unwrap(),
        )
        .await;
        let mut h = vec![
            ("host", HOST),
            ("origin", ORIGIN),
            ("content-type", "application/json"),
            ("sec-fetch-site", M_SITE),
        ];
        h.extend_from_slice(&noise);
        send(
            r.router(),
            "POST",
            &url,
            &h,
            serde_json::to_vec(&body).unwrap(),
        )
        .await;
        // A malformed cookie and a well-formed forged one.
        for cookie in [&cookie_markers, &well_formed_forged] {
            post_with(r.router(), &url, Some(cookie), &noise, &body).await;
        }
        // Methods other than POST.
        let h = [
            ("host", HOST),
            ("origin", ORIGIN),
            ("content-type", "application/json"),
        ];
        send(r.router(), "PUT", &url, &h, b"{}".to_vec()).await;
    }
    secrets.add("marker origin header", b"marker-origin-header-c8c8");
    r.clock.advance(16 * MIN);

    // Phase B: first run and sign-in, with markers around the real values.
    let start = post_with(
        r.router(),
        &format!("/auth/register/start{q}"),
        None,
        &noise,
        &json!({"setup_code": M_SETUP}),
    )
    .await;
    assert_eq!(start.status, StatusCode::FORBIDDEN);
    let start = post_with(
        r.router(),
        &format!("/auth/register/start{q}"),
        None,
        &noise,
        &json!({"setup_code": SETUP_CODE}),
    )
    .await;
    assert_eq!(start.status, StatusCode::OK);
    let c1 = challenge_of(&start);
    note(&mut secrets, &c1);
    let body = a.register_body(&start.json(), Some(M_SETUP));
    let res = post_with(r.router(), "/auth/register/finish", None, &noise, &body).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    let start = post_with(
        r.router(),
        "/auth/register/start",
        None,
        &noise,
        &json!({"setup_code": SETUP_CODE}),
    )
    .await;
    let c2 = challenge_of(&start);
    note(&mut secrets, &c2);
    let body = a.register_body(&start.json(), Some(SETUP_CODE));
    let res = post_with(
        r.router(),
        &format!("/auth/register/finish{q}"),
        None,
        &noise,
        &body,
    )
    .await;
    assert_eq!(res.status, StatusCode::OK);
    // A login with markers in client data, signature, authenticator data.
    let start = post_with(r.router(), "/auth/login/start", None, &noise, &json!({})).await;
    let c3 = challenge_of(&start);
    note(&mut secrets, &c3);
    let res = post_with(
        r.router(),
        "/auth/login/finish",
        None,
        &noise,
        &marked_body(&c3, &a.credential_id),
    )
    .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    let start = post_with(r.router(), "/auth/login/start", None, &noise, &json!({})).await;
    let c4 = challenge_of(&start);
    note(&mut secrets, &c4);
    let res = post_with(
        r.router(),
        "/auth/login/finish",
        None,
        &noise,
        &marked_body(&marker_challenge(), &a.credential_id),
    )
    .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    let start = post_with(r.router(), "/auth/login/start", None, &noise, &json!({})).await;
    let c5 = challenge_of(&start);
    note(&mut secrets, &c5);
    let res = post_with(
        r.router(),
        &format!("/auth/login/finish{q}"),
        None,
        &noise,
        &a.login_body(&start.json()),
    )
    .await;
    assert_eq!(res.status, StatusCode::OK);
    let cookie = res.cookie().unwrap();
    let value = cookie.split_once('=').unwrap().1.to_string();
    let raw = hub::base64::decode_url(&value).unwrap();
    secrets.add("session id", &raw);
    secrets.add("session digest", &sha(&raw));
    r.clock.advance(16 * MIN);

    // Phase C: step-up, registration from a session, sign-out.
    let start = post_with(
        r.router(),
        "/auth/step-up/start",
        Some(&cookie),
        &noise,
        &json!({}),
    )
    .await;
    let c6 = challenge_of(&start);
    note(&mut secrets, &c6);
    let res = post_with(
        r.router(),
        "/auth/step-up/finish",
        Some(&cookie),
        &noise,
        &marked_body(&c6, &a.credential_id),
    )
    .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    let start = post_with(
        r.router(),
        "/auth/step-up/start",
        Some(&cookie),
        &noise,
        &json!({}),
    )
    .await;
    let c7 = challenge_of(&start);
    note(&mut secrets, &c7);
    let res = post_with(
        r.router(),
        &format!("/auth/step-up/finish{q}"),
        Some(&cookie),
        &noise,
        &a.login_body(&start.json()),
    )
    .await;
    assert_eq!(res.status, StatusCode::OK);
    let res = post_with(
        r.router(),
        "/auth/register/start",
        Some(&cookie),
        &noise,
        &json!({}),
    )
    .await;
    assert_eq!(res.status, StatusCode::OK);
    note(&mut secrets, &challenge_of(&res));
    r.clock.advance(11 * MIN);
    let res = post_with(
        r.router(),
        "/auth/register/start",
        Some(&cookie),
        &noise,
        &json!({}),
    )
    .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    let res = post_with(
        r.router(),
        &format!("/api/sign-out{q}"),
        Some(&cookie),
        &noise,
        &json!({}),
    )
    .await;
    assert_eq!(res.status, StatusCode::OK);
    let c = common::login(r.router(), &a, None).await.cookie().unwrap();
    let raw2 = hub::base64::decode_url(c.split_once('=').unwrap().1).unwrap();
    secrets.add("session id 2", &raw2);
    secrets.add("session digest 2", &sha(&raw2));
    let res = post_with(
        r.router(),
        "/api/sign-out-everywhere",
        Some(&c),
        &noise,
        &json!({}),
    )
    .await;
    assert_eq!(res.status, StatusCode::OK);
    r.clock.advance(16 * MIN);

    // Phase D: a lockout with marker bodies, then a final sign-in.
    let junk = json!({"id": M_RAW_ID, "rawId": "!!MARKER-RAWID-8f8f", "response": {
        "clientDataJSON": "!", "authenticatorData": b64(M_AUTH_DATA.as_bytes()),
        "signature": b64(M_SIG.as_bytes())}});
    for _ in 0..5 {
        post_with(r.router(), "/auth/login/finish", None, &noise, &junk).await;
    }
    let res = post_with(r.router(), "/auth/login/finish", None, &noise, &junk).await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
    r.clock.advance(16 * MIN);
    let c = common::login(r.router(), &a, None).await.cookie().unwrap();
    let raw3 = hub::base64::decode_url(c.split_once('=').unwrap().1).unwrap();
    secrets.add("session id 3", &raw3);
    secrets.add("session digest 3", &sha(&raw3));

    // A row left `unfinished`.
    r.conn()
        .execute_batch(
            "CREATE TRIGGER no_finish BEFORE UPDATE ON audit \
             BEGIN SELECT RAISE(ABORT, 'x'); END;",
        )
        .unwrap();
    let res = post_with(r.router(), "/api/sign-out", Some(&c), &noise, &json!({})).await;
    assert_eq!(res.status, StatusCode::SERVICE_UNAVAILABLE);
    r.conn().execute_batch("DROP TRIGGER no_finish;").unwrap();
    assert!(r.rows().iter().any(|row| row.outcome == "unfinished"));
    // What the sign-out had no session left for: read through a new sign-in.
    let c = common::login(r.router(), &a, None).await.cookie().unwrap();
    let raw4 = hub::base64::decode_url(c.split_once('=').unwrap().1).unwrap();
    secrets.add("session id 4", &raw4);
    secrets.add("session digest 4", &sha(&raw4));

    // Scan every column of every row, and the JSON the route returns.
    let rows = r.rows();
    assert!(rows.len() > 60, "{} rows", rows.len());
    for kind in ["allowed", "refused", "unfinished"] {
        assert!(rows.iter().any(|row| row.outcome == kind), "{kind}");
    }
    for action in [
        "register.start",
        "register.finish",
        "login.start",
        "login.finish",
        "step_up.start",
        "step_up.finish",
        "sign_out",
        "sign_out_everywhere",
    ] {
        assert!(rows.iter().any(|row| row.action == action), "{action}");
    }
    let second = Connection::open(&r.db_path).unwrap();
    let mut stmt = second.prepare("SELECT * FROM audit").unwrap();
    let cols = stmt.column_count();
    let mut dump = stmt.query([]).unwrap();
    let mut seen = 0;
    while let Some(row) = dump.next().unwrap() {
        let mut all = Vec::new();
        for i in 0..cols {
            use rusqlite::types::ValueRef;
            match row.get_ref(i).unwrap() {
                ValueRef::Null => {}
                ValueRef::Integer(n) => all.extend_from_slice(n.to_string().as_bytes()),
                ValueRef::Real(f) => all.extend_from_slice(f.to_string().as_bytes()),
                ValueRef::Text(t) | ValueRef::Blob(t) => all.extend_from_slice(t),
            }
            all.push(b'|');
        }
        secrets.assert_absent("an audit row", &all);
        seen += 1;
    }
    assert_eq!(seen, rows.len());
    let page = get_as(r.router(), "/api/audit?limit=200", Some(&c)).await;
    assert_eq!(page.status, StatusCode::OK);
    secrets.assert_absent("GET /api/audit", &page.body);
    // The scan itself finds a planted value, in each spelling.
    let mut planted = Needles::default();
    planted.add("planted", b"planted-value-1234");
    for s in spellings(b"planted-value-1234") {
        let mut hay = b"{\"summary\":\"".to_vec();
        hay.extend_from_slice(&s);
        assert!(std::panic::catch_unwind(|| planted.assert_absent("x", &hay)).is_err());
    }
}

fn marker_challenge() -> String {
    b64(M_CHALLENGE.as_bytes())
}

#[test]
fn the_bump_branch_is_made_from_the_parsed_version_alone() {
    let v = hub::release_rules::parse_version("1.20.3").unwrap();
    let s = Summary::new()
        .checked("branch", Checked::bump_branch(&v))
        .checked("version", Checked::declared(&v));
    assert_eq!(
        serde_json::from_str::<Value>(&s.to_json()).unwrap(),
        json!({"branch": "release-bump/v1.20.3", "version": "1.20.3"})
    );
}
