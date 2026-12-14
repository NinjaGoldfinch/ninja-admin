//! The real ingest client over a `Wire` double (P1-06, box 1): no connection
//! is made.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::http::header::{ACCEPT, USER_AGENT};
use axum::http::{HeaderMap, HeaderValue, Method, Request};
use hub::registry::{IngestPath, IngestUrl};
use hub::sources::SourceError;
use hub::sources::https::{RawAnswer, Wire, user_agent};
use hub::sources::ingest::{Ingest, StatsAnswer};
use hub::sources::ingest_http::{HttpIngest, request};

const URL: &str = "http://ingest-marker-q9:9091";

struct Seen {
    method: Method,
    uri: String,
    names: Vec<String>,
    accept: Option<String>,
    agent: Option<String>,
}

#[derive(Default)]
struct Scripted {
    answers: Mutex<VecDeque<Result<RawAnswer, SourceError>>>,
    seen: Mutex<Vec<Seen>>,
}

impl Scripted {
    fn push(&self, status: u16, headers: HeaderMap, body: &[u8]) {
        self.answers.lock().unwrap().push_back(Ok(RawAnswer {
            status,
            headers,
            body: body.to_vec(),
        }));
    }
    fn requests(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

impl Wire for Scripted {
    async fn send(&self, request: Request<Vec<u8>>) -> Result<RawAnswer, SourceError> {
        let h = request.headers();
        let text = |n| h.get(n).and_then(|v| v.to_str().ok()).map(str::to_string);
        self.seen.lock().unwrap().push(Seen {
            method: request.method().clone(),
            uri: request.uri().to_string(),
            names: h.keys().map(|k| k.as_str().to_string()).collect(),
            accept: text(ACCEPT),
            agent: text(USER_AGENT),
        });
        self.answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(SourceError::Unavailable("no answer queued".into())))
    }
}

struct Shared(Arc<Scripted>);

impl Wire for Shared {
    async fn send(&self, request: Request<Vec<u8>>) -> Result<RawAnswer, SourceError> {
        self.0.send(request).await
    }
}

fn make() -> (HttpIngest<Shared>, Arc<Scripted>) {
    let wire = Arc::new(Scripted::default());
    (
        HttpIngest::with_wire(IngestUrl::parse(URL).unwrap(), Shared(wire.clone())),
        wire,
    )
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/ingest")
            .join(name),
    )
    .unwrap()
}

