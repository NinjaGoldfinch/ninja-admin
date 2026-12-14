//! The real contract client over a `Wire` double: no connection is made.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::http::header::{ACCEPT, AUTHORIZATION, LOCATION, USER_AGENT};
use axum::http::{HeaderMap, HeaderValue, Method, Request};
use hub::registry::{AdminUrl, Route};
use hub::secrets::ServiceToken;
use hub::sources::SourceError;
use hub::sources::contract_http::{HttpContractService, request};
use hub::sources::https::{RawAnswer, Wire, user_agent};
use hub::sources::service::{ContractService, ContractTarget};

const TOKEN: &str = "tok-placeholder-xk3";
const URL: &str = "http://riot-proxy-marker-q9:9000/admin/v1";

/// What the double saw of one request.
struct Seen {
    method: Method,
    uri: String,
    auth: Option<String>,
    sensitive: bool,
    accept: Option<String>,
    agent: Option<String>,
}

/// Answers from a queue and records each request.
#[derive(Default)]
struct Scripted {
    answers: Mutex<VecDeque<Result<RawAnswer, SourceError>>>,
    seen: Mutex<Vec<Seen>>,
}

impl Scripted {
    fn answering(status: u16, body: &[u8]) -> Self {
        let s = Scripted::default();
        s.push(Ok(answer(status, HeaderMap::new(), body)));
        s
    }

    fn push(&self, a: Result<RawAnswer, SourceError>) {
        self.answers.lock().unwrap().push_back(a);
    }

    fn requests(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

fn answer(status: u16, headers: HeaderMap, body: &[u8]) -> RawAnswer {
    RawAnswer {
        status,
        headers,
        body: body.to_vec(),
    }
}

impl Wire for Scripted {
    async fn send(&self, request: Request<Vec<u8>>) -> Result<RawAnswer, SourceError> {
        let h = request.headers();
        let auth = h.get(AUTHORIZATION);
        self.seen.lock().unwrap().push(Seen {
            method: request.method().clone(),
            uri: request.uri().to_string(),
            auth: auth.and_then(|v| v.to_str().ok()).map(str::to_string),
            sensitive: auth.is_some_and(HeaderValue::is_sensitive),
            accept: h
                .get(ACCEPT)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string),
            agent: h
                .get(USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string),
        });
        self.answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(SourceError::Unavailable("no answer queued".into())))
    }
}

/// The double behind an `Arc`, so a test can look at it after the call.
struct Shared(Arc<Scripted>);

impl Wire for Shared {
    async fn send(&self, request: Request<Vec<u8>>) -> Result<RawAnswer, SourceError> {
        self.0.send(request).await
    }
}

fn make(wire: Scripted) -> (HttpContractService<Shared>, Arc<Scripted>) {
    let wire = Arc::new(wire);
    (HttpContractService::with_wire(Shared(wire.clone())), wire)
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/contract")
            .join(name),
    )
    .unwrap()
}

fn target(token: Option<&str>) -> ContractTarget {
    ContractTarget::new(
        "riot-proxy".into(),
        AdminUrl::parse(URL).unwrap(),
        token.map(|t| ServiceToken::new(t).unwrap()),
    )
}

fn all_text(e: &SourceError) -> String {
    format!("{e} {e:?}")
}

#[tokio::test]
async fn each_route_is_one_get_with_a_sensitive_bearer_header() {
    let (client, wire) = make(Scripted::default());
    let t = target(Some(TOKEN));
    for (route, body) in [
        ("manifest", "manifest.json"),
        ("status", "status.json"),
        ("metrics", "metrics.json"),
    ] {
        wire.push(Ok(answer(200, HeaderMap::new(), &fixture(body))));
        match route {
            "manifest" => assert_eq!(client.manifest(&t).await.unwrap().service, "riot-proxy"),
            "status" => assert_eq!(client.status(&t).await.unwrap().version, "v2.12.0"),
            _ => assert!(!client.metrics(&t).await.unwrap().values.is_empty()),
        }
    }
    let seen = wire.seen.lock().unwrap();
    let uris: Vec<&str> = seen.iter().map(|s| s.uri.as_str()).collect();
    assert_eq!(
        uris,
        [
            "http://riot-proxy-marker-q9:9000/admin/v1/manifest",
            "http://riot-proxy-marker-q9:9000/admin/v1/status",
            "http://riot-proxy-marker-q9:9000/admin/v1/metrics",
        ]
    );
    for s in seen.iter() {
        assert_eq!(s.method, Method::GET);
        assert_eq!(s.auth.as_deref(), Some(format!("Bearer {TOKEN}").as_str()));
        assert!(s.sensitive);
        assert_eq!(s.accept.as_deref(), Some("application/json"));
        assert_eq!(s.agent.as_deref(), Some(user_agent().as_str()));
    }
}

