//! The write side of the GitHub transport (P3-03): the contents token, its
//! allow-list, the tag object, the verification check and the ref. Everything
//! runs over a recording double of the `Wire` seam; no test opens a connection.

mod common;

use std::collections::VecDeque;
use std::future::Future;
use std::sync::{Arc, Mutex};

use axum::http::{Method, Request};
use hub::base64;
use hub::config::Config;
use hub::release_rules::{Candidate, check as rules_check};
use hub::signing::{SignedTag, SigningKey, Tagger, sign_tag};
use hub::sources::SourceError;
use hub::sources::fake::fixtures_dir;
use hub::sources::github::{CheckRun, RefStatuses};
use hub::sources::github_app::{
    AppKey, GitHubApp, contents_token_request_body, parse_contents_token_answer,
    parse_dispatch_token_answer,
};
use hub::sources::github_rest::{WriteError, ref_body, tag_body};
use hub::sources::https::{HttpsTransport, RawAnswer, Wire, contents_route_allowed, write_request};
use hub::version_file;
use serde_json::{Value, json};

const REPO: &str = "NinjaGoldfinch/riot-proxy";
const TOKEN: &str = "ghs_PlantedContentsTokenZ";
const SECS: u64 = 1_797_411_600;
const KEY_FILE: &[u8] = include_bytes!("keys/throwaway-ed25519-openssh");
const BASE: &str = "[server]\nlisten = \"127.0.0.1:1\"\nadmin_listen = \"127.0.0.1:2\"\n[storage]\ndatabase = \"x.db\"\n";

fn fixture(rel: &str) -> String {
    let p = fixtures_dir().join("github").join(rel);
    std::fs::read_to_string(p).unwrap()
}

fn repo_fixture(rel: &str) -> String {
    fixture(&format!("repos/{REPO}/{rel}"))
}

fn commit() -> String {
    "a1".repeat(32)
}

fn signed() -> SignedTag {
    let text = format!("{BASE}\n[[service]]\nname = \"svc\"\nrepo = \"{REPO}\"\nrelease = {{}}\n");
    let service = Config::parse(&text, "t.toml").unwrap().services.remove(0);
    let c = commit();
    let runs = vec![CheckRun {
        name: "check".into(),
        status: "completed".into(),
        conclusion: Some("success".into()),
    }];
    let statuses = RefStatuses {
        sha: c.clone(),
        statuses: vec![],
    };
    let cand = Candidate {
        commit: &c,
        on_default_branch: true,
        check_runs: &runs,
        statuses: &statuses,
    };
    let allowed = rules_check(&service, &cand, &[], "v2.14.0").unwrap();
    let matched = version_file::check(&allowed, "2.14.0").unwrap();
    let key = SigningKey::from_b64(&base64::encode_std(KEY_FILE)).unwrap();
    let tagger = Tagger {
        name: "ninja-admin-hub".into(),
        email: "tagger@example.com".into(),
    };
    sign_tag(&matched, &key, &tagger, SECS)
}

#[derive(Clone)]
struct Seen {
    method: Method,
    uri: String,
    auth: Option<String>,
    body: Vec<u8>,
}