fn error_body(text: &str) -> Vec<u8> {
    format!(r#"{{"error":"{text}"}}"#).into_bytes()
}

#[tokio::test]
async fn the_three_urls_are_built_from_the_config_parts_and_carry_no_credential() {
    let (c, wire) = make();
    wire.push(200, HeaderMap::new(), &fixture("hosts.json"));
    wire.push(
        200,
        HeaderMap::new(),
        &fixture("hosts/ngf-prod-syd1/stats.json"),
    );
    wire.push(
        200,
        HeaderMap::new(),
        &fixture("hosts/ngf-prod-syd1/alerts.json"),
    );
    assert_eq!(c.hosts().await.unwrap().len(), 3);
    assert!(matches!(
        c.host_stats("ngf-prod-syd1").await.unwrap(),
        StatsAnswer::Sample(_)
    ));
    assert_eq!(c.host_alerts("ngf-prod-syd1").await.unwrap().len(), 2);

    let seen = wire.seen.lock().unwrap();
    let uris: Vec<&str> = seen.iter().map(|s| s.uri.as_str()).collect();
    assert_eq!(
        uris,
        [
            "http://ingest-marker-q9:9091/hosts",
            "http://ingest-marker-q9:9091/hosts/ngf-prod-syd1/stats",
            "http://ingest-marker-q9:9091/hosts/ngf-prod-syd1/alerts?limit=100",
        ]
    );
    for s in seen.iter() {
        assert_eq!(s.method, Method::GET);
        let mut names = s.names.clone();
        names.sort();
        assert_eq!(names, ["accept", "user-agent"], "no other header is set");
        assert_eq!(s.accept.as_deref(), Some("application/json"));
        assert_eq!(s.agent.as_deref(), Some(user_agent().as_str()));
    }
}

#[tokio::test]
async fn a_bad_host_segment_is_refused_and_nothing_is_sent() {
    let (c, wire) = make();
    for host in ["a/b", "..", ".", "%2f", "a?b", "a#b", "a b", "", "a_b"] {
        let e = c.host_stats(host).await.unwrap_err();
        assert_eq!(e, SourceError::Refused("bad host name".into()), "{host}");
        assert!(c.host_alerts(host).await.is_err());
    }
    assert_eq!(wire.requests(), 0);
}

#[tokio::test]
async fn stats_404_and_503_no_samples_are_answers() {
    let (c, wire) = make();
    wire.push(404, HeaderMap::new(), &error_body("unknown host h"));
    assert_eq!(c.host_stats("h").await.unwrap(), StatsAnswer::UnknownHost);
    wire.push(
        503,
        HeaderMap::new(),
        &error_body("no samples received yet"),
    );
    assert_eq!(c.host_stats("h").await.unwrap(), StatsAnswer::NoSamplesYet);
}

#[tokio::test]
async fn other_failures_are_errors_with_fixed_text() {
    let (c, wire) = make();
    wire.push(503, HeaderMap::new(), &error_body("database unavailable"));
    assert_eq!(
        c.host_stats("h").await.unwrap_err(),
        SourceError::Unavailable("HTTP 503".into())
    );
    wire.push(503, HeaderMap::new(), b"<html>not json</html>");
    assert_eq!(
        c.host_stats("h").await.unwrap_err(),
        SourceError::Unavailable("HTTP 503".into())
    );
    wire.push(500, HeaderMap::new(), b"");
    assert_eq!(
        c.host_stats("h").await.unwrap_err(),
        SourceError::Unavailable("HTTP 500".into())
    );
    wire.push(400, HeaderMap::new(), b"");
    assert_eq!(
        c.host_stats("h").await.unwrap_err(),
        SourceError::Refused("HTTP 400".into())
    );
    // For the list and alerts a 404 is a refusal, not a state.
    wire.push(404, HeaderMap::new(), &error_body("unknown host h"));
    assert_eq!(
        c.host_alerts("h").await.unwrap_err(),
        SourceError::Refused("HTTP 404".into())
    );
    wire.push(404, HeaderMap::new(), b"");
    assert_eq!(
        c.hosts().await.unwrap_err(),
        SourceError::Refused("HTTP 404".into())
    );
    wire.push(200, HeaderMap::new(), b"{ \"broken\": ");
    assert!(matches!(
        c.hosts().await.unwrap_err(),
        SourceError::Malformed(_)
    ));
}

#[tokio::test]
async fn a_redirect_is_not_followed_and_is_sent_once() {
    let (c, wire) = make();
    let mut h = HeaderMap::new();
    h.insert(
        "location",
        HeaderValue::from_static("http://evil-marker-w3.example.com/hosts"),
    );
    wire.push(302, h, b"moved");
    let e = c.hosts().await.unwrap_err();
    assert_eq!(e, SourceError::Refused("redirect not followed".into()));
    assert_eq!(wire.requests(), 1);
    assert_eq!(
        wire.seen.lock().unwrap()[0].uri,
        "http://ingest-marker-q9:9091/hosts"
    );
}

#[tokio::test]
async fn no_error_holds_a_url_a_host_or_answer_text() {
    let (c, wire) = make();
    let marker = "body-marker-k5";
    wire.push(
        503,
        HeaderMap::new(),
        format!(r#"{{"error":"{marker}"}}"#).as_bytes(),
    );
    wire.push(500, HeaderMap::new(), marker.as_bytes());
    wire.push(
        200,
        HeaderMap::new(),
        format!("{{\"hosts\": \"{marker}\"}}").as_bytes(),
    );
    let errors = [
        c.host_stats("hostmark-z2").await.unwrap_err(),
        c.hosts().await.unwrap_err(),
        c.hosts().await.unwrap_err(),
        c.host_stats("bad/host-marker").await.unwrap_err(),
    ];
    for e in errors {
        for text in [e.to_string(), format!("{e:?}")] {
            for m in [
                marker,
                "ingest-marker-q9",
                "hostmark-z2",
                "host-marker",
                "9091",
            ] {
                assert!(!text.contains(m), "{text}");
            }
        }
    }
}

#[test]
fn the_request_builder_gives_the_same_url_as_join() {
    let base = IngestUrl::parse(URL).unwrap();
    let r = request(&base, IngestPath::Stats("h-1")).unwrap();
    assert_eq!(
        r.uri().to_string(),
        "http://ingest-marker-q9:9091/hosts/h-1/stats"
    );
    assert!(r.headers().get("authorization").is_none());
    assert!(request(&base, IngestPath::Stats("a/b")).is_err());
}
