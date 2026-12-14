//! The GitHub transport (P1-01): path checks, request headers, the installation
//! token, the `ETag` store and the mapping of answers. Everything runs over a
//! recording double of the `Wire` seam: no test opens a connection, and the key
//! is the throwaway one under `tests/keys`.

mod common;

use std::collections::VecDeque;
use std::future::Future;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request};
use http_body_util::Full;
use hub::secrets::{
    GITHUB_APP_KEY_VAR, GITHUB_CLIENT_ID_VAR, GITHUB_INSTALLATION_ID_VAR, READ_TOKEN_VAR, Secrets,
};
use hub::sources::SourceError;
use hub::sources::github_app::{AppKey, GitHubApp};
use hub::sources::github_rest::{HttpAnswer, Transport};
use hub::sources::https::{
    ETAG_MAX_BYTES, ETAG_TTL_SECS, EtagStore, HttpsTransport, RawAnswer, Wire, check_path,
    get_request, read_capped, to_http_answer, token_request, url, user_agent, with_timeout,
};

const T0: u64 = 1_700_000_000;
const CLIENT_ID: &str = "Iv1.planted0client0id";
const TOKEN_A: &str = "ghs_PlantedInstallationTokenA";
const TOKEN_B: &str = "ghs_PlantedInstallationTokenB";
const PATH: &str = "/installation/repositories?per_page=100";
const READ_ONLY: &str = r#"{"metadata":"read","actions":"read"}"#;

fn hv(v: &str) -> HeaderValue {
    HeaderValue::from_str(v).unwrap()
}

fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
    let mut h = HeaderMap::new();
    for (k, v) in pairs {
        h.insert(HeaderName::from_bytes(k.as_bytes()).unwrap(), hv(v));
    }
    h
}

fn raw(status: u16, pairs: &[(&str, &str)], body: &str) -> RawAnswer {
    RawAnswer {
        status,
        headers: headers(pairs),
        body: body.as_bytes().to_vec(),
    }
}