#[derive(Clone, Default)]
struct Rec {
    answers: Arc<Mutex<VecDeque<Result<RawAnswer, SourceError>>>>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Rec {
    fn new(answers: Vec<Result<RawAnswer, SourceError>>) -> Rec {
        let r = Rec::default();
        *r.answers.lock().unwrap() = answers.into();
        r
    }
    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

impl Wire for Rec {
    fn send(
        &self,
        request: Request<Vec<u8>>,
    ) -> impl Future<Output = Result<RawAnswer, SourceError>> + Send {
        self.seen.lock().unwrap().push(Seen {
            method: request.method().clone(),
            uri: request.uri().to_string(),
            auth: request
                .headers()
                .get("authorization")
                .map(|v| v.to_str().unwrap().to_string()),
            body: request.body().clone(),
        });
        let next = self.answers.lock().unwrap().pop_front();
        async move { next.expect("the script ran out of answers") }
    }
}

fn raw(status: u16, body: &str) -> Result<RawAnswer, SourceError> {
    Ok(RawAnswer {
        status,
        headers: Default::default(),
        body: body.as_bytes().to_vec(),
    })
}

fn token_answer() -> Result<RawAnswer, SourceError> {
    let body =
        fixture("app/installations/contents-token.json").replace("<INSTALLATION_TOKEN>", TOKEN);
    raw(201, &body)
}

fn transport(answers: Vec<Result<RawAnswer, SourceError>>) -> (HttpsTransport<Rec>, Rec) {
    let rec = Rec::new(answers);
    let app = GitHubApp {
        client_id: "Iv1.planted0client0id".into(),
        installation_id: 42,
        key: AppKey::from_pem(common::KEY_PKCS1).unwrap(),
    };
    let t = HttpsTransport::with_wire(app, rec.clone(), Arc::new(|| 1_700_000_000));
    (t, rec)
}

// ---- the allow-list ----

#[test]
fn the_allow_list_has_three_routes_for_the_one_repository() {
    let r = REPO;
    assert!(contents_route_allowed(
        &Method::POST,
        &format!("/repos/{r}/git/tags"),
        r
    ));
    assert!(contents_route_allowed(
        &Method::POST,
        &format!("/repos/{r}/git/refs"),
        r
    ));
    assert!(contents_route_allowed(
        &Method::PATCH,
        &format!("/repos/{r}/releases/555001"),
        r
    ));
    let no = |m: Method, p: String| assert!(!contents_route_allowed(&m, &p, r), "{m} {p}");
    no(Method::GET, format!("/repos/{r}/git/tags"));
    no(Method::DELETE, format!("/repos/{r}/git/refs/tags/v1"));
    no(Method::DELETE, format!("/repos/{r}/releases/555001"));
    no(Method::PUT, format!("/repos/{r}/contents/a.txt"));
    no(Method::PATCH, format!("/repos/{r}/git/refs/tags/v1"));
    no(Method::POST, format!("/repos/{r}/contents/a.txt"));
    no(Method::POST, "/repos/Other/repo/git/tags".into());
    no(Method::POST, format!("/repos/{r}/git/tags?x=1"));
    no(Method::PATCH, format!("/repos/{r}/releases/12a"));
    no(Method::PATCH, format!("/repos/{r}/releases/"));
    no(Method::POST, format!("/repos/{r}/git/tags/"));
    no(Method::POST, format!("/repos/{r}/git/refs/heads/main"));
    assert!(!contents_route_allowed(
        &Method::POST,
        "/repos/a/b/git/tags",
        "bad repo"
    ));
}

#[test]
fn a_write_request_is_post_or_patch_only() {
    for m in [Method::GET, Method::DELETE, Method::PUT, Method::HEAD] {
        assert!(write_request(m, "/repos/a/b/git/tags", "t", String::new()).is_err());
    }
    assert!(write_request(Method::POST, "/repos/a/b/git/tags", "t", String::new()).is_ok());
    assert!(write_request(Method::PATCH, "/repos/a/b/releases/1", "t", String::new()).is_ok());
}

// ---- the token parsers ----

#[test]
fn the_contents_token_request_asks_for_one_repository_and_contents_write() {
    let v: Value = serde_json::from_str(&contents_token_request_body("riot-proxy")).unwrap();
    assert_eq!(
        v,
        json!({"repositories": ["riot-proxy"], "permissions": {"contents": "write"}})
    );
}

#[test]
fn each_parser_refuses_the_others_permission() {
    let contents = fixture("app/installations/contents-token.json");
    let dispatch = fixture("app/installations/dispatch-token.json");
    assert!(parse_contents_token_answer(contents.as_bytes(), REPO).is_ok());
    assert!(parse_dispatch_token_answer(dispatch.as_bytes(), REPO).is_ok());
    assert!(parse_dispatch_token_answer(contents.as_bytes(), REPO).is_err());
    assert!(parse_contents_token_answer(dispatch.as_bytes(), REPO).is_err());
    let mut v: Value = serde_json::from_str(&dispatch).unwrap();
    assert_eq!(v["permissions"]["actions"], "write");
    v["permissions"]["contents"] = json!("write");
    let both = v.to_string();
    assert!(parse_dispatch_token_answer(both.as_bytes(), REPO).is_err());
    assert!(parse_contents_token_answer(both.as_bytes(), REPO).is_err());
}

#[test]
fn the_contents_parser_fails_closed() {
    let good: Value =
        serde_json::from_str(&fixture("app/installations/contents-token.json")).unwrap();
    let ok = |v: &Value| parse_contents_token_answer(v.to_string().as_bytes(), REPO).is_ok();
    assert!(ok(&good));
    let mut v = good.clone();
    v["permissions"]["actions"] = json!("write");
    assert!(!ok(&v), "an extra permission");
    let mut v = good.clone();
    v["permissions"]["contents"] = json!("read");
    assert!(!ok(&v), "read, not write");
    let mut v = good.clone();
    v["permissions"] = json!({"contents": "write"});
    assert!(ok(&v), "metadata is optional");
    for key in [
        "permissions",
        "repository_selection",
        "repositories",
        "token",
    ] {
        let mut v = good.clone();
        v.as_object_mut().unwrap().remove(key);
        assert!(!ok(&v), "no {key}");
    }
    let mut v = good.clone();
    v["repository_selection"] = json!("all");
    assert!(!ok(&v));
    let mut v = good.clone();
    v["repositories"][0]["full_name"] = json!("Other/repo");
    assert!(!ok(&v));
    let mut v = good.clone();
    let first = v["repositories"][0].clone();
    v["repositories"] = json!([first.clone(), first]);
    assert!(!ok(&v), "two repositories");
}

// ---- creating the tag ----

fn tag_fixture() -> Value {
    serde_json::from_str(&repo_fixture("git/tags/created-verified.json")).unwrap()
}

fn tag_answer(v: &Value) -> Result<RawAnswer, SourceError> {
    raw(201, &v.to_string())
}

#[tokio::test]
async fn the_signed_tag_is_made_in_two_posts_with_exact_bodies() {
    let s = signed();
    let (t, rec) = transport(vec![
        token_answer(),
        tag_answer(&tag_fixture()),
        raw(201, &repo_fixture("git/refs/created.json")),
    ]);
    let made = t.create_signed_tag(REPO, &s).await.unwrap();
    assert_eq!(made.tag_object, "e5".repeat(32));
    let seen = rec.seen();
    assert_eq!(seen.len(), 3);
    assert_eq!(
        seen[0].uri,
        "https://api.github.com/app/installations/42/access_tokens"
    );
    let token_body: Value = serde_json::from_slice(&seen[0].body).unwrap();
    assert_eq!(token_body["permissions"], json!({"contents": "write"}));
    assert_eq!(seen[1].method, Method::POST);
    assert_eq!(
        seen[1].uri,
        format!("https://api.github.com/repos/{REPO}/git/tags")
    );
    assert_eq!(seen[1].auth.as_deref(), Some(&*format!("Bearer {TOKEN}")));
    let body: Value = serde_json::from_slice(&seen[1].body).unwrap();
    let mut keys: Vec<&str> = body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["message", "object", "tag", "tagger", "type"]);
    assert_eq!(body["type"], "commit");
    assert_eq!(body["object"], commit());
    assert_eq!(body["tagger"]["date"], "2026-12-16T09:00:00Z");
    assert_eq!(body.to_string(), tag_body(&s));
    assert_eq!(
        seen[2].uri,
        format!("https://api.github.com/repos/{REPO}/git/refs")
    );
    let rb: Value = serde_json::from_slice(&seen[2].body).unwrap();
    assert_eq!(
        rb,
        json!({"ref": "refs/tags/v2.14.0", "sha": "e5".repeat(32)})
    );
    for s in &seen {
        assert!(s.method == Method::POST);
        let text = String::from_utf8_lossy(&s.body).to_lowercase();
        assert!(!text.contains("force"));
    }
}

#[test]
fn the_ref_is_always_a_tag_ref() {
    for tag in ["v1.0.0", "heads/main", "x"] {
        let v: Value = serde_json::from_str(&ref_body(tag, &"ab".repeat(20))).unwrap();
        assert!(v["ref"].as_str().unwrap().starts_with("refs/tags/"));
        assert!(!v["ref"].as_str().unwrap().starts_with("refs/heads/"));
    }
}

/// One flip of the verified answer: no ref request follows.
async fn flipped(change: impl FnOnce(&mut Value)) -> (WriteError, usize) {
    let mut v = tag_fixture();
    change(&mut v);
    let (t, rec) = transport(vec![token_answer(), tag_answer(&v)]);
    let err = t.create_signed_tag(REPO, &signed()).await.unwrap_err();
    (err, rec.seen().len())
}

#[tokio::test]
async fn each_flipped_field_gives_no_ref_request() {
    type Change = Box<dyn FnOnce(&mut Value)>;
    let cases: Vec<(&str, Change, &str)> = vec![
        (
            "tag",
            Box::new(|v| v["tag"] = json!("v9.9.9")),
            "answer_differs",
        ),
        (
            "object",
            Box::new(|v| v["object"]["sha"] = json!("b2".repeat(32))),
            "answer_differs",
        ),
        (
            "type",
            Box::new(|v| v["object"]["type"] = json!("tag")),
            "answer_differs",
        ),
        (
            "id length",
            Box::new(|v| v["sha"] = json!("e5".repeat(20))),
            "answer_differs",
        ),
        (
            "id text",
            Box::new(|v| v["sha"] = json!("E5".repeat(32))),
            "answer_differs",
        ),
        (
            "verified string",
            Box::new(|v| v["verification"]["verified"] = json!("true")),
            "other",
        ),
        (
            "verified false",
            Box::new(|v| v["verification"]["verified"] = json!(false)),
            "other",
        ),
        (
            "reason",
            Box::new(|v| {
                v["verification"]["verified"] = json!(false);
                v["verification"]["reason"] = json!("bad_email");
            }),
            "bad_email",
        ),
        (
            "other reason",
            Box::new(|v| v["verification"]["reason"] = json!("fine")),
            "other",
        ),
        (
            "payload one byte",
            Box::new(|v| {
                let p = v["verification"]["payload"]
                    .as_str()
                    .unwrap()
                    .replace("1797411600", "1797411601");
                v["verification"]["payload"] = json!(p);
            }),
            "payload_differs",
        ),
        (
            "no payload",
            Box::new(|v| {
                v["verification"].as_object_mut().unwrap().remove("payload");
            }),
            "payload_differs",
        ),
        (
            "null payload",
            Box::new(|v| v["verification"]["payload"] = Value::Null),
            "payload_differs",
        ),
    ];
    for (name, change, reason) in cases {
        let (err, requests) = flipped(change).await;
        assert_eq!(
            err,
            WriteError::NotVerified(reason_static(reason)),
            "{name}"
        );
        assert_eq!(requests, 2, "{name}: a ref was asked for");
    }
}

fn reason_static(r: &str) -> &'static str {
    [
        "answer_differs",
        "other",
        "bad_email",
        "payload_differs",
        "unknown_key",
    ]
    .into_iter()
    .find(|k| *k == r)
    .unwrap()
}

