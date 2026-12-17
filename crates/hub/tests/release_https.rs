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
use hub::sources::github_rest::{
    BumpFailure, BumpFileEdit, BumpStep, BumpWrite, WriteError, ref_body, tag_body,
};
use hub::sources::https::{
    HttpsTransport, RawAnswer, Wire, bump_route_allowed, contents_route_allowed, write_request,
};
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

// ---- the bump pull request (P3-05) ----

const BUMP_TOKEN: &str = "ghs_PlantedBumpTokenQ";

fn head_tree() -> String {
    "d4".repeat(32)
}

fn new_commit() -> String {
    "c3".repeat(32)
}

fn bump_token_answer() -> Result<RawAnswer, SourceError> {
    raw(
        201,
        &fixture("app/installations/bump-token.json").replace("<INSTALLATION_TOKEN>", BUMP_TOKEN),
    )
}

fn edits() -> Vec<BumpFileEdit> {
    let edited = |bytes: &[u8], lines| hub::bump_edit::Edited {
        bytes: bytes.to_vec(),
        lines_changed: lines,
    };
    vec![
        BumpFileEdit {
            path: "Cargo.toml".into(),
            edited: edited(b"[package]\nversion = \"0.2.0\"\n", 1),
        },
        BumpFileEdit {
            path: "Cargo.lock".into(),
            edited: edited(b"# lock\n", 2),
        },
    ]
}

fn version() -> hub::release_rules::Version {
    hub::release_rules::parse_version("0.2.0").unwrap()
}

fn blob_answer(n: &str) -> Result<RawAnswer, SourceError> {
    raw(201, &json!({"sha": n.repeat(32)}).to_string())
}

fn tree_answer() -> Result<RawAnswer, SourceError> {
    raw(201, &json!({"sha": "f6".repeat(32)}).to_string())
}

fn commit_answer_with(change: impl FnOnce(&mut Value)) -> Result<RawAnswer, SourceError> {
    let mut v = json!({
        "sha": new_commit(), "tree": {"sha": "f6".repeat(32)},
        "parents": [{"sha": commit()}],
        "verification": {"verified": true, "reason": "valid"},
    });
    change(&mut v);
    raw(201, &v.to_string())
}

fn ref_created() -> Result<RawAnswer, SourceError> {
    raw(
        201,
        &json!({
            "ref": "refs/heads/release-bump/v0.2.0",
            "object": {"type": "commit", "sha": new_commit()},
        })
        .to_string(),
    )
}

fn compare_with(change: impl FnOnce(&mut Value)) -> Result<RawAnswer, SourceError> {
    let mut v = json!({
        "status": "ahead", "ahead_by": 1, "behind_by": 0, "total_commits": 1,
        "files": [
            {"filename": "Cargo.toml", "status": "modified", "additions": 1, "deletions": 1},
            {"filename": "Cargo.lock", "status": "modified", "additions": 2, "deletions": 2},
        ],
    });
    change(&mut v);
    raw(200, &v.to_string())
}

fn pull_created() -> Result<RawAnswer, SourceError> {
    raw(
        201,
        &json!({"number": 12, "head": {"sha": new_commit()}, "base": {"ref": "main"}}).to_string(),
    )
}

/// The answers of a bump that goes well, up to and including `upto` of
/// token, blob, blob, tree, commit, ref, compare, pull (a count from 1).
fn happy(upto: usize) -> Vec<Result<RawAnswer, SourceError>> {
    let all = vec![
        bump_token_answer(),
        blob_answer("b1"),
        blob_answer("b2"),
        tree_answer(),
        commit_answer_with(|_| {}),
        ref_created(),
        compare_with(|_| {}),
        pull_created(),
    ];
    all.into_iter().take(upto).collect()
}

async fn run_bump(
    answers: Vec<Result<RawAnswer, SourceError>>,
) -> (
    Result<hub::sources::github_rest::BumpOpened, hub::sources::github_rest::BumpError>,
    Rec,
) {
    let (t, rec) = transport(answers);
    let files = edits();
    let tree = head_tree();
    let parent = commit();
    let w = BumpWrite {
        repo: REPO,
        default_branch: "main",
        parent: &parent,
        base_tree: &tree,
        version: version(),
        files: &files,
    };
    let r = t.open_bump(&w).await;
    (r, rec)
}

