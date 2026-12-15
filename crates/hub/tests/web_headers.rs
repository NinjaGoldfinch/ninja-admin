mod common;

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
    let mut checked = 0;
    for path in web::files() {
        let content_type = web::content_type(&path);
        if content_type.starts_with("text/html") {
            continue;
        }
        let (resp, body) = call(public("hdr-asset"), Method::GET, &format!("/{path}")).await;
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
        assert!(!body.is_empty(), "{path}");
        let cache = if path.starts_with("assets/") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        assert_eq!(
            headers(&resp),
            expected(&[
                ("content-type", content_type),
                ("x-content-type-options", "nosniff"),
                ("cache-control", cache),
                ("referrer-policy", "no-referrer"),
            ]),
            "{path}"
        );
        checked += 1;
    }
    assert!(checked > 0, "no non-HTML file in web/dist");
}

// The UI must run under the policy. A static scan of what the hub embeds. Each
// rule is a plain function over (file name, text) that returns what it found.

type Rule = fn(&str, &str) -> Vec<String>;

fn text(bytes: Vec<u8>, path: &str) -> String {
    String::from_utf8(bytes).unwrap_or_else(|_| panic!("{path} is not UTF-8"))
}

fn snippet(src: &str, at: usize) -> String {
    let mut from = at.saturating_sub(20);
    while !src.is_char_boundary(from) {
        from -= 1;
    }
    let mut to = (at + 40).min(src.len());
    while !src.is_char_boundary(to) {
        to += 1;
    }
    src[from..to].to_string()
}

/// Every position where `needle` starts in `src`.
fn find_all(src: &str, needle: &str) -> Vec<usize> {
    src.match_indices(needle).map(|(i, _)| i).collect()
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

fn inline_scripts(name: &str, text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut rest = lower.as_str();
    while let Some(i) = rest.find("<script") {
        rest = &rest[i..];
        let Some(tag_end) = rest.find('>') else {
            out.push(format!("{name}: unterminated <script"));
            break;
        };
        let tag = &rest[..tag_end];
        if !tag.contains(" src=\"/assets/") {
            out.push(format!("{name}: inline script: {tag}"));
        }
        let Some(close) = rest.find("</script>") else {
            out.push(format!("{name}: unterminated <script>"));
            break;
        };
        if close < tag_end || !rest[tag_end + 1..close].trim().is_empty() {
            out.push(format!(
                "{name}: script with a body: {}",
                &rest[..close.max(tag_end)]
            ));
        }
        rest = &rest[close..];
    }
    out
}

fn style_markup_html(name: &str, text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    ["<style", " style="]
        .iter()
        .flat_map(|n| find_all(&lower, n).into_iter().map(move |i| (n, i)))
        .map(|(n, i)| format!("{name}: contains {n} near {}", snippet(&lower, i)))
        .collect()
}

fn javascript_urls(name: &str, text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    find_all(&lower, "javascript:")
        .into_iter()
        .map(|i| format!("{name}: javascript: near {}", snippet(&lower, i)))
        .collect()
}

/// Every ` on<letters>=`, an event-handler attribute.
fn event_handlers(name: &str, text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    let mut out = Vec::new();
    for i in find_all(&lower, " on") {
        let rest = &lower[i + 3..];
        let letters = rest.chars().take_while(|c| c.is_ascii_alphabetic()).count();
        if letters > 0 && rest[letters..].starts_with('=') {
            out.push(format!(
                "{name}: event-handler attribute: {}",
                &lower[i..i + 3 + letters + 1]
            ));
        }
    }
    out
}

fn foreign_urls(name: &str, text: &str) -> Vec<String> {
    urls(text)
        .into_iter()
        .filter(|u| !u.starts_with("/assets/") || u.starts_with("//"))
        .map(|u| format!("{name}: not a same-origin asset path: {u}"))
        .collect()
}

fn markup_in_js(name: &str, text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for needle in [" style=\"", " style='", "<style", "<script", "javascript:"] {
        for i in find_all(text, needle) {
            out.push(format!(
                "{name}: contains {needle} near {}",
                snippet(text, i)
            ));
        }
    }
    out
}

/// `eval(` and `Function(` unless the byte before is a letter, a digit, `_` or `$`.
fn eval_calls(name: &str, text: &str) -> Vec<String> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    for needle in ["eval(", "Function("] {
        for at in find_all(text, needle) {
            let word = at > 0
                && (b[at - 1].is_ascii_alphanumeric() || b[at - 1] == b'_' || b[at - 1] == b'$');
            if !word {
                out.push(format!(
                    "{name}: contains {needle} near {}",
                    snippet(text, at)
                ));
            }
        }
    }
    out
}