#[tokio::test]
async fn an_unverified_fixture_is_refused_with_githubs_reason() {
    let v: Value = serde_json::from_str(&repo_fixture("git/tags/created-unverified.json")).unwrap();
    let (t, rec) = transport(vec![token_answer(), tag_answer(&v)]);
    let err = t.create_signed_tag(REPO, &signed()).await.unwrap_err();
    assert_eq!(err, WriteError::NotVerified("unknown_key"));
    assert_eq!(rec.seen().len(), 2);
}

#[tokio::test]
async fn a_message_that_differs_does_not_stop_a_verified_tag() {
    let mut v = tag_fixture();
    v["message"] = json!("Release v2.14.0");
    let (t, _) = transport(vec![
        token_answer(),
        tag_answer(&v),
        raw(201, &repo_fixture("git/refs/created.json")),
    ]);
    assert!(t.create_signed_tag(REPO, &signed()).await.is_ok());
}

#[tokio::test]
async fn the_ref_answers_map_as_asked() {
    let created = repo_fixture("git/refs/created.json");
    let exists = repo_fixture("git/refs/exists.json");
    let other =
        json!({"ref": "refs/tags/other", "object": {"sha": "e5".repeat(32), "type": "tag"}})
            .to_string();
    let cases: Vec<(Result<RawAnswer, SourceError>, WriteError)> = vec![
        (raw(422, &exists), WriteError::RefExists),
        (
            raw(422, r#"{"message":"Validation Failed"}"#),
            WriteError::RefRefused(422),
        ),
        (raw(403, "{}"), WriteError::RefRefused(403)),
        (raw(404, "{}"), WriteError::RefRefused(404)),
        // A ruleset's refusal, written by hand: the text is only compared.
        (
            raw(
                422,
                r#"{"message":"Repository rule violations found\n\nCannot create ref due to creations being restricted.\n"}"#,
            ),
            WriteError::RefRuleset(422),
        ),
        (
            raw(403, r#"{"message":"Repository rule violations found"}"#),
            WriteError::RefRuleset(403),
        ),
        (
            raw(
                403,
                r#"{"message":"Resource not accessible by integration"}"#,
            ),
            WriteError::RefRefused(403),
        ),
        (
            raw(201, &other),
            WriteError::Unconfirmed {
                tag_object: "e5".repeat(32),
                status: Some(201),
            },
        ),
        (
            raw(500, "{}"),
            WriteError::Unconfirmed {
                tag_object: "e5".repeat(32),
                status: Some(500),
            },
        ),
        (
            raw(302, "{}"),
            WriteError::Unconfirmed {
                tag_object: "e5".repeat(32),
                status: Some(302),
            },
        ),
        (
            Err(SourceError::Unavailable("timeout".into())),
            WriteError::Unconfirmed {
                tag_object: "e5".repeat(32),
                status: None,
            },
        ),
    ];
    for (answer, want) in cases {
        let (t, rec) = transport(vec![token_answer(), tag_answer(&tag_fixture()), answer]);
        let got = t.create_signed_tag(REPO, &signed()).await.unwrap_err();
        assert_eq!(got, want);
        assert_eq!(rec.seen().len(), 3, "nothing is sent twice");
    }
    let (t, _) = transport(vec![
        token_answer(),
        tag_answer(&tag_fixture()),
        raw(201, &created),
    ]);
    assert!(t.create_signed_tag(REPO, &signed()).await.is_ok());
}

#[tokio::test]
async fn token_failures_stop_before_any_tag_request() {
    let wide = fixture("app/installations/dispatch-token.json");
    let cases: Vec<(Result<RawAnswer, SourceError>, WriteError)> = vec![
        (raw(403, "{}"), WriteError::AppCannotTag(403)),
        (raw(404, "{}"), WriteError::AppCannotTag(404)),
        (raw(422, "{}"), WriteError::AppCannotTag(422)),
        (raw(500, "{}"), WriteError::TokenUnavailable(Some(500))),
        (raw(401, "{}"), WriteError::TokenUnavailable(Some(401))),
        (raw(201, &wide), WriteError::TokenTooWide),
        (raw(201, "not json"), WriteError::TokenUnavailable(None)),
        (
            Err(SourceError::Unavailable("x".into())),
            WriteError::TokenUnavailable(None),
        ),
    ];
    for (answer, want) in cases {
        let (t, rec) = transport(vec![answer]);
        assert_eq!(
            t.create_signed_tag(REPO, &signed()).await.unwrap_err(),
            want
        );
        assert_eq!(rec.seen().len(), 1, "only the token was asked for, once");
    }
}

#[tokio::test]
async fn a_tag_request_that_is_not_a_201_asks_for_no_ref() {
    for (status, want) in [
        (422, WriteError::Refused(422)),
        (409, WriteError::Refused(409)),
        (500, WriteError::Unavailable(Some(500))),
        (200, WriteError::Unavailable(Some(200))),
    ] {
        let (t, rec) = transport(vec![
            token_answer(),
            raw(status, &tag_fixture().to_string()),
        ]);
        assert_eq!(
            t.create_signed_tag(REPO, &signed()).await.unwrap_err(),
            want
        );
        assert_eq!(rec.seen().len(), 2);
    }
    let (t, rec) = transport(vec![
        token_answer(),
        Err(SourceError::Unavailable("x".into())),
    ]);
    assert_eq!(
        t.create_signed_tag(REPO, &signed()).await.unwrap_err(),
        WriteError::Unavailable(None)
    );
    assert_eq!(rec.seen().len(), 2);
}

#[tokio::test]
async fn a_bad_repository_sends_nothing_and_no_error_holds_the_token() {
    let (t, rec) = transport(vec![]);
    assert_eq!(
        t.create_signed_tag("bad repo", &signed())
            .await
            .unwrap_err(),
        WriteError::BadName
    );
    assert!(rec.seen().is_empty());
    let (t, _) = transport(vec![token_answer(), raw(500, TOKEN)]);
    let err = t.create_signed_tag(REPO, &signed()).await.unwrap_err();
    assert!(!format!("{err:?} {err:?}").contains(TOKEN));
}

#[tokio::test]
async fn the_notes_patch_is_one_patch_with_its_own_token() {
    let (t, rec) = transport(vec![token_answer(), raw(200, "{}")]);
    t.patch_release_body(REPO, 555_001, "Notes\n\nOld")
        .await
        .unwrap();
    let seen = rec.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[1].method, Method::PATCH);
    assert_eq!(
        seen[1].uri,
        format!("https://api.github.com/repos/{REPO}/releases/555001")
    );
    let b: Value = serde_json::from_slice(&seen[1].body).unwrap();
    assert_eq!(b, json!({"body": "Notes\n\nOld"}));
    for (status, want) in [
        (404, WriteError::Refused(404)),
        (500, WriteError::Unavailable(Some(500))),
    ] {
        let (t, _) = transport(vec![token_answer(), raw(status, "{}")]);
        assert_eq!(t.patch_release_body(REPO, 1, "n").await.unwrap_err(), want);
    }
}
