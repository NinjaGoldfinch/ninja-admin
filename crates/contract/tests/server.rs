#![cfg(feature = "server")]

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, Response, StatusCode, header};
use axum::routing::post;
use contract::server::{AdminSource, Scope, TokenError, Tokens, require, router, sha256_hex};
use contract::{
    ADMIN_PREFIX, Check, ErrorBody, FORBIDDEN, Manifest, State, Status, UNAUTHENTICATED,
};
use tower::ServiceExt;

const READ: &str = "read-token-placeholder";
const ACT: &str = "act-token-placeholder";

struct Source;

impl AdminSource for Source {
    fn manifest(&self) -> Manifest {
        Manifest {
            contract: "1".into(),
            service: "test".into(),
            version: "v0".into(),
            commit: "<sha>".into(),
            built_at: "2026-12-01T00:00:00Z".into(),
            capabilities: vec![contract::Capability::Status],
            metrics: vec![],
            actions: vec![],
        }
    }

    fn status(&self) -> Status {
        Status {
            state: State::Ok,
            version: "v0".into(),
            started_at: "2026-12-01T00:00:00Z".into(),
            checks: vec![Check {
                id: "db".into(),
                state: State::Ok,
                detail: String::new(),
            }],
        }
    }
}

fn tokens() -> Tokens {
    Tokens::new()
        .with_sha256_hex(&sha256_hex(READ), Scope::Read)
        .unwrap()
        .with_sha256_hex(&sha256_hex(ACT), Scope::Act)
        .unwrap()
}

fn app() -> Router {
    router(Arc::new(Source), tokens())
}

fn act_app(tokens: Tokens) -> Router {
    require(
        Router::new().route(&format!("{ADMIN_PREFIX}/act"), post(|| async { "done" })),
        Scope::Act,
        Arc::new(tokens),
    )
}

async fn send(app: Router, method: &str, path: &str, auth: &[&str]) -> Response<Body> {
    let mut req = Request::builder().method(method).uri(path);
    for value in auth {
        req = req.header(header::AUTHORIZATION, *value);
    }
    app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap()
}

async fn body(res: Response<Body>) -> Vec<u8> {
    to_bytes(res.into_body(), 1 << 20).await.unwrap().to_vec()
}

#[tokio::test]
async fn read_and_act_tokens_get_manifest_and_status() {
    for token in [READ, ACT] {
        let bearer = format!("Bearer {token}");
        let res = send(app(), "GET", "/admin/v1/manifest", &[&bearer]).await;
        assert_eq!(res.status(), StatusCode::OK);
        let got: Manifest = serde_json::from_slice(&body(res).await).unwrap();
        assert_eq!(got, Source.manifest());

        let res = send(app(), "GET", "/admin/v1/status", &[&bearer]).await;
        assert_eq!(res.status(), StatusCode::OK);
        let got: Status = serde_json::from_slice(&body(res).await).unwrap();
        assert_eq!(got, Source.status());
    }
}

#[tokio::test]
async fn lower_case_scheme_works() {
    let bearer = format!("bearer {READ}");
    let res = send(app(), "GET", "/admin/v1/status", &[&bearer]).await;
    assert_eq!(res.status(), StatusCode::OK);
}

async fn unauthenticated_body(auth: &[&str]) -> Vec<u8> {
    let res = send(app(), "GET", "/admin/v1/manifest", auth).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{auth:?}");
    assert_eq!(res.headers()[header::WWW_AUTHENTICATE], "Bearer");
    body(res).await
}

#[tokio::test]
async fn every_unauthenticated_case_gets_the_same_answer() {
    let none = unauthenticated_body(&[]).await;
    let parsed: ErrorBody = serde_json::from_slice(&none).unwrap();
    assert_eq!(parsed.error.code, UNAUTHENTICATED);

    let good = format!("Bearer {READ}");
    let unknown = "Bearer unknown-token-placeholder";
    let cases: Vec<Vec<&str>> = vec![
        vec!["Basic dXNlcjpwYXNz"],
        vec![&good, &good],
        vec!["Bearer "],
        vec!["Bearer"],
        vec![unknown],
    ];
    for case in cases {
        assert_eq!(unauthenticated_body(&case).await, none, "{case:?}");
    }

    // A value that is not valid text.
    let req = Request::builder()
        .uri("/admin/v1/manifest")
        .header(
            header::AUTHORIZATION,
            header::HeaderValue::from_bytes(b"Bearer \xff\xfe").unwrap(),
        )
        .body(Body::empty())
        .unwrap();
    let res = app().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(res.headers()[header::WWW_AUTHENTICATE], "Bearer");
    assert_eq!(body(res).await, none);
}

