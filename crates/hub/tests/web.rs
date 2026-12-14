mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, Response, StatusCode, header};
use contract::server::Tokens;
use hub::db::Db;
use hub::routes::{admin_router, public_router};
use hub::web;
use tower::ServiceExt;

fn public(name: &str) -> Router {
    let dir = common::test_dir(name);
    public_router(Db::open(&dir.join("hub.sqlite3")).unwrap())
}

async fn get(router: Router, path: &str) -> (Response<Body>, Vec<u8>) {
    let resp = router
        .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (parts, body) = resp.into_parts();
    let bytes = axum::body::to_bytes(body, 1 << 24).await.unwrap().to_vec();
    (Response::from_parts(parts, Body::empty()), bytes)
}

fn content_type(resp: &Response<Body>) -> &str {
    resp.headers()
        .get(header::CONTENT_TYPE)
        .map(|v| v.to_str().unwrap())
        .unwrap_or("")
}

#[test]
fn the_ui_is_built_and_embedded() {
    assert!(
        web::is_built(),
        "web/dist/index.html was missing when the hub was built: run `just build-web`, then build again"
    );
}

#[tokio::test]
async fn root_serves_the_index() {
    let (resp, body) = get(public("web-root"), "/").await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(content_type(&resp).starts_with("text/html"));
    assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-cache");
    assert_eq!(resp.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    let html = String::from_utf8(body).unwrap();
    assert!(html.contains(r#"<div id="app">"#), "{html}");
    assert!(html.contains("/assets/"), "{html}");
}

fn referenced_assets(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    for attr in ["src=\"", "href=\""] {
        for part in html.split(attr).skip(1) {
            let value = part.split('"').next().unwrap();
            if let Some(path) = value.strip_prefix("/assets/") {
                out.push(format!("assets/{path}"));
            }
        }
    }
    out
}

#[tokio::test]
async fn every_embedded_and_referenced_file_is_served() {
    let (_, index) = get(public("web-assets"), "/").await;
    let html = String::from_utf8(index).unwrap();
    let mut paths = referenced_assets(&html);
    assert!(!paths.is_empty(), "index.html references no asset");
    paths.extend(web::files());
    paths.sort();
    paths.dedup();
    for ext in ["js", "css", "woff2"] {
        assert!(
            paths.iter().any(|p| p.ends_with(&format!(".{ext}"))),
            "no .{ext} file is embedded"
        );
    }
    for path in &paths {
        let (resp, body) = get(public("web-assets"), &format!("/{path}")).await;
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
        assert_eq!(content_type(&resp), web::content_type(path), "{path}");
        assert!(!body.is_empty(), "{path}");
        assert_eq!(resp.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        if path.starts_with("assets/") {
            assert_eq!(
                resp.headers()[header::CACHE_CONTROL],
                "public, max-age=31536000, immutable",
                "{path}"
            );
        }
    }
}

#[tokio::test]
async fn unknown_paths_are_404_with_no_index_fallback() {
    for path in [
        "/repositories",
        "/status",
        "/admin/v1/manifest",
        "/admin/v1/status",
        "/assets/missing.js",
        "/nope/",
    ] {
        let (resp, body) = get(public("web-404"), path).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path}");
        assert!(!content_type(&resp).starts_with("text/html"), "{path}");
        assert!(!String::from_utf8_lossy(&body).contains("<div id=\"app\">"));
    }
}

#[tokio::test]
async fn health_routes_still_answer() {
    let (resp, body) = get(public("web-health"), "/healthz").await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body, b"ok");
    let (resp, body) = get(public("web-ready"), "/readyz").await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["ready"], true);
    assert_eq!(json["version"], hub::build_info::VERSION);
}

#[tokio::test]
async fn the_admin_router_does_not_serve_the_ui() {
    let dir = common::test_dir("web-admin");
    let db = Db::open(&dir.join("hub.sqlite3")).unwrap();
    let router = admin_router(db, Tokens::new());
    for path in ["/", "/assets/index.js"] {
        let (resp, body) = get(router.clone(), path).await;
        assert!(
            matches!(
                resp.status(),
                StatusCode::NOT_FOUND | StatusCode::UNAUTHORIZED
            ),
            "{path}: {}",
            resp.status()
        );
        assert!(!String::from_utf8_lossy(&body).contains("<div id=\"app\">"));
    }
}

async fn send(router: Router, method: &str, path: &str) -> (StatusCode, Vec<u8>) {
    let resp = router
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 24)
        .await
        .unwrap()
        .to_vec();
    (status, bytes)
}

#[tokio::test]
async fn other_methods_on_unknown_paths_are_404() {
    for method in ["POST", "DELETE", "PUT"] {
        for path in [
            "/nope",
            "/repositories",
            "/assets/missing.js",
            "/admin/v1/manifest",
            "/admin/v1/status",
        ] {
            let (status, body) = send(public("web-method-404"), method, path).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}");
            assert!(!String::from_utf8_lossy(&body).contains("<div id=\"app\">"));
        }
    }
}

#[tokio::test]
async fn known_routes_keep_their_answers_for_other_methods() {
    for path in ["/", "/healthz"] {
        let (status, _) = send(public("web-method-405"), "POST", path).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "POST {path}");
    }
    for path in ["/healthz", "/readyz", "/"] {
        let (status, _) = send(public("web-method-get"), "GET", path).await;
        assert_eq!(status, StatusCode::OK, "GET {path}");
    }
}
