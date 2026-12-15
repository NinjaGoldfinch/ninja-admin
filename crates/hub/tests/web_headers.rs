mod common;

use std::collections::BTreeSet;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode};
use hub::db::Db;
use hub::routes::public_router;
use hub::web;
use tower::ServiceExt;

const POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; font-src 'self'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

fn public(name: &str) -> Router {
    let dir = common::test_dir(name);
    public_router(Db::open(&dir.join("hub.sqlite3")).unwrap())
}

async fn call(router: Router, method: Method, path: &str) -> (Response<Body>, Vec<u8>) {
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
    let (parts, body) = resp.into_parts();
    let bytes = axum::body::to_bytes(body, 1 << 24).await.unwrap().to_vec();
    (Response::from_parts(parts, Body::empty()), bytes)
}

/// The header names and values, lower-case, without content-length.
fn headers(resp: &Response<Body>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = resp
        .headers()
        .iter()
        .filter(|(k, _)| k.as_str() != "content-length")
        .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap().to_string()))
        .collect();
    out.sort();
    out
}

fn expected(list: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = list
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    out.sort();
    out
}

fn page_headers() -> Vec<(String, String)> {
    expected(&[
        ("content-type", "text/html; charset=utf-8"),
        ("cache-control", "no-cache"),
        ("x-content-type-options", "nosniff"),
        ("content-security-policy", POLICY),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "no-referrer"),
    ])
}

fn not_found_headers() -> Vec<(String, String)> {
    expected(&[
        ("x-content-type-options", "nosniff"),
        ("content-security-policy", POLICY),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "no-referrer"),
    ])
}

#[tokio::test]
async fn page_paths_carry_the_policy() {
    for path in ["/", "/index.html"] {
        let (resp, body) = call(public("hdr-page"), Method::GET, path).await;
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
        assert_eq!(headers(&resp), page_headers(), "{path}");
        assert!(!body.is_empty(), "{path}");
    }
}

#[tokio::test]
async fn head_carries_the_same_headers() {
    let (resp, _) = call(public("hdr-head"), Method::HEAD, "/").await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(headers(&resp), page_headers());
}

#[tokio::test]
async fn unknown_paths_are_404_with_the_page_headers() {
    for path in ["/repositories", "/nope/", "/assets/missing.js"] {
        let (resp, body) = call(public("hdr-404"), Method::GET, path).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path}");
        assert_eq!(headers(&resp), not_found_headers(), "{path}");
        assert!(body.is_empty(), "{path}");
    }
}

#[tokio::test]
async fn assets_keep_their_headers_and_get_a_referrer_policy() {
    let files = web::files();
    for ext in [".js", ".css", ".woff2"] {
        let path = files
            .iter()
            .find(|f| f.starts_with("assets/") && f.ends_with(ext))
            .unwrap_or_else(|| panic!("no {ext} asset in web/dist"));
        let (resp, body) = call(public("hdr-asset"), Method::GET, &format!("/{path}")).await;
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
        assert!(!body.is_empty(), "{path}");
        assert_eq!(
            headers(&resp),
            expected(&[
                ("content-type", web::content_type(path)),
                ("x-content-type-options", "nosniff"),
                ("cache-control", "public, max-age=31536000, immutable"),
                ("referrer-policy", "no-referrer"),
            ]),
            "{path}"
        );
    }
}

// The UI must run under the policy. A static scan of what the hub embeds.

fn text(bytes: Vec<u8>, path: &str) -> String {
    String::from_utf8(bytes).unwrap_or_else(|_| panic!("{path} is not UTF-8"))
}

/// Every `name="value"` for the attribute names `src` and `href`.
fn urls(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    for attr in [" src=\"", " href=\""] {
        let mut rest = html;
        while let Some(i) = rest.find(attr) {
            rest = &rest[i + attr.len()..];
            let end = rest.find('"').unwrap_or(rest.len());
            out.push(rest[..end].to_string());
        }
    }
    out
}

/// Whether the text has ` on<letters>=`, an event-handler attribute.
fn has_event_handler(html: &str) -> Option<String> {
    let b = html.as_bytes();
    for i in 0..b.len() {
        if b[i] == b' ' && html[i + 1..].starts_with("on") {
            let rest = &html[i + 3..];
            let letters = rest.chars().take_while(|c| c.is_ascii_alphabetic()).count();
            if letters > 0 && rest[letters..].starts_with('=') {
                return Some(html[i..i + 3 + letters + 1].to_string());
            }
        }
    }
    None
}

#[tokio::test]
async fn the_built_ui_needs_nothing_the_policy_forbids() {
    let router = || public("hdr-scan");
    let (_, body) = call(router(), Method::GET, "/").await;
    let html = text(body, "index.html");
    let lower = html.to_ascii_lowercase();

    let mut rest = lower.as_str();
    while let Some(i) = rest.find("<script") {
        rest = &rest[i..];
        let tag_end = rest.find('>').expect("unterminated <script");
        let tag = &rest[..tag_end];
        assert!(tag.contains(" src=\"/assets/"), "inline script: {tag}");
        let close = rest.find("</script>").expect("unterminated <script>");
        assert!(
            rest[tag_end + 1..close].trim().is_empty(),
            "index.html: script with a body: {}",
            &rest[..close]
        );
        rest = &rest[close..];
    }
    assert!(
        !lower.contains("<style"),
        "index.html has a <style> element"
    );
    assert!(
        !lower.contains(" style="),
        "index.html has a style attribute"
    );
    assert!(!lower.contains("javascript:"), "index.html has javascript:");
    if let Some(h) = has_event_handler(&lower) {
        panic!("index.html has an event-handler attribute: {h}");
    }
    for u in urls(&html) {
        assert!(
            u.starts_with("/assets/") && !u.starts_with("//"),
            "index.html: not a same-origin asset path: {u}"
        );
    }

    let files = web::files();
    let mut seen = BTreeSet::new();
    for path in files
        .iter()
        .filter(|f| f.ends_with(".css") || f.ends_with(".js"))
    {
        let (_, body) = call(router(), Method::GET, &format!("/{path}")).await;
        let src = text(body, path);
        seen.insert(path.clone());
        if path.ends_with(".css") {
            let mut rest = src.as_str();
            while let Some(i) = rest.find("url(") {
                rest = &rest[i + 4..];
                let end = rest.find(')').unwrap_or(rest.len());
                let u = rest[..end].trim().trim_matches(|c| c == '"' || c == '\'');
                let lu = u.to_ascii_lowercase();
                assert!(
                    !lu.starts_with("data:")
                        && !lu.starts_with("http:")
                        && !lu.starts_with("https:")
                        && !lu.starts_with("//"),
                    "{path}: url({u}) leaves the origin"
                );
            }
        } else {
            for bad in ["new Function(", "new Function ("] {
                assert!(!src.contains(bad), "{path}: contains {bad}");
            }
            let b = src.as_bytes();
            let mut from = 0;
            while let Some(i) = src[from..].find("eval(") {
                let at = from + i;
                let word = at == 0
                    || !(b[at - 1].is_ascii_alphanumeric()
                        || b[at - 1] == b'_'
                        || b[at - 1] == b'$'
                        || b[at - 1] == b'.');
                assert!(
                    !word,
                    "{path}: contains eval( near {}",
                    &src[at.saturating_sub(20)..at + 20]
                );
                from = at + 5;
            }
        }
    }
    assert!(!seen.is_empty(), "no .js or .css in web/dist");
}