#[tokio::test]
async fn the_answer_does_not_echo_the_token() {
    let none = unauthenticated_body(&["Bearer unknown-token-placeholder"]).await;
    let text = String::from_utf8(none).unwrap();
    assert!(!text.contains("unknown-token-placeholder"));
}

#[tokio::test]
async fn empty_tokens_refuse_every_request() {
    let app = router(Arc::new(Source), Tokens::new());
    let bearer = format!("Bearer {READ}");
    let res = send(app, "GET", "/admin/v1/manifest", &[&bearer]).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_token_is_not_read_from_the_query_string() {
    let path = format!("/admin/v1/manifest?token={READ}&access_token={READ}");
    let res = send(app(), "GET", &path, &[]).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn read_token_is_forbidden_on_an_act_route() {
    let bearer = format!("Bearer {READ}");
    let res = send(act_app(tokens()), "POST", "/admin/v1/act", &[&bearer]).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    let parsed: ErrorBody = serde_json::from_slice(&body(res).await).unwrap();
    assert_eq!(parsed.error.code, FORBIDDEN);
}

#[tokio::test]
async fn act_token_may_use_an_act_route() {
    let bearer = format!("Bearer {ACT}");
    let res = send(act_app(tokens()), "POST", "/admin/v1/act", &[&bearer]).await;
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn act_route_without_a_token_is_unauthenticated() {
    let res = send(act_app(tokens()), "POST", "/admin/v1/act", &[]).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[test]
fn with_sha256_hex_refuses_bad_values() {
    let good = sha256_hex(READ);
    assert_eq!(
        Tokens::new()
            .with_sha256_hex(&good[..63], Scope::Read)
            .unwrap_err(),
        TokenError::NotSha256Hex
    );
    let non_hex = "z".repeat(64);
    assert_eq!(
        Tokens::new()
            .with_sha256_hex(&non_hex, Scope::Read)
            .unwrap_err(),
        TokenError::NotSha256Hex
    );
    assert_eq!(
        Tokens::new()
            .with_sha256_hex(&sha256_hex(""), Scope::Read)
            .unwrap_err(),
        TokenError::EmptyToken
    );
    let once = Tokens::new().with_sha256_hex(&good, Scope::Read).unwrap();
    assert_eq!(
        once.with_sha256_hex(&good, Scope::Act).unwrap_err(),
        TokenError::Duplicate
    );
}

#[test]
fn sha256_hex_is_lowercase_sha256() {
    assert_eq!(
        sha256_hex("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn debug_holds_neither_token_nor_digest() {
    let text = format!("{:?}", tokens());
    assert!(!text.contains(READ));
    assert!(!text.contains(ACT));
    assert!(!text.contains(&sha256_hex(READ)));
    assert!(!text.contains(&sha256_hex(ACT)));
    assert!(text.contains("count: 2"), "{text}");
}

#[tokio::test]
async fn with_sha256_hex_accepts_upper_case() {
    let upper = sha256_hex(READ).to_uppercase();
    let tokens = Tokens::new().with_sha256_hex(&upper, Scope::Read).unwrap();
    let app = router(Arc::new(Source), tokens);
    let bearer = format!("Bearer {READ}");
    let res = send(app.clone(), "GET", "/admin/v1/manifest", &[&bearer]).await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = send(app, "GET", "/admin/v1/manifest", &["Bearer wrong"]).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    let again = Tokens::new()
        .with_sha256_hex(&upper, Scope::Read)
        .unwrap()
        .with_sha256_hex(&sha256_hex(READ), Scope::Read);
    assert!(matches!(again, Err(TokenError::Duplicate)));
}