fn css_urls(name: &str, text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("url(") {
        rest = &rest[i + 4..];
        let end = rest.find(')').unwrap_or(rest.len());
        let u = rest[..end].trim().trim_matches(|c| c == '"' || c == '\'');
        let lu = u.to_ascii_lowercase();
        if lu.starts_with("data:")
            || lu.starts_with("http:")
            || lu.starts_with("https:")
            || lu.starts_with("//")
        {
            out.push(format!("{name}: url({u}) leaves the origin"));
        }
    }
    out
}

fn css_imports(name: &str, text: &str) -> Vec<String> {
    find_all(&text.to_ascii_lowercase(), "@import")
        .into_iter()
        .map(|i| format!("{name}: contains @import near {}", snippet(text, i)))
        .collect()
}

const RULES: &[(&str, Rule)] = &[
    (".html", inline_scripts),
    (".html", style_markup_html),
    (".html", javascript_urls),
    (".html", event_handlers),
    (".html", foreign_urls),
    (".js", markup_in_js),
    (".js", eval_calls),
    (".css", css_urls),
    (".css", css_imports),
];

fn scan(name: &str, text: &str) -> Vec<String> {
    RULES
        .iter()
        .filter(|(ext, _)| name.ends_with(ext))
        .flat_map(|(_, rule)| rule(name, text))
        .collect()
}

#[tokio::test]
async fn the_built_ui_needs_nothing_the_policy_forbids() {
    let mut found = Vec::new();
    let mut counts = [0usize; 3];
    for path in web::files() {
        let Some(kind) = [".html", ".js", ".css"]
            .iter()
            .position(|e| path.ends_with(e))
        else {
            continue;
        };
        let (resp, body) = call(public("hdr-scan"), Method::GET, &format!("/{path}")).await;
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
        counts[kind] += 1;
        found.extend(scan(&path, &text(body, &path)));
    }
    for f in &found {
        println!("{f}");
    }
    assert!(
        found.is_empty(),
        "the policy scan found:\n{}",
        found.join("\n")
    );
    assert!(counts[0] >= 1, "no .html in web/dist");
    assert!(counts[1] >= 1, "no .js in web/dist");
    assert!(counts[2] >= 1, "no .css in web/dist");
}

#[test]
fn the_rules_report_bad_samples() {
    let page = [
        "<script>x</script>",
        "<script src=\"https://example.com/a.js\">",
        "<div style=\"color:red\">",
        "<a onclick=\"x()\">",
        "<style>",
    ];
    for s in page {
        assert!(!scan("index.html", s).is_empty(), "index.html: {s}");
    }
    let js = [
        "<script>x</script>",
        "<script src=\"https://example.com/a.js\">",
        "<div style=\"color:red\">",
        "<a onclick=\"x()\">",
        "<style>",
        "eval(x)",
        "window.eval(x)",
        "globalThis.eval(x)",
        "new Function(\"x\")",
        "a=\"<p style='x'>\"",
        "href=\"javascript:x()\"",
    ];
    for s in js {
        // An onclick attribute alone is not a JS rule: it is covered by the
        // HTML scan, and Svelte sets handlers through the DOM.
        if s.contains("onclick") {
            continue;
        }
        assert!(!scan("assets/a.js", s).is_empty(), "assets/a.js: {s}");
    }
    let css = [
        "url(data:font/woff2;base64,AAAA)",
        "url(//example.com/a.woff2)",
        "@import \"x.css\"",
    ];
    for s in css {
        assert!(!scan("assets/a.css", s).is_empty(), "assets/a.css: {s}");
    }
}

#[test]
fn the_rules_allow_good_samples() {
    for s in [
        "retrieval(x)",
        "e.style.setProperty(\"a\",\"b\")",
        "e.style.cssText=\"a:b\"",
    ] {
        assert_eq!(scan("assets/a.js", s), Vec::<String>::new(), "{s}");
    }
}