type Change = Box<dyn FnOnce(&mut Value)>;

fn keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

fn body_of(s: &Seen) -> Value {
    serde_json::from_slice(&s.body).unwrap()
}

#[tokio::test]
async fn a_bump_is_one_token_and_seven_requests_with_exact_bodies() {
    let (r, rec) = run_bump(happy(8)).await;
    let opened = r.unwrap();
    assert_eq!(opened.pr_number, 12);
    assert_eq!(opened.bump_commit, new_commit());
    let seen = rec.seen();
    let uris: Vec<(String, String)> = seen
        .iter()
        .map(|s| {
            (
                s.method.to_string(),
                s.uri.replace("https://api.github.com", ""),
            )
        })
        .collect();
    let repo = format!("/repos/{REPO}");
    assert_eq!(
        uris,
        vec![
            ("POST".into(), "/app/installations/42/access_tokens".into()),
            ("POST".into(), format!("{repo}/git/blobs")),
            ("POST".into(), format!("{repo}/git/blobs")),
            ("POST".into(), format!("{repo}/git/trees")),
            ("POST".into(), format!("{repo}/git/commits")),
            ("POST".into(), format!("{repo}/git/refs")),
            (
                "GET".into(),
                format!("{repo}/compare/{}...{}", commit(), new_commit())
            ),
            ("POST".into(), format!("{repo}/pulls")),
        ]
    );
    // The token request is the part-1 body; every later request carries the
    // bump token and passes the bump allow-list; none is PUT, PATCH or DELETE.
    assert_eq!(
        body_of(&seen[0]),
        serde_json::from_str::<Value>(&hub::sources::github_app::bump_token_request_body(
            "riot-proxy"
        ))
        .unwrap()
    );
    for s in &seen[1..] {
        assert_eq!(
            s.auth.as_deref(),
            Some(format!("Bearer {BUMP_TOKEN}").as_str())
        );
        let path = s.uri.replace("https://api.github.com", "");
        assert!(bump_route_allowed(&s.method, &path, REPO), "{path}");
        assert!(![Method::PUT, Method::PATCH, Method::DELETE].contains(&s.method));
    }
    assert!(
        seen.iter()
            .all(|s| s.auth.as_deref() != Some(&format!("Bearer {TOKEN}")))
    );
    // Bodies: exactly these keys.
    let blob = body_of(&seen[1]);
    assert_eq!(keys(&blob), ["content", "encoding"]);
    assert_eq!(blob["encoding"], "base64");
    assert_eq!(
        blob["content"],
        base64::encode_std(b"[package]\nversion = \"0.2.0\"\n")
    );
    let tree = body_of(&seen[3]);
    assert_eq!(keys(&tree), ["base_tree", "tree"]);
    assert_eq!(tree["base_tree"], head_tree());
    let entries = tree["tree"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    for (e, (path, sha)) in entries
        .iter()
        .zip([("Cargo.toml", "b1"), ("Cargo.lock", "b2")])
    {
        assert_eq!(keys(e), ["mode", "path", "sha", "type"]);
        assert_eq!(e["mode"], "100644");
        assert_eq!(e["type"], "blob");
        assert_eq!(e["path"], path);
        assert_eq!(e["sha"], sha.repeat(32));
    }
    let commit_body = body_of(&seen[4]);
    assert_eq!(keys(&commit_body), ["message", "parents", "tree"]);
    assert_eq!(commit_body["message"], "Bump to 0.2.0");
    assert_eq!(commit_body["tree"], "f6".repeat(32));
    assert_eq!(commit_body["parents"], json!([commit()]));
    let branch = body_of(&seen[5]);
    assert_eq!(keys(&branch), ["ref", "sha"]);
    assert_eq!(branch["ref"], "refs/heads/release-bump/v0.2.0");
    assert_eq!(branch["sha"], new_commit());
    let pull = body_of(&seen[7]);
    assert_eq!(keys(&pull), ["base", "body", "head", "title"]);
    assert_eq!(pull["head"], "release-bump/v0.2.0");
    assert_eq!(pull["base"], "main");
    assert_eq!(pull["title"], "Bump to 0.2.0");
    let text = pull["body"].as_str().unwrap();
    assert!(text.contains("Cargo.toml, Cargo.lock"), "{text}");
    for word in ["Sam", "ninja-admin-hub", "req-", "@"] {
        assert!(!text.contains(word), "{word}");
    }
    // No author, committer, signature or force anywhere, and no token in a body.
    for s in &seen {
        let text = String::from_utf8(s.body.clone()).unwrap();
        for word in ["force", "author", "committer", "signature", BUMP_TOKEN] {
            assert!(!text.contains(word), "{word}");
        }
    }
}

#[tokio::test]
async fn a_commit_that_is_not_verified_or_not_as_sent_makes_no_branch() {
    let changes: Vec<Change> = vec![
        Box::new(|v| v["verification"]["verified"] = json!(false)),
        Box::new(|v| v["verification"]["reason"] = json!("unsigned")),
        Box::new(|v| v["verification"]["reason"] = json!("valid ")),
        Box::new(|v| v["verification"] = json!(null)),
        Box::new(|v| v["tree"]["sha"] = json!("0".repeat(64))),
        Box::new(|v| v["parents"] = json!([{"sha": "0".repeat(64)}])),
        Box::new(|v| v["parents"] = json!([{"sha": commit()}, {"sha": commit()}])),
        Box::new(|v| v["sha"] = json!("c3".repeat(20))),
    ];
    for change in changes {
        let mut a = happy(4);
        a.push(commit_answer_with(change));
        let (r, rec) = run_bump(a).await;
        let e = r.unwrap_err();
        assert_eq!(
            (e.step, e.kind),
            (BumpStep::Commit, BumpFailure::NotVerified)
        );
        assert!(!e.branch_left && e.bump_commit.is_none());
        assert_eq!(rec.seen().len(), 5, "no ref request");
    }
}

#[tokio::test]
async fn a_request_before_the_branch_that_fails_leaves_nothing() {
    for (index, status) in [(1usize, 422u16), (3, 403), (4, 500)] {
        let mut a = happy(index);
        a.push(raw(status, "{\"message\":\"x\"}"));
        let (r, rec) = run_bump(a).await;
        let e = r.unwrap_err();
        assert!(!e.branch_left);
        assert_eq!(
            e.kind,
            if status < 500 {
                BumpFailure::Refused
            } else {
                BumpFailure::Unavailable
            }
        );
        assert_eq!(rec.seen().len(), index + 1);
    }
    // A 401 is refused and never retried.
    let mut a = happy(1);
    a.push(raw(401, "{}"));
    let (r, rec) = run_bump(a).await;
    assert_eq!(r.unwrap_err().kind, BumpFailure::Refused);
    assert_eq!(rec.seen().len(), 2);
}

#[tokio::test]
async fn the_branch_answers_map_as_asked_and_none_makes_a_pull_request() {
    let exists = raw(422, "{\"message\":\"Reference already exists\"}");
    let other = raw(422, "{\"message\":\"Object does not exist\"}");
    let rule = raw(
        403,
        "{\"message\":\"Repository rule violations found\\nx\"}",
    );
    let wrong = raw(
        201,
        "{\"ref\":\"refs/heads/other\",\"object\":{\"sha\":\"x\"}}",
    );
    let cases = vec![
        (exists, BumpFailure::BranchExists, false),
        (other, BumpFailure::BranchRefused { ruleset: false }, false),
        (rule, BumpFailure::BranchRefused { ruleset: true }, false),
        (raw(500, "{}"), BumpFailure::BranchUnknown, true),
        (
            Err(SourceError::Unavailable("down".into())),
            BumpFailure::BranchUnknown,
            true,
        ),
        (wrong, BumpFailure::BranchUnknown, true),
    ];
    for (answer, kind, left) in cases {
        let mut a = happy(5);
        a.push(answer);
        let (r, rec) = run_bump(a).await;
        let e = r.unwrap_err();
        assert_eq!(
            (e.step, e.kind, e.branch_left),
            (BumpStep::Branch, kind, left)
        );
        assert_eq!(e.bump_commit.as_deref(), Some(new_commit().as_str()));
        let seen = rec.seen();
        assert_eq!(seen.len(), 6, "no compare, no pull request");
        assert!(seen.iter().all(|s| s.method != Method::DELETE));
    }
}

#[tokio::test]
async fn a_compare_that_is_not_what_was_sent_makes_no_pull_request_and_leaves_the_branch() {
    let changes: Vec<Change> = vec![
        Box::new(|v| v["files"][0]["filename"] = json!("Other.toml")),
        Box::new(|v| {
            v["files"].as_array_mut().unwrap().pop();
        }),
        Box::new(|v| {
            let f = v["files"][0].clone();
            v["files"].as_array_mut().unwrap().push(f);
        }),
        Box::new(|v| v["files"][1]["additions"] = json!(3)),
        Box::new(|v| v["files"][1]["deletions"] = json!(1)),
        Box::new(|v| v["files"][0]["status"] = json!("added")),
        Box::new(|v| v["ahead_by"] = json!(2)),
        Box::new(|v| v["behind_by"] = json!(1)),
        Box::new(|v| v["total_commits"] = json!(2)),
        Box::new(|v| v["status"] = json!("diverged")),
    ];
    for change in changes {
        let mut a = happy(6);
        a.push(compare_with(change));
        let (r, rec) = run_bump(a).await;
        let e = r.unwrap_err();
        assert_eq!((e.step, e.kind), (BumpStep::Compare, BumpFailure::Mismatch));
        assert!(e.branch_left);
        assert_eq!(rec.seen().len(), 7, "no pull request");
    }
    for unread in [
        raw(500, "{}"),
        raw(404, "{}"),
        raw(200, "not json"),
        Err(SourceError::Unavailable("x".into())),
    ] {
        let mut a = happy(6);
        a.push(unread);
        let (r, rec) = run_bump(a).await;
        let e = r.unwrap_err();
        assert_eq!(
            (e.step, e.kind, e.branch_left),
            (BumpStep::Compare, BumpFailure::Unknown, true)
        );
        assert_eq!(rec.seen().len(), 7);
    }
}

#[tokio::test]
async fn a_pull_request_that_is_refused_or_unsure_leaves_the_branch_and_deletes_nothing() {
    let cases = vec![
        (raw(422, "{\"message\":\"x\"}"), BumpFailure::PrRefused),
        (raw(403, "{}"), BumpFailure::PrRefused),
        (raw(502, "{}"), BumpFailure::Unknown),
        (
            Err(SourceError::Unavailable("down".into())),
            BumpFailure::Unknown,
        ),
        (
            raw(
                201,
                &json!({"number": 0, "head": {"sha": new_commit()}, "base": {"ref": "main"}})
                    .to_string(),
            ),
            BumpFailure::Unknown,
        ),
        (
            raw(
                201,
                &json!({"number": 3, "head": {"sha": commit()}, "base": {"ref": "main"}})
                    .to_string(),
            ),
            BumpFailure::Unknown,
        ),
        (
            raw(
                201,
                &json!({"number": 3, "head": {"sha": new_commit()}, "base": {"ref": "dev"}})
                    .to_string(),
            ),
            BumpFailure::Unknown,
        ),
    ];
    for (answer, kind) in cases {
        let mut a = happy(7);
        a.push(answer);
        let (r, rec) = run_bump(a).await;
        let e = r.unwrap_err();
        assert_eq!(
            (e.step, e.kind, e.branch_left),
            (BumpStep::Pull, kind, true)
        );
        assert_eq!(e.bump_commit.as_deref(), Some(new_commit().as_str()));
        let seen = rec.seen();
        assert_eq!(seen.len(), 8);
        assert!(
            seen.iter()
                .all(|s| ![Method::PUT, Method::PATCH, Method::DELETE].contains(&s.method))
        );
    }
}

#[tokio::test]
async fn the_bump_token_request_fails_closed_before_any_write() {
    for status in [403u16, 404, 422] {
        let (r, rec) = run_bump(vec![raw(status, "{}")]).await;
        let e = r.unwrap_err();
        assert_eq!(
            (e.step, e.kind, e.status),
            (BumpStep::Token, BumpFailure::AppCannotBump, Some(status))
        );
        assert_eq!(rec.seen().len(), 1);
    }
    let (r, _) = run_bump(vec![raw(500, "{}")]).await;
    assert_eq!(r.unwrap_err().kind, BumpFailure::Unavailable);
    let (r, _) = run_bump(vec![Err(SourceError::Unavailable("x".into()))]).await;
    assert_eq!(r.unwrap_err().kind, BumpFailure::Unavailable);
    // Too wide: an extra permission, a missing one, or another repository.
    let wide = |change: fn(&mut Value)| {
        let mut v: Value = serde_json::from_str(
            &fixture("app/installations/bump-token.json")
                .replace("<INSTALLATION_TOKEN>", BUMP_TOKEN),
        )
        .unwrap();
        change(&mut v);
        raw(201, &v.to_string())
    };
    let answers: Vec<fn(&mut Value)> = vec![
        |v| v["permissions"]["administration"] = json!("write"),
        |v| v["permissions"]["contents"] = json!("read"),
        |v| {
            v["permissions"]
                .as_object_mut()
                .unwrap()
                .remove("pull_requests");
        },
        |v| v["repository_selection"] = json!("all"),
        |v| v["repositories"][0]["full_name"] = json!("NinjaGoldfinch/other"),
    ];
    for change in answers {
        let (r, rec) = run_bump(vec![wide(change)]).await;
        let e = r.unwrap_err();
        assert_eq!(
            (e.step, e.kind),
            (BumpStep::TokenScope, BumpFailure::TokenTooWide)
        );
        assert_eq!(rec.seen().len(), 1, "no write with a wide token");
    }
}

#[test]
fn the_bump_allow_list_is_exact() {
    let id = "ab".repeat(32);
    let id40 = "cd".repeat(20);
    let p = |rest: &str| format!("/repos/{REPO}/{rest}");
    for rest in ["git/blobs", "git/trees", "git/commits", "git/refs", "pulls"] {
        assert!(bump_route_allowed(&Method::POST, &p(rest), REPO), "{rest}");
        for m in [Method::PUT, Method::PATCH, Method::DELETE, Method::GET] {
            assert!(!bump_route_allowed(&m, &p(rest), REPO), "{m} {rest}");
        }
        // A query string on any route.
        assert!(!bump_route_allowed(
            &Method::POST,
            &p(&format!("{rest}?x=1")),
            REPO
        ));
    }
    let cmp = p(&format!("compare/{id}...{id}"));
    assert!(bump_route_allowed(&Method::GET, &cmp, REPO));
    assert!(bump_route_allowed(
        &Method::GET,
        &p(&format!("compare/{id40}...{id40}")),
        REPO
    ));
    assert!(!bump_route_allowed(&Method::POST, &cmp, REPO));
    assert!(!bump_route_allowed(
        &Method::GET,
        &format!("{cmp}?per_page=1"),
        REPO
    ));
    for bad in [
        format!("compare/main...{id}"),
        format!("compare/{id}...main"),
        format!("compare/abc...{id}"),
        format!("compare/{id40}...{id}"),
        format!("compare/{id}"),
    ] {
        assert!(!bump_route_allowed(&Method::GET, &p(&bad), REPO), "{bad}");
    }
    assert!(!bump_route_allowed(
        &Method::POST,
        &p("git/refs/heads/x"),
        REPO
    ));
    assert!(!bump_route_allowed(&Method::POST, &p("pulls/1"), REPO));
    assert!(!bump_route_allowed(&Method::PUT, &p("pulls/1/merge"), REPO));
    assert!(!bump_route_allowed(
        &Method::POST,
        &p("pulls/1/merge"),
        REPO
    ));
    assert!(!bump_route_allowed(&Method::POST, &p("git/tags"), REPO));
    assert!(!bump_route_allowed(&Method::PATCH, &p("releases/1"), REPO));
    assert!(!bump_route_allowed(&Method::GET, &p("contents/x"), REPO));
    // Another repository, and a bad name.
    assert!(!bump_route_allowed(
        &Method::POST,
        "/repos/NinjaGoldfinch/other/git/blobs",
        REPO
    ));
    assert!(!bump_route_allowed(&Method::POST, &p("git/blobs"), "bad"));
    // The contents list does not grow.
    assert!(!contents_route_allowed(
        &Method::POST,
        &p("git/blobs"),
        REPO
    ));
    assert!(!contents_route_allowed(&Method::POST, &p("pulls"), REPO));
    assert!(!contents_route_allowed(&Method::GET, &cmp, REPO));
}
