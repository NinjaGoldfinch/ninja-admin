mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use contract::server::{Scope, Tokens, sha256_hex};
use contract::{CONTRACT_VERSION, Manifest, State, Status};
use hub::build_info::COMMIT;
use hub::db::Db;
use hub::routes::{admin_router, public_router};
use tower::ServiceExt;

const TOKEN: &str = "read-token-placeholder";

fn db(name: &str) -> Db {
    let dir = common::test_dir(name);
    Db::open(&dir.join("hub.sqlite3")).unwrap()
}

fn tokens() -> Tokens {
    Tokens::new()
        .with_sha256_hex(&sha256_hex(TOKEN), Scope::Read)
        .unwrap()
}

async fn get(router: Router, path: &str, token: Option<&str>) -> (StatusCode, Vec<u8>) {
    let mut req = Request::builder().uri(path);
    if let Some(t) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let resp = router
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, bytes.to_vec())
}

#[tokio::test]
async fn healthz_answers_ok() {
    let (s, b) = get(public_router(db("routes_healthz")), "/healthz", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b, b"ok");
}

#[tokio::test]
async fn readyz_reports_version_and_commit() {
    let (s, b) = get(public_router(db("routes_readyz")), "/readyz", None).await;
    assert_eq!(s, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(v["ready"], true);
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(v["commit"], COMMIT);
    assert_eq!(v["schema"], hub::db::MIGRATIONS.len());
}

#[tokio::test]
async fn admin_manifest_and_status_parse_as_contract_types() {
    let d = db("routes_admin");
    let (s, b) = get(
        admin_router(d.clone(), tokens()),
        "/admin/v1/manifest",
        Some(TOKEN),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let m: Manifest = serde_json::from_slice(&b).unwrap();
    assert_eq!(m.service, "ninja-admin-hub");
    assert_eq!(m.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(m.contract, CONTRACT_VERSION);
    assert_eq!(m.contract, "1");
    let (s, b) = get(admin_router(d, tokens()), "/admin/v1/status", Some(TOKEN)).await;
    assert_eq!(s, StatusCode::OK);
    let st: Status = serde_json::from_slice(&b).unwrap();
    assert_eq!(st.state, State::Ok);
    assert_eq!(st.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(st.checks[0].id, "database");
}

#[tokio::test]
async fn admin_routes_refuse_a_missing_or_wrong_token() {
    let d = db("routes_admin_401");
    for path in ["/admin/v1/manifest", "/admin/v1/status"] {
        let (s, _) = get(admin_router(d.clone(), tokens()), path, None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let (s, _) = get(admin_router(d.clone(), tokens()), path, Some("wrong")).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let (s, _) = get(admin_router(d.clone(), Tokens::new()), path, Some(TOKEN)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn public_router_does_not_serve_admin_routes() {
    let d = db("routes_public_404");
    for path in ["/admin/v1/manifest", "/admin/v1/status", "/status"] {
        let (s, _) = get(public_router(d.clone()), path, Some(TOKEN)).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{path}");
    }
}