#[tokio::test]
async fn the_request_url_has_the_checked_scheme_and_authority() {
    let t = target(Some(TOKEN));
    let req = request(&t, Route::Status).unwrap();
    assert_eq!(req.uri().scheme_str(), Some("http"));
    assert_eq!(
        req.uri().authority().unwrap().as_str(),
        "riot-proxy-marker-q9:9000"
    );
    assert_eq!(req.uri().path(), "/admin/v1/status");
    assert!(req.uri().query().is_none());
    assert!(req.headers().get(AUTHORIZATION).unwrap().is_sensitive());
}

#[tokio::test]
async fn a_target_with_no_token_sends_nothing() {
    let (client, wire) = make(Scripted::answering(200, &fixture("status.json")));
    let err = client.status(&target(None)).await.unwrap_err();
    assert!(matches!(err, SourceError::Refused(_)), "{err}");
    assert_eq!(wire.requests(), 0);
}

#[tokio::test]
async fn a_redirect_is_not_followed_and_its_location_is_not_kept() {
    let mut headers = HeaderMap::new();
    headers.insert(
        LOCATION,
        HeaderValue::from_static("http://elsewhere-marker-r4/admin/v1/status"),
    );
    for code in [301, 302, 303, 307, 308] {
        let wire = Scripted::default();
        wire.push(Ok(answer(code, headers.clone(), b"moved-body-marker-b7")));
        // A second answer is queued: it must not be asked for.
        wire.push(Ok(answer(200, HeaderMap::new(), &fixture("status.json"))));
        let (client, wire) = make(wire);
        let err = client.status(&target(Some(TOKEN))).await.unwrap_err();
        assert_eq!(
            err,
            SourceError::Refused("redirect not followed".into()),
            "{code}"
        );
        assert_eq!(wire.requests(), 1, "{code}");
        let text = all_text(&err);
        assert!(!text.contains("elsewhere-marker") && !text.contains("moved-body"));
    }
}

#[tokio::test]
async fn statuses_map_to_refused_or_unavailable() {
    for (code, refused) in [
        (400, true),
        (401, true),
        (403, true),
        (404, true),
        (429, true),
        (500, false),
        (502, false),
        (503, false),
        (101, false),
        (204, false),
    ] {
        let body = b"{\"error\":\"body-marker-c2\"}";
        let (client, _) = make(Scripted::answering(code, body));
        let err = client.manifest(&target(Some(TOKEN))).await.unwrap_err();
        let want = if refused {
            SourceError::Refused(format!("HTTP {code}"))
        } else {
            SourceError::Unavailable(format!("HTTP {code}"))
        };
        assert_eq!(err, want, "{code}");
        assert!(!all_text(&err).contains("body-marker"));
    }
}

#[tokio::test]
async fn a_wire_error_passes_through_and_a_bad_body_is_malformed_without_its_text() {
    let wire = Scripted::default();
    wire.push(Err(SourceError::Unavailable(
        "cannot reach the service".into(),
    )));
    let (client, _) = make(wire);
    let err = client.status(&target(Some(TOKEN))).await.unwrap_err();
    assert_eq!(
        err,
        SourceError::Unavailable("cannot reach the service".into())
    );

    let body = br#"{"state":"sideways-marker-d8","version":"v1","started_at":"x","checks":[]}"#;
    let (client, _) = make(Scripted::answering(200, body));
    let err = client.status(&target(Some(TOKEN))).await.unwrap_err();
    assert!(matches!(err, SourceError::Malformed(_)), "{err}");
    assert!(!all_text(&err).contains("sideways-marker"));
}

#[tokio::test]
async fn no_error_or_debug_output_holds_the_token_or_the_url() {
    let t = target(Some(TOKEN));
    let mut texts = vec![format!("{t:?}")];
    texts.push(format!("{:?}", t.token));
    texts.push(format!("{:?}", t.admin_url));
    texts.push(t.admin_url.to_string());
    for code in [302u16, 404, 500] {
        let (client, _) = make(Scripted::answering(code, b"{}"));
        texts.push(all_text(&client.status(&t).await.unwrap_err()));
    }
    let (client, _) = make(Scripted::default());
    texts.push(all_text(&client.status(&target(None)).await.unwrap_err()));
    texts.push(all_text(&client.status(&t).await.unwrap_err()));
    for text in texts {
        assert!(!text.contains(TOKEN), "{text}");
        assert!(!text.contains("/admin/v1"), "{text}");
    }
}

#[test]
fn a_service_token_is_trimmed_and_checked() {
    assert!(ServiceToken::new("  abc  ").is_ok());
    assert!(ServiceToken::new("").is_err());
    assert!(ServiceToken::new("   ").is_err());
    assert!(ServiceToken::new("a b").is_err());
    assert!(ServiceToken::new("é").is_err());
    assert!(ServiceToken::new("a\tb").is_err());
    assert!(ServiceToken::new(&"a".repeat(4096)).is_ok());
    assert!(ServiceToken::new(&"a".repeat(4097)).is_err());
    assert_eq!(
        format!("{:?}", ServiceToken::new(TOKEN).unwrap()),
        "ServiceToken(<redacted>)"
    );
}
