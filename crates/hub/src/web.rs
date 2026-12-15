//! The embedded web UI, served on the main listener only. Routes are hash
//! routes in the browser, so there is no `index.html` fallback: an unknown
//! path is a plain 404. Every file carries `nosniff` and a Referrer-Policy.
//! HTML (and the 404, in case a path ever falls back to the page) also carries
//! the Content-Security-Policy and `X-Frame-Options`.

use axum::Router;
use axum::extract::Path;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use include_dir::{Dir, include_dir};

/// The policy for the UI's HTML. Each part:
/// - `default-src 'self'`: anything not listed comes from the hub's origin only.
/// - `script-src 'self'`: no inline script and no eval.
/// - `style-src 'self'`: no inline style.
/// - `img-src`, `font-src`, `connect-src 'self'`: images, fonts, fetch and
///   EventSource only from the hub.
/// - `object-src 'none'`: no plugins.
/// - `base-uri 'none'`: no `<base>` rewrite of relative URLs.
/// - `form-action 'none'`: no form posts anywhere.
/// - `frame-ancestors 'none'`: nothing may frame the page.
pub const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; font-src 'self'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

/// Sent with every embedded file: no Referer leaves the UI.
pub const REFERRER_POLICY: &str = "no-referrer";

/// Sent with the UI's HTML, for browsers that ignore `frame-ancestors`.
pub const X_FRAME_OPTIONS: &str = "DENY";

static DIST: Dir = include_dir!("$NINJA_ADMIN_HUB_WEB_DIR");

/// Whether the UI was built before the hub was.
pub fn is_built() -> bool {
    DIST.get_file("index.html").is_some()
}

/// Every embedded file path, relative to `web/dist`.
pub fn files() -> Vec<String> {
    fn walk(dir: &Dir<'_>, out: &mut Vec<String>) {
        for file in dir.files() {
            out.push(file.path().to_string_lossy().replace('\\', "/"));
        }
        for sub in dir.dirs() {
            walk(sub, out);
        }
    }
    let mut out = Vec::new();
    walk(&DIST, &mut out);
    out.sort();
    out
}

/// The Content-Type of an embedded file, by extension.
pub fn content_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, ext)| ext) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("json") => "application/json",
        _ => "application/octet-stream",
    }
}

fn page_headers(res: &mut Response) {
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CONTENT_SECURITY_POLICY),
    );
    h.insert(
        header::X_FRAME_OPTIONS,
        HeaderValue::from_static(X_FRAME_OPTIONS),
    );
}

fn common_headers(res: &mut Response) {
    let h = res.headers_mut();
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static(REFERRER_POLICY),
    );
}

/// A 404 with no body and no Content-Type, with the page's headers.
fn not_found() -> Response {
    let mut res = StatusCode::NOT_FOUND.into_response();
    common_headers(&mut res);
    page_headers(&mut res);
    res
}

fn serve(path: &str) -> Response {
    let Some(file) = DIST.get_file(path) else {
        return not_found();
    };
    let cache = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let ct = content_type(path);
    let mut res = (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(ct)),
            (header::CACHE_CONTROL, HeaderValue::from_static(cache)),
        ],
        file.contents(),
    )
        .into_response();
    common_headers(&mut res);
    if ct.starts_with("text/html") {
        page_headers(&mut res);
    }
    res
}

async fn index() -> Response {
    serve("index.html")
}

async fn asset(Path(path): Path<String>) -> Response {
    serve(&path)
}

async fn fallback() -> Response {
    not_found()
}

/// `/` and every embedded file. Nothing else: no fallback to `index.html`. A
/// non-GET method on an unknown path is a 404 too.
pub fn router<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new()
        .route("/", get(index))
        .route("/{*path}", get(asset).fallback(fallback))
}

#[cfg(test)]
mod tests {
    use super::{CONTENT_SECURITY_POLICY, content_type};

    #[test]
    fn content_types_follow_the_extension() {
        assert_eq!(content_type("index.html"), "text/html; charset=utf-8");
        assert_eq!(
            content_type("assets/a.js"),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(content_type("assets/a.css"), "text/css; charset=utf-8");
        assert_eq!(content_type("assets/a.woff2"), "font/woff2");
        assert_eq!(content_type("assets/a.woff"), "font/woff");
        assert_eq!(content_type("a.svg"), "image/svg+xml");
        assert_eq!(content_type("a.png"), "image/png");
        assert_eq!(content_type("favicon.ico"), "image/x-icon");
        assert_eq!(content_type("a.json"), "application/json");
    }

    #[test]
    fn unknown_extensions_are_octet_stream() {
        assert_eq!(content_type("a.bin"), "application/octet-stream");
        assert_eq!(content_type("noext"), "application/octet-stream");
    }

    #[test]
    fn policy_allows_nothing_loose() {
        for bad in [
            "'unsafe-inline'",
            "'unsafe-eval'",
            "*",
            "data:",
            "http:",
            "https:",
        ] {
            assert!(!CONTENT_SECURITY_POLICY.contains(bad), "{bad}");
        }
    }
}