fn minted(token: &str) -> Result<RawAnswer, SourceError> {
    let body = format!(r#"{{"token":"{token}","expires_at":"x","permissions":{READ_ONLY}}}"#);
    Ok(raw(201, &[], &body))
}

fn ok(body: &str) -> Result<RawAnswer, SourceError> {
    Ok(raw(200, &[], body))
}

fn ok_etag(etag: &str, body: &str) -> Result<RawAnswer, SourceError> {
    Ok(raw(200, &[("etag", etag)], body))
}

/// What one request looked like.
#[derive(Clone)]
struct Seen {
    method: Method,
    uri: String,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<String> {
        self.headers
            .get(name)
            .map(|v| v.to_str().unwrap().to_string())
    }
    fn is_mint(&self) -> bool {
        self.method == Method::POST
    }
}

#[derive(Default)]
struct Script {
    answers: Mutex<VecDeque<Result<RawAnswer, SourceError>>>,
    seen: Mutex<Vec<Seen>>,
}

#[derive(Clone)]
struct Rec(Arc<Script>);

impl Rec {
    fn new(answers: Vec<Result<RawAnswer, SourceError>>) -> Self {
        let s = Script::default();
        *s.answers.lock().unwrap() = answers.into();
        Rec(Arc::new(s))
    }
    fn seen(&self) -> Vec<Seen> {
        self.0.seen.lock().unwrap().clone()
    }
    fn mints(&self) -> usize {
        self.seen().iter().filter(|s| s.is_mint()).count()
    }
    fn gets(&self) -> usize {
        self.seen().iter().filter(|s| !s.is_mint()).count()
    }
}

impl Wire for Rec {
    fn send(
        &self,
        request: Request<Vec<u8>>,
    ) -> impl Future<Output = Result<RawAnswer, SourceError>> + Send {
        self.0.seen.lock().unwrap().push(Seen {
            method: request.method().clone(),
            uri: request.uri().to_string(),
            headers: request.headers().clone(),
            body: request.body().clone(),
        });
        let next = self.0.answers.lock().unwrap().pop_front();
        async move { next.expect("the script ran out of answers") }
    }
}

fn app() -> GitHubApp {
    GitHubApp {
        client_id: CLIENT_ID.into(),
        installation_id: 42,
        key: AppKey::from_pem(common::KEY_PKCS1).unwrap(),
    }
}

/// Everything logged by any test of this file, at TRACE. One global subscriber
/// is installed before the first test logs, so that no test races another for
/// the callsite's interest.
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

fn setup(
    answers: Vec<Result<RawAnswer, SourceError>>,
) -> (HttpsTransport<Rec>, Rec, Arc<AtomicU64>) {
    log_buffer();
    let rec = Rec::new(answers);
    let now = Arc::new(AtomicU64::new(T0));
    let clock = now.clone();
    let transport = HttpsTransport::with_wire(
        app(),
        rec.clone(),
        Arc::new(move || clock.load(Ordering::SeqCst)),
    );
    (transport, rec, now)
}

fn text(e: &SourceError) -> String {
    format!("{e} {e:?}")
}

// ---- the path ----

#[tokio::test]
async fn a_bad_path_is_refused_with_fixed_text_before_any_sign_in_or_request() {
    for path in [
        "x",
        "",
        "//other.example/x",
        "///x",
        "/a b",
        "/é",
        "/a\n",
        "/a\tb",
        "/a\0b",
        "https://api.github.com/x",
    ] {
        let (transport, rec, _) = setup(vec![]);
        let err = transport.get(path).await.unwrap_err();
        assert_eq!(
            err,
            SourceError::Refused("bad request path".into()),
            "{path:?}"
        );
        assert!(!text(&err).contains("other.example"));
        assert!(rec.seen().is_empty(), "a request was made for {path:?}");
    }
}

#[test]
fn a_path_that_could_name_another_host_is_refused_or_stays_on_the_host() {
    for path in [
        "/\\other.example/x",
        "/@other.example/x",
        "/:80/x",
        "/?@other.example",
        "/#x",
    ] {
        match url(path) {
            Err(e) => assert_eq!(e, SourceError::Refused("bad request path".into())),
            Ok(uri) => {
                assert_eq!(uri.scheme_str(), Some("https"), "{path}");
                assert_eq!(uri.host(), Some("api.github.com"), "{path}");
                assert_eq!(uri.port(), None, "{path}");
            }
        }
    }
    assert!(url("//other.example/x").is_err());
    assert!(check_path("//other.example/x").is_err());
}

#[tokio::test]
async fn a_path_that_stays_on_the_host_is_sent_there() {
    let (transport, rec, _) = setup(vec![minted(TOKEN_A), ok("[]")]);
    transport.get("/@other.example/x").await.unwrap();
    let seen = rec.seen();
    assert_eq!(seen[1].uri, "https://api.github.com/@other.example/x");
}

#[test]
fn a_good_path_is_joined_to_the_constant_base_as_plain_text() {
    let uri = url("/repos/o/r/pulls?state=open&per_page=100").unwrap();
    assert_eq!(
        uri.to_string(),
        "https://api.github.com/repos/o/r/pulls?state=open&per_page=100"
    );
    assert_eq!(url("/").unwrap().to_string(), "https://api.github.com/");
}

// ---- the requests ----

#[test]
fn the_get_has_exactly_the_agreed_headers() {
    let req = get_request(PATH, TOKEN_A, None).unwrap();
    assert_eq!(req.method(), Method::GET);
    assert_eq!(
        req.uri().to_string(),
        "https://api.github.com/installation/repositories?per_page=100"
    );
    let h = req.headers();
    assert_eq!(h["authorization"], format!("Bearer {TOKEN_A}").as_str());
    assert!(h["authorization"].is_sensitive());
    assert_eq!(h["accept"], "application/vnd.github+json");
    assert_eq!(h["x-github-api-version"], "2026-03-10");
    assert_eq!(
        h["user-agent"],
        format!("ninja-admin-hub/{}", env!("CARGO_PKG_VERSION")).as_str()
    );
    assert_eq!(
        user_agent(),
        format!("ninja-admin-hub/{}", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(h.len(), 4);
    assert!(req.body().is_empty());
    let req = get_request(PATH, TOKEN_A, Some("\"abc\"")).unwrap();
    assert_eq!(req.headers()["if-none-match"], "\"abc\"");
    assert_eq!(req.headers().len(), 5);
}

#[test]
fn a_token_that_cannot_be_a_header_is_refused_with_fixed_text() {
    let err = get_request(PATH, "bad\ntoken", None).unwrap_err();
    assert_eq!(err, SourceError::Refused("cannot build the request".into()));
}

#[test]
fn the_token_request_is_a_post_with_the_jwt_and_seven_read_permissions() {
    let req = token_request(42, "the.jwt.text").unwrap();
    assert_eq!(req.method(), Method::POST);
    assert_eq!(
        req.uri().to_string(),
        "https://api.github.com/app/installations/42/access_tokens"
    );
    let h = req.headers();
    assert_eq!(h["authorization"], "Bearer the.jwt.text");
    assert!(h["authorization"].is_sensitive());
    assert_eq!(h["content-type"], "application/json");
    assert_eq!(h["accept"], "application/vnd.github+json");
    assert_eq!(h["x-github-api-version"], "2026-03-10");
    let body: serde_json::Value = serde_json::from_slice(req.body()).unwrap();
    let permissions = body["permissions"].as_object().unwrap();
    assert_eq!(permissions.len(), 7);
    assert!(permissions.values().all(|v| v == "read"));
    assert_eq!(body.as_object().unwrap().len(), 1);
}

// ---- the installation token ----

#[tokio::test]
async fn the_token_is_made_once_and_used_for_every_request() {
    let (transport, rec, _) = setup(vec![minted(TOKEN_A), ok("[1]"), ok("[2]")]);
    transport.get(PATH).await.unwrap();
    transport.get("/repos/o/r/pulls").await.unwrap();
    assert_eq!((rec.mints(), rec.gets()), (1, 2));
    let seen = rec.seen();
    let mint = &seen[0];
    assert_eq!(
        mint.uri,
        "https://api.github.com/app/installations/42/access_tokens"
    );
    let body: serde_json::Value = serde_json::from_slice(&mint.body).unwrap();
    assert_eq!(body["permissions"].as_object().unwrap().len(), 7);
    // The sign-in carries the signed JSON Web Token, not the installation token.
    let jwt = mint.header("authorization").unwrap();
    assert_eq!(jwt.trim_start_matches("Bearer ").split('.').count(), 3);
    for get in &seen[1..] {
        assert_eq!(
            get.header("authorization").unwrap(),
            format!("Bearer {TOKEN_A}")
        );
        assert!(get.headers["authorization"].is_sensitive());
    }
}

#[tokio::test]
async fn the_token_is_made_again_at_fifty_minutes_and_not_before() {
    let (transport, rec, now) = setup(vec![
        minted(TOKEN_A),
        ok("1"),
        ok("2"),
        minted(TOKEN_B),
        ok("3"),
        ok("4"),
    ]);
    transport.get(PATH).await.unwrap();
    now.store(T0 + 2999, Ordering::SeqCst);
    transport.get(PATH).await.unwrap();
    assert_eq!(rec.mints(), 1);
    now.store(T0 + 3000, Ordering::SeqCst);
    transport.get(PATH).await.unwrap();
    assert_eq!(rec.mints(), 2);
    let seen = rec.seen();
    assert_eq!(
        seen[4].header("authorization").unwrap(),
        format!("Bearer {TOKEN_B}")
    );
    now.store(T0 + 3000 + 2999, Ordering::SeqCst);
    transport.get(PATH).await.unwrap();
    assert_eq!(rec.mints(), 2);
}

#[tokio::test]
async fn a_401_makes_one_new_token_and_retries_once() {
    let (transport, rec, _) = setup(vec![
        minted(TOKEN_A),
        Ok(raw(401, &[], "")),
        minted(TOKEN_B),
        ok("[1]"),
    ]);
    let answer = transport.get(PATH).await.unwrap();
    assert_eq!(
        (answer.status, answer.body.as_slice()),
        (200, b"[1]".as_slice())
    );
    assert_eq!((rec.mints(), rec.gets()), (2, 2));
    let seen = rec.seen();
    assert_eq!(
        seen[1].header("authorization").unwrap(),
        format!("Bearer {TOKEN_A}")
    );
    assert_eq!(
        seen[3].header("authorization").unwrap(),
        format!("Bearer {TOKEN_B}")
    );
}

#[tokio::test]
async fn a_second_401_is_handed_back_and_nothing_more_is_sent() {
    let (transport, rec, _) = setup(vec![
        minted(TOKEN_A),
        Ok(raw(401, &[], "")),
        minted(TOKEN_B),
        Ok(raw(401, &[], "")),
    ]);
    let answer = transport.get(PATH).await.unwrap();
    assert_eq!(answer.status, 401);
    assert_eq!((rec.mints(), rec.gets()), (2, 2));
}

// ---- a failed sign-in ----

#[tokio::test]
async fn sign_in_answers_map_to_errors_with_fixed_text() {
    for (status, expect) in [
        (
            403,
            SourceError::Refused("GitHub App sign-in: HTTP 403".into()),
        ),
        (
            404,
            SourceError::Refused("GitHub App sign-in: HTTP 404".into()),
        ),
        (
            422,
            SourceError::Refused("GitHub App sign-in: HTTP 422".into()),
        ),
        (
            500,
            SourceError::Unavailable("GitHub App sign-in: HTTP 500".into()),
        ),
        (
            503,
            SourceError::Unavailable("GitHub App sign-in: HTTP 503".into()),
        ),
        (
            200,
            SourceError::Refused("GitHub App sign-in: HTTP 200".into()),
        ),
    ] {
        let (transport, rec, _) = setup(vec![Ok(raw(status, &[], "body-text-from-github"))]);
        let err = transport.get(PATH).await.unwrap_err();
        assert_eq!(err, expect, "{status}");
        assert!(!text(&err).contains("body-text"), "{err}");
        assert_eq!(rec.gets(), 0);
    }
}

#[tokio::test]
async fn a_rate_limited_sign_in_is_passed_on_with_its_wait_and_not_held_back() {
    let (transport, rec, _) = setup(vec![
        Ok(raw(429, &[("retry-after", "120")], "")),
        Ok(raw(
            403,
            &[
                ("x-ratelimit-remaining", "0"),
                ("x-ratelimit-reset", &(T0 + 90).to_string()),
            ],
            "",
        )),
    ]);
    let err = transport.get(PATH).await.unwrap_err();
    assert_eq!(
        err,
        SourceError::RateLimited {
            retry_after: Some(Duration::from_secs(120))
        }
    );
    // A rate limit is not a failed sign-in to hold back: the collector pauses.
    let err = transport.get(PATH).await.unwrap_err();
    assert_eq!(
        err,
        SourceError::RateLimited {
            retry_after: Some(Duration::from_secs(90))
        }
    );
    assert_eq!(rec.mints(), 2);
}

#[tokio::test]
async fn after_a_failed_sign_in_nothing_is_sent_for_sixty_seconds() {
    let (transport, rec, now) = setup(vec![
        Ok(raw(401, &[], "")),
        Err(SourceError::Unavailable("cannot reach GitHub".into())),
        minted(TOKEN_A),
        ok("[]"),
    ]);
    let first = transport.get(PATH).await.unwrap_err();
    assert_eq!(
        first,
        SourceError::Refused("GitHub App sign-in: HTTP 401".into())
    );
    assert_eq!(rec.mints(), 1);
    for later in [1, 30, 59] {
        now.store(T0 + later, Ordering::SeqCst);
        assert_eq!(transport.get(PATH).await.unwrap_err(), first);
        assert_eq!(transport.get("/repos/o/r").await.unwrap_err(), first);
    }
    assert_eq!(rec.seen().len(), 1, "no request in the 60 seconds");
    // At 60 seconds a new sign-in is tried. It fails by a lost connection.
    now.store(T0 + 60, Ordering::SeqCst);
    let second = transport.get(PATH).await.unwrap_err();
    assert_eq!(
        second,
        SourceError::Unavailable("cannot reach GitHub".into())
    );
    assert_eq!(rec.mints(), 2);
    now.store(T0 + 119, Ordering::SeqCst);
    assert_eq!(transport.get(PATH).await.unwrap_err(), second);
    assert_eq!(rec.mints(), 2);
    now.store(T0 + 120, Ordering::SeqCst);
    transport.get(PATH).await.unwrap();
    assert_eq!((rec.mints(), rec.gets()), (3, 1));
}

#[tokio::test]
async fn a_token_answer_with_write_access_or_a_bad_token_fails_the_sign_in() {
    let write = r#"{"token":"t","permissions":{"actions":"write"}}"#;
    let bad = r#"{"token":"a b","permissions":{}}"#;
    for body in [write, bad, "not json", "{}"] {
        let (transport, rec, _) = setup(vec![Ok(raw(201, &[], body))]);
        let err = transport.get(PATH).await.unwrap_err();
        assert!(
            matches!(err, SourceError::Refused(_) | SourceError::Malformed(_)),
            "{err:?}"
        );
        assert_eq!(rec.gets(), 0);
    }
}

#[tokio::test]
async fn a_lost_connection_is_passed_on() {
    let (transport, _, _) = setup(vec![
        minted(TOKEN_A),
        Err(SourceError::Unavailable("cannot reach GitHub".into())),
    ]);
    let err = transport.get(PATH).await.unwrap_err();
    assert_eq!(err, SourceError::Unavailable("cannot reach GitHub".into()));
}

// ---- the ETag store ----

fn answer_body(a: &HttpAnswer) -> &str {
    std::str::from_utf8(&a.body).unwrap()
}

#[tokio::test]
async fn a_304_is_handed_back_as_the_remembered_200() {
    let link = r#"<https://api.github.com/x?page=2>; rel="next""#;
    let (transport, rec, _) = setup(vec![
        minted(TOKEN_A),
        Ok(raw(200, &[("etag", "\"v1\""), ("link", link)], "BODY-ONE")),
        Ok(raw(
            304,
            &[
                ("x-ratelimit-remaining", "4999"),
                ("x-ratelimit-reset", "1234"),
            ],
            "",
        )),
        Ok(raw(304, &[], "")),
    ]);
    let first = transport.get(PATH).await.unwrap();
    assert_eq!((first.status, answer_body(&first)), (200, "BODY-ONE"));
    let second = transport.get(PATH).await.unwrap();
    assert_eq!(second.status, 200);
    assert_eq!(answer_body(&second), "BODY-ONE");
    assert_eq!(second.link.as_deref(), Some(link));
    // The rate-limit headers are the 304's own.
    assert_eq!(second.ratelimit_remaining.as_deref(), Some("4999"));
    assert_eq!(second.ratelimit_reset.as_deref(), Some("1234"));
    let seen = rec.seen();
    assert_eq!(seen[1].header("if-none-match"), None);
    assert_eq!(seen[2].header("if-none-match").unwrap(), "\"v1\"");
    // Remembered still after a 304.
    assert_eq!(answer_body(&transport.get(PATH).await.unwrap()), "BODY-ONE");
    assert_eq!(rec.seen()[3].header("if-none-match").unwrap(), "\"v1\"");
}

#[tokio::test]
async fn a_new_200_replaces_the_remembered_answer() {
    let (transport, rec, _) = setup(vec![
        minted(TOKEN_A),
        ok_etag("\"v1\"", "ONE"),
        ok_etag("\"v2\"", "TWO"),
        Ok(raw(304, &[], "")),
    ]);
    transport.get(PATH).await.unwrap();
    assert_eq!(answer_body(&transport.get(PATH).await.unwrap()), "TWO");
    assert_eq!(answer_body(&transport.get(PATH).await.unwrap()), "TWO");
    assert_eq!(rec.seen()[3].header("if-none-match").unwrap(), "\"v2\"");
}

#[tokio::test]
async fn a_200_without_an_etag_makes_the_transport_forget_the_path() {
    let (transport, rec, _) = setup(vec![
        minted(TOKEN_A),
        ok_etag("\"v1\"", "ONE"),
        ok("TWO"),
        ok("THREE"),
    ]);
    transport.get(PATH).await.unwrap();
    transport.get(PATH).await.unwrap();
    transport.get(PATH).await.unwrap();
    assert_eq!(rec.seen()[3].header("if-none-match"), None);
}

#[tokio::test]
async fn only_a_200_is_remembered() {
    let (transport, rec, _) = setup(vec![
        minted(TOKEN_A),
        Ok(raw(404, &[("etag", "\"v1\"")], "")),
        Ok(raw(500, &[("etag", "\"v1\"")], "")),
    ]);
    assert_eq!(transport.get(PATH).await.unwrap().status, 404);
    assert_eq!(transport.get(PATH).await.unwrap().status, 500);
    assert_eq!(rec.seen()[2].header("if-none-match"), None);
}

#[tokio::test]
async fn a_304_with_nothing_remembered_is_malformed() {
    let (transport, _, _) = setup(vec![minted(TOKEN_A), Ok(raw(304, &[], ""))]);
    let err = transport.get(PATH).await.unwrap_err();
    assert_eq!(err, SourceError::Malformed("unexpected 304".into()));
}

#[tokio::test]
async fn a_path_not_asked_for_in_75_minutes_is_dropped() {
    let (transport, rec, now) = setup(vec![
        minted(TOKEN_A),
        ok_etag("\"v1\"", "ONE"),
        // The token is 74 minutes old by now, so it is made again.
        minted(TOKEN_B),
        Ok(raw(304, &[], "")),
        minted(TOKEN_A),
        ok("TWO"),
    ]);
    transport.get(PATH).await.unwrap();
    // Asked again within the time: kept, and the clock of the entry restarts.
    now.store(T0 + 74 * 60, Ordering::SeqCst);
    transport.get(PATH).await.unwrap();
    now.store(T0 + 74 * 60 + ETAG_TTL_SECS, Ordering::SeqCst);
    transport.get(PATH).await.unwrap();
    assert_eq!(rec.seen().last().unwrap().header("if-none-match"), None);
}

#[test]
fn the_store_drops_what_was_not_asked_for_and_keeps_what_was() {
    let mut store = EtagStore::default();
    assert!(store.is_empty());
    store.remember("/a", "\"a\"".into(), None, b"A".to_vec(), T0);
    store.remember("/b", "\"b\"".into(), Some("L".into()), b"B".to_vec(), T0);
    assert_eq!(store.len(), 2);
    assert_eq!(
        store.etag_for("/a", T0 + ETAG_TTL_SECS - 1).as_deref(),
        Some("\"a\"")
    );
    // `/b` was not asked for in 75 minutes; `/a` was.
    assert_eq!(
        store.etag_for("/a", T0 + ETAG_TTL_SECS).as_deref(),
        Some("\"a\"")
    );
    assert!(!store.contains("/b"));
    assert!(store.replay("/b").is_none());
    assert_eq!(store.replay("/a"), Some((None, b"A".to_vec())));
    store.forget("/a");
    assert!(store.is_empty());
}

#[test]
fn the_store_evicts_the_path_asked_for_longest_ago_past_its_caps() {
    let mut store = EtagStore::with_caps(3, ETAG_MAX_BYTES);
    for (i, p) in ["/a", "/b", "/c"].iter().enumerate() {
        store.remember(p, "\"e\"".into(), None, vec![0], T0 + i as u64);
    }
    // `/a` is asked for again, so `/b` is now the oldest.
    store.etag_for("/a", T0 + 10);
    store.remember("/d", "\"e\"".into(), None, vec![0], T0 + 11);
    assert_eq!(store.len(), 3);
    assert!(store.contains("/a") && store.contains("/c") && store.contains("/d"));
    assert!(!store.contains("/b"));

    let mut store = EtagStore::with_caps(100, 10);
    store.remember("/a", "\"e\"".into(), None, vec![0; 6], T0);
    store.remember("/b", "\"e\"".into(), None, vec![0; 6], T0 + 1);
    assert!(!store.contains("/a") && store.contains("/b"));
    // One body over the cap is not kept at all.
    store.remember("/big", "\"e\"".into(), None, vec![0; 11], T0 + 2);
    assert!(!store.contains("/big"));
    assert!(format!("{store:?}").contains("entries"));
}

// ---- the answer ----

#[test]
fn an_answer_keeps_the_four_headers_the_client_reads() {
    let h = headers(&[
        ("link", "<l>; rel=\"next\""),
        ("retry-after", "7"),
        ("x-ratelimit-remaining", "0"),
        ("x-ratelimit-reset", "99"),
        ("etag", "\"e\""),
        ("set-cookie", "secret=1"),
    ]);
    let a = to_http_answer(403, &h, b"body".to_vec());
    assert_eq!(a.status, 403);
    assert_eq!(a.link.as_deref(), Some("<l>; rel=\"next\""));
    assert_eq!(a.retry_after.as_deref(), Some("7"));
    assert_eq!(a.ratelimit_remaining.as_deref(), Some("0"));
    assert_eq!(a.ratelimit_reset.as_deref(), Some("99"));
    assert_eq!(a.body, b"body");
    let none = to_http_answer(200, &HeaderMap::new(), Vec::new());
    assert!(none.link.is_none() && none.retry_after.is_none());
    assert!(none.ratelimit_remaining.is_none() && none.ratelimit_reset.is_none());
    assert_eq!(format!("{a:?}"), "HttpAnswer(403, 4 bytes)");
    assert_eq!(
        format!("{:?}", raw(200, &[], "abc")),
        "RawAnswer(200, 3 bytes)"
    );
}

#[tokio::test]
async fn other_statuses_are_handed_back_unchanged() {
    let (transport, _, _) = setup(vec![
        minted(TOKEN_A),
        Ok(raw(404, &[], "none")),
        Ok(raw(403, &[("retry-after", "5")], "limit")),
    ]);
    let a = transport.get(PATH).await.unwrap();
    assert_eq!((a.status, answer_body(&a)), (404, "none"));
    let a = transport.get(PATH).await.unwrap();
    assert_eq!((a.status, a.retry_after.as_deref()), (403, Some("5")));
}

// ---- the body and the clock of the network layer ----

fn full(n: usize) -> Full<axum::body::Bytes> {
    Full::new(axum::body::Bytes::from(vec![b'x'; n]))
}

#[tokio::test]
async fn a_body_over_the_cap_is_unavailable_and_one_at_the_cap_is_read() {
    assert_eq!(read_capped(full(10), 10).await.unwrap().len(), 10);
    assert_eq!(read_capped(full(0), 10).await.unwrap().len(), 0);
    let err = read_capped(full(11), 10).await.unwrap_err();
    assert_eq!(
        err,
        SourceError::Unavailable("GitHub's answer is too large".into())
    );
}

#[tokio::test]
async fn a_body_that_fails_is_unavailable_with_fixed_text() {
    struct Broken;
    impl futures_core::Stream for Broken {
        type Item = Result<axum::body::Bytes, std::io::Error>;
        fn poll_next(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Self::Item>> {
            std::task::Poll::Ready(Some(Err(std::io::Error::other("host-secret.example"))))
        }
    }
    let err = read_capped(axum::body::Body::from_stream(Broken), 10)
        .await
        .unwrap_err();
    assert_eq!(
        err,
        SourceError::Unavailable("cannot read GitHub's answer".into())
    );
}

#[tokio::test]
async fn a_slow_answer_is_unavailable_and_a_quick_one_passes() {
    let err = with_timeout(
        Duration::from_millis(20),
        std::future::pending::<Result<(), _>>(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err,
        SourceError::Unavailable("GitHub did not answer in time".into())
    );
    let v = with_timeout(Duration::from_secs(5), async { Ok::<_, SourceError>(7) }).await;
    assert_eq!(v.unwrap(), 7);
}

// ---- nothing secret is printed ----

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

#[tokio::test]
async fn no_error_debug_output_or_log_line_holds_the_token_the_jwt_or_the_key() {
    let mut shown = String::new();
    let mut jwts = Vec::new();
    let mut note = |s: String| shown.push_str(&format!("{s}\n"));

    // Success, a 401 with a retry, a failed sign-in and a bad path.
    let (transport, rec, _) = setup(vec![
        minted(TOKEN_A),
        ok_etag("\"v1\"", "BODY-TEXT"),
        Ok(raw(304, &[], "")),
        Ok(raw(401, &[], "BODY-TEXT")),
        minted(TOKEN_B),
        Ok(raw(500, &[], "BODY-TEXT")),
    ]);
    transport.get(PATH).await.unwrap();
    transport.get(PATH).await.unwrap();
    note(format!("{:?}", transport.get(PATH).await));
    note(format!("{transport:?}"));
    note(format!("{:?}", transport.get("//other.example/x").await));
    for s in rec.seen() {
        if s.is_mint() {
            jwts.push(s.header("authorization").unwrap().replace("Bearer ", ""));
        }
    }
    let (failing, _, _) = setup(vec![Ok(raw(500, &[], "BODY-TEXT"))]);
    let err = failing.get(PATH).await.unwrap_err();
    note(format!("{err} {err:?}"));
    let app = app();
    note(format!("{app:?} {:?}", app.key));
    let pairs = [
        (GITHUB_CLIENT_ID_VAR, CLIENT_ID.to_string()),
        (GITHUB_INSTALLATION_ID_VAR, "42".to_string()),
        (GITHUB_APP_KEY_VAR, common::key_b64()),
        (READ_TOKEN_VAR, String::new()),
    ];
    let secrets =
        Secrets::from_lookup(|k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone()))
            .unwrap();
    note(format!("{secrets:?}"));
    assert!(secrets.github_app_set());

    let logged = String::from_utf8(log_buffer().lock().unwrap().clone()).unwrap();
    assert!(
        logged.contains("minted a GitHub installation token"),
        "{logged}"
    );
    assert!(!jwts.is_empty());
    let pem_line = common::KEY_PKCS1.lines().nth(3).unwrap();
    let mut secrets_to_find = vec![
        TOKEN_A.to_string(),
        TOKEN_B.to_string(),
        CLIENT_ID.to_string(),
        common::key_b64(),
        common::key_b64()[..40].to_string(),
        pem_line.to_string(),
        "BODY-TEXT".to_string(),
        "other.example".to_string(),
    ];
    secrets_to_find.extend(jwts.iter().cloned());
    secrets_to_find.extend(
        jwts.iter()
            .map(|j| j.split('.').nth(2).unwrap().to_string()),
    );
    for what in [&shown, &logged] {
        for secret in &secrets_to_find {
            assert!(
                !what.contains(secret.as_str()),
                "a secret reached the output"
            );
        }
    }
}
