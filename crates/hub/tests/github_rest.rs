//! The real GitHub client's logic (P1-01), over an in-memory transport.
//!
//! The transport answers fixture bodies and planted answers and records every
//! path it is asked for. Nothing here opens a connection.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use hub::sources::SourceError;
use hub::sources::github::{CiState, DeploymentState, GitHub, ReleaseReads, StatusState};
use hub::sources::github_rest::{HttpAnswer, MAX_PAGES, RestGitHub, Transport};

const SECRET: &str = "SECRET-VALUE-1234";
const NEXT: &str = "https://api.github.com";

#[derive(Clone)]
struct Reply {
    status: u16,
    link: Option<String>,
    retry_after: Option<String>,
    remaining: Option<String>,
    reset: Option<String>,
    body: Vec<u8>,
}

fn reply(status: u16, body: impl AsRef<[u8]>) -> Reply {
    Reply {
        status,
        link: None,
        retry_after: None,
        remaining: None,
        reset: None,
        body: body.as_ref().to_vec(),
    }
}

impl Reply {
    fn link(mut self, link: &str) -> Self {
        self.link = Some(link.into());
        self
    }
}

fn fixture(rel: &str) -> Vec<u8> {
    fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/github")
            .join(rel),
    )
    .unwrap_or_else(|e| panic!("{rel}: {e}"))
}

type Handler = Box<dyn Fn(&str) -> Result<Reply, SourceError> + Send + Sync>;

/// Answers by path, and records the paths.
struct Mem {
    handler: Handler,
    seen: Mutex<Vec<String>>,
}

impl Mem {
    fn routes(routes: Vec<(&str, Reply)>) -> Self {
        let map: HashMap<String, Reply> = routes
            .into_iter()
            .map(|(p, r)| (p.to_string(), r))
            .collect();
        Self::with(move |path| {
            map.get(path)
                .cloned()
                .ok_or_else(|| SourceError::Unavailable(format!("no route {path}")))
        })
    }

    fn with(f: impl Fn(&str) -> Result<Reply, SourceError> + Send + Sync + 'static) -> Self {
        Self {
            handler: Box::new(f),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn one(r: Reply) -> Self {
        Self::with(move |_| Ok(r.clone()))
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

impl Transport for &Mem {
    async fn get(&self, path: &str) -> Result<HttpAnswer, SourceError> {
        assert!(path.starts_with('/'), "the transport gets a path: {path}");
        self.seen.lock().unwrap().push(path.to_string());
        let r = (self.handler)(path)?;
        Ok(HttpAnswer {
            status: r.status,
            link: r.link,
            retry_after: r.retry_after,
            ratelimit_remaining: r.remaining,
            ratelimit_reset: r.reset,
            body: r.body,
        })
    }
}

fn now() -> u64 {
    1_000
}

fn client(mem: &Mem) -> RestGitHub<&Mem> {
    RestGitHub::with_clock(mem, now)
}

fn runs(conclusion: &str) -> String {
    format!(
        r#"{{"total_count":1,"check_runs":[{{"name":"x","status":"completed","conclusion":"{conclusion}"}}]}}"#
    )
}

const RUNS_PATH: &str = "/repos/o/r/commits/main/check-runs?per_page=100";

fn no_secret(err: &SourceError) {
    let text = format!("{err} {err:?}");
    assert!(!text.contains(SECRET), "{text}");
    assert!(!text.contains("api.github.com"), "{text}");
    assert!(!text.contains("/repos/"), "{text}");
}

#[tokio::test]
async fn check_run_pages_are_joined_before_the_state_is_folded() {
    let page2 = "/repos/o/r/commits/main/check-runs?per_page=100&page=2";
    let mem = Mem::routes(vec![
        (
            RUNS_PATH,
            reply(200, runs("success")).link(&format!(
                "<{NEXT}{page2}>; rel=\"next\", <{NEXT}{page2}>; rel=\"last\""
            )),
        ),
        (page2, reply(200, runs("failure"))),
    ]);
    assert_eq!(
        client(&mem).ci_state("o/r", "main").await.unwrap(),
        CiState::Failing
    );
    assert_eq!(mem.seen(), [RUNS_PATH, page2]);

    let mem = Mem::one(reply(200, runs("success")));
    assert_eq!(
        client(&mem).ci_state("o/r", "main").await.unwrap(),
        CiState::Passing
    );
}

#[tokio::test]
async fn repositories_follow_the_link_header() {
    let first = fixture("installation/repositories.json");
    let page2 = "/installation/repositories?per_page=100&page=2";
    let mem = Mem::routes(vec![
        (
            "/installation/repositories?per_page=100",
            reply(200, first).link(&format!("<{NEXT}{page2}>; rel=\"next\"")),
        ),
        (
            page2,
            reply(
                200,
                r#"{"repositories":[{"full_name":"o/z","name":"z","default_branch":"main"}]}"#,
            ),
        ),
    ]);
    let repos = client(&mem).repos().await.unwrap();
    assert_eq!(repos.len(), 4);
    assert_eq!(repos[3].full_name, "o/z");
}

#[tokio::test]
async fn a_next_link_to_another_host_is_malformed_and_not_followed() {
    for link in [
        format!("<https://evil.example/{SECRET}>; rel=\"next\""),
        format!("<http://api.github.com/{SECRET}>; rel=\"next\""),
        format!("<https://api.github.com.evil.example/{SECRET}>; rel=\"next\""),
        format!("<{NEXT}/a b/{SECRET}>; rel=\"next\""),
        // The rest after the host's prefix begins with `/`: another host to a
        // URL parser, so it is not a path.
        format!("<{NEXT}//other.example/{SECRET}>; rel=\"next\""),
        format!("<{NEXT}//{SECRET}>; rel=\"next\""),
        format!("{SECRET}; rel=\"next\""),
    ] {
        let mem = Mem::one(reply(200, runs("success")).link(&link));
        let err = client(&mem).ci_state("o/r", "main").await.unwrap_err();
        assert!(
            matches!(err, SourceError::Malformed(_)),
            "{err:?} for {link}"
        );
        no_secret(&err);
        assert!(!format!("{err}").contains("evil"), "{err}");
        assert_eq!(mem.seen().len(), 1);
    }
    // A link with no next is the end of the list.
    let mem = Mem::one(reply(200, runs("success")).link("<https://evil.example/x>; rel=\"last\""));
    assert!(client(&mem).ci_state("o/r", "main").await.is_ok());
}

#[tokio::test]
async fn reaching_the_page_cap_is_an_error_and_not_a_short_list() {
    let mem = Mem::with(|path| {
        let n: usize = path
            .split("&page=")
            .nth(1)
            .map_or(1, |p| p.parse().unwrap())
            + 1;
        Ok(reply(200, runs("success")).link(&format!(
            "<{NEXT}/repos/o/r/commits/main/check-runs?per_page=100&page={n}>; rel=\"next\""
        )))
    });
    let err = client(&mem).ci_state("o/r", "main").await.unwrap_err();
    assert!(matches!(err, SourceError::Malformed(_)), "{err:?}");
    assert_eq!(mem.seen().len(), MAX_PAGES);

    // A list of exactly the cap, whose last page has no next link, is fine.
    let mem = Mem::with(|path| {
        let n: usize = path
            .split("&page=")
            .nth(1)
            .map_or(1, |p| p.parse().unwrap());
        let r = reply(200, runs("success"));
        Ok(if n < MAX_PAGES {
            r.link(&format!(
                "<{NEXT}/repos/o/r/commits/main/check-runs?per_page=100&page={}>; rel=\"next\"",
                n + 1
            ))
        } else {
            r
        })
    });
    assert_eq!(
        client(&mem).ci_state("o/r", "main").await.unwrap(),
        CiState::Passing
    );
}

#[tokio::test]
async fn a_next_link_that_points_back_is_malformed() {
    let mem =
        Mem::one(reply(200, runs("success")).link(&format!("<{NEXT}{RUNS_PATH}>; rel=\"next\"")));
    let err = client(&mem).ci_state("o/r", "main").await.unwrap_err();
    assert!(matches!(err, SourceError::Malformed(_)), "{err:?}");
    assert_eq!(mem.seen().len(), 1);
}

#[tokio::test]
async fn commit_statuses_are_paged_and_the_sha_comes_from_the_first_page() {
    let first = "/repos/o/r/commits/v1/status?per_page=100";
    let second = "/repos/o/r/commits/v1/status?per_page=100&page=2";
    let page = |sha: char, ctx: &str| {
        format!(
            r#"{{"sha":"{}","statuses":[{{"context":"{ctx}","state":"success","updated_at":"2026-12-01T00:00:00Z"}}]}}"#,
            sha.to_string().repeat(64)
        )
    };
    let mem = Mem::routes(vec![
        (
            first,
            reply(200, page('a', "staging/smoke")).link(&format!("<{NEXT}{second}>; rel=\"next\"")),
        ),
        (second, reply(200, page('b', "prod/deployed"))),
    ]);
    let s = client(&mem).ref_statuses("o/r", "v1").await.unwrap();
    assert_eq!(s.sha, "a".repeat(64));
    assert_eq!(s.get("staging/smoke").unwrap().state, StatusState::Success);
    assert!(s.get("prod/deployed").is_some());
}

#[tokio::test]
async fn a_missing_latest_release_is_none() {
    let mem = Mem::one(reply(404, format!("{{\"message\":\"{SECRET}\"}}")));
    assert_eq!(client(&mem).latest_release("o/r").await.unwrap(), None);
    assert_eq!(mem.seen(), ["/repos/o/r/releases/latest"]);
    let mem = Mem::one(reply(
        200,
        fixture("repos/NinjaGoldfinch/riot-proxy/releases/latest.json"),
    ));
    assert_eq!(
        client(&mem)
            .latest_release("o/r")
            .await
            .unwrap()
            .unwrap()
            .tag,
        "v2.13.0"
    );
    // A 404 is a refusal everywhere else.
    let mem = Mem::one(reply(404, "{}"));
    assert!(matches!(
        client(&mem).open_pulls("o/r").await,
        Err(SourceError::Refused(_))
    ));
}

#[tokio::test]
async fn rate_limit_answers_carry_the_wait() {
    let mut r = reply(429, "{}");
    r.retry_after = Some("30".into());
    let err = client(&Mem::one(r)).repos().await.unwrap_err();
    assert_eq!(
        err,
        SourceError::RateLimited {
            retry_after: Some(Duration::from_secs(30))
        }
    );

    let mut r = reply(403, "{}");
    r.remaining = Some("0".into());
    r.reset = Some("1120".into());
    let err = client(&Mem::one(r)).repos().await.unwrap_err();
    assert_eq!(
        err,
        SourceError::RateLimited {
            retry_after: Some(Duration::from_secs(120))
        }
    );

    let err = client(&Mem::one(reply(429, "{}")))
        .repos()
        .await
        .unwrap_err();
    assert_eq!(err, SourceError::RateLimited { retry_after: None });
}

#[tokio::test]
async fn statuses_map_to_refused_and_unavailable_with_the_code_only() {
    for (code, refused) in [
        (403, true),
        (404, true),
        (401, true),
        (422, true),
        (301, true),
        (302, true),
        (500, false),
        (502, false),
        (503, false),
        (600, false),
        (99, false),
    ] {
        let mem = Mem::one(reply(code, format!("{{\"message\":\"{SECRET}\"}}")));
        let err = client(&mem).open_pulls("o/r").await.unwrap_err();
        match (&err, refused) {
            (SourceError::Refused(m), true) | (SourceError::Unavailable(m), false) => {
                assert_eq!(m, &format!("HTTP {code} for pull requests"));
            }
            _ => panic!("{code}: {err:?}"),
        }
        no_secret(&err);
    }
}

#[tokio::test]
async fn no_error_holds_a_planted_secret() {
    let mut cases: Vec<Reply> = Vec::new();
    for code in [200, 403, 404, 429, 500] {
        let mut r = reply(code, format!("{{\"x\":\"{SECRET}\""));
        r.retry_after = Some(SECRET.into());
        r.remaining = Some(SECRET.into());
        r.reset = Some(SECRET.into());
        cases.push(r.link(&format!("<https://evil.example/{SECRET}>; rel=\"next\"")));
    }
    for r in cases {
        let mem = Mem::one(r);
        let g = client(&mem);
        for err in [
            g.repos().await.err(),
            g.ci_state("o/r", "main").await.err(),
            g.open_pulls("o/r").await.err(),
            g.latest_release("o/r").await.err(),
            g.deployments("o/r", "prod").await.err(),
            g.ref_statuses("o/r", "v1").await.err(),
            g.deployment_status("o/r", 1).await.err(),
            g.job("o/r", 1).await.err(),
        ]
        .into_iter()
        .flatten()
        {
            no_secret(&err);
        }
    }
    // The answer prints its status and length only.
    let mut r = reply(200, SECRET);
    r.link = Some(SECRET.into());
    let a = HttpAnswer {
        status: r.status,
        link: r.link,
        retry_after: Some(SECRET.into()),
        ratelimit_remaining: None,
        ratelimit_reset: None,
        body: r.body,
    };
    let text = format!("{a:?}");
    assert!(!text.contains(SECRET), "{text}");
    assert!(text.contains("200"));
}

#[tokio::test]
async fn a_transport_failure_passes_through() {
    let mem = Mem::with(|_| Err(SourceError::Unavailable("connection failed".into())));
    assert_eq!(
        client(&mem).repos().await.unwrap_err(),
        SourceError::Unavailable("connection failed".into())
    );
}

#[tokio::test]
async fn deployments_ask_for_one_environment_and_fifteen() {
    let mem = Mem::one(reply(
        200,
        fixture("repos/NinjaGoldfinch/riot-proxy/deployments/staging.json"),
    ));
    let d = client(&mem).deployments("o/r", "staging").await.unwrap();
    assert_eq!(d.len(), 2);
    assert_eq!(
        mem.seen(),
        ["/repos/o/r/deployments?environment=staging&per_page=15"]
    );
}

#[tokio::test]
async fn deployment_status_and_job_read_their_routes() {
    let statuses = fixture("repos/NinjaGoldfinch/riot-proxy/deployments/9002/statuses.json");
    let mem = Mem::one(reply(200, statuses));
    let s = client(&mem)
        .deployment_status("o/r", 9002)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(s.state, DeploymentState::Success);
    assert_eq!(
        mem.seen(),
        ["/repos/o/r/deployments/9002/statuses?per_page=1"]
    );
    let none = Mem::one(reply(200, "[]"));
    assert_eq!(
        client(&none).deployment_status("o/r", 1).await.unwrap(),
        None
    );

    let job = fixture("repos/NinjaGoldfinch/riot-proxy/actions/jobs/8002.json");
    let mem = Mem::one(reply(200, job));
    let j = client(&mem).job("o/r", 8002).await.unwrap();
    assert_eq!(j.version.as_deref(), Some("v2.13.0"));
    assert_eq!(mem.seen(), ["/repos/o/r/actions/jobs/8002"]);
}

#[tokio::test]
async fn a_bad_name_is_refused_before_any_request_and_not_echoed() {
    let mem = Mem::one(reply(200, "{}"));
    let g = client(&mem);
    for repo in [
        "", "o", "o/", "/r", "o/r/x", "../r", "o/..", "o/r?x", "o/r&x", "o/r#x", "o/r%2e", "o /r",
    ] {
        for r in [
            g.open_pulls(repo).await.map(drop),
            g.latest_release(repo).await.map(drop),
            g.deployments(repo, "prod").await.map(drop),
            g.deployment_status(repo, 1).await.map(drop),
            g.job(repo, 1).await.map(drop),
        ] {
            assert_eq!(
                r.unwrap_err(),
                SourceError::Refused("bad name".into()),
                "{repo:?}"
            );
        }
    }
    for git_ref in [
        "", "a/../b", "..", ".", "a//b", "/a", "a/", "a?b", "a&b", "a#b", "a%2e", "a b",
    ] {
        assert_eq!(
            g.ci_state("o/r", git_ref).await.unwrap_err(),
            SourceError::Refused("bad name".into()),
            "{git_ref:?}"
        );
        assert!(g.ref_statuses("o/r", git_ref).await.is_err());
    }
    for env in ["", "a/b", "..x?", "a?b", "a&b", "a#b", "a%2e", "a b"] {
        assert_eq!(
            g.deployments("o/r", env).await.unwrap_err(),
            SourceError::Refused("bad name".into()),
            "{env:?}"
        );
    }
    assert!(mem.seen().is_empty(), "{:?}", mem.seen());
    // Names with slashes in a ref are allowed (a branch such as `release/1`).
    let ok = Mem::one(reply(200, runs("success")));
    assert!(client(&ok).ci_state("o/r", "release/1.2_x-y").await.is_ok());
}

// ---- the release reads (P3-01) ----

const C40: &str = "0123456789abcdef0123456789abcdef01234567";

fn c64() -> String {
    "ab".repeat(32)
}

fn tags_body(names: &[&str]) -> String {
    let items: Vec<String> = names
        .iter()
        .map(|n| format!(r#"{{"name":"{n}","commit":{{"sha":"{C40}"}}}}"#))
        .collect();
    format!("[{}]", items.join(","))
}

#[tokio::test]
async fn tags_are_read_in_pages_of_one_hundred_and_joined() {
    let first = "/repos/o/r/tags?per_page=100";
    let page2 = "/repos/o/r/tags?per_page=100&page=2";
    let mem = Mem::routes(vec![
        (
            first,
            reply(200, tags_body(&["v1.0.0"])).link(&format!("<{NEXT}{page2}>; rel=\"next\"")),
        ),
        (page2, reply(200, tags_body(&["v1.1.0", "alpha"]))),
    ]);
    let tags = client(&mem).tags("o/r").await.unwrap();
    let names: Vec<&str> = tags.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["v1.0.0", "v1.1.0", "alpha"]);
    assert_eq!(tags[0].sha, C40);
    assert_eq!(mem.seen(), [first, page2]);
}

#[tokio::test]
async fn too_many_pages_of_tags_is_an_error_and_not_a_short_list() {
    let mem = Mem::with(|path| {
        let n: usize = path
            .split("&page=")
            .nth(1)
            .map_or(1, |p| p.parse().unwrap());
        Ok(reply(200, tags_body(&["v1.0.0"])).link(&format!(
            "<{NEXT}/repos/o/r/tags?per_page=100&page={}>; rel=\"next\"",
            n + 1
        )))
    });
    let err = client(&mem).tags("o/r").await.unwrap_err();
    assert!(matches!(err, SourceError::Malformed(_)), "{err:?}");
    assert_eq!(mem.seen().len(), MAX_PAGES);
}

#[tokio::test]
async fn compare_asks_for_one_path_with_the_default_branch_as_base() {
    let path = format!("/repos/o/r/compare/main...{C40}?per_page=1");
    let mem = Mem::routes(vec![(
        path.as_str(),
        reply(200, r#"{"status":"behind","ahead_by":0,"behind_by":3}"#),
    )]);
    let c = client(&mem).compare("o/r", "main", C40).await.unwrap();
    assert!(c.head_in_base());
    assert_eq!(mem.seen(), [path]);
}

#[tokio::test]
async fn check_runs_of_a_commit_are_read_in_pages_with_their_names() {
    let first = format!("/repos/o/r/commits/{C40}/check-runs?per_page=100");
    let page2 = format!("/repos/o/r/commits/{C40}/check-runs?per_page=100&page=2");
    let mem = Mem::routes(vec![
        (
            first.as_str(),
            reply(200, runs("success")).link(&format!("<{NEXT}{page2}>; rel=\"next\"")),
        ),
        (page2.as_str(), reply(200, runs("failure"))),
    ]);
    let got = client(&mem).check_runs("o/r", C40).await.unwrap();
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].name, "x");
    assert_eq!(got[1].conclusion.as_deref(), Some("failure"));
    assert_eq!(mem.seen(), [first, page2]);
}

#[tokio::test]
async fn a_branch_a_short_id_or_upper_case_is_refused_before_any_request() {
    let upper = C40.to_ascii_uppercase();
    let mem = Mem::one(reply(200, "{}"));
    let c = client(&mem);
    for bad in ["main", "0123abc", upper.as_str(), &C40[..39], ""] {
        assert!(matches!(
            c.compare("o/r", "main", bad).await,
            Err(SourceError::Refused(_))
        ));
        assert!(matches!(
            c.check_runs("o/r", bad).await,
            Err(SourceError::Refused(_))
        ));
    }
    for base in ["a..b", "..", "", "a b", "a/../b"] {
        assert!(matches!(
            c.compare("o/r", base, C40).await,
            Err(SourceError::Refused(_))
        ));
    }
    assert!(c.tags("bad").await.is_err());
    assert!(c.compare("bad", "main", C40).await.is_err());
    assert!(c.check_runs("bad", C40).await.is_err());
    assert!(mem.seen().is_empty());
}

#[tokio::test]
async fn a_compare_that_is_not_found_is_an_error_and_never_on_the_branch() {
    let mem = Mem::one(reply(404, format!("{{\"message\":\"{SECRET}\"}}")));
    let err = client(&mem)
        .compare("o/r", "main", &c64())
        .await
        .unwrap_err();
    assert!(matches!(err, SourceError::Refused(_)), "{err:?}");
    no_secret(&err);
}

#[tokio::test]
async fn each_compare_status_says_whether_the_commit_is_in_the_base() {
    for (status, ahead, want) in [
        ("behind", 0, true),
        ("identical", 0, true),
        ("behind", 1, false),
        ("ahead", 2, false),
        ("diverged", 2, false),
        ("brand-new", 0, false),
        ("", 0, false),
    ] {
        let body = format!(r#"{{"status":"{status}","ahead_by":{ahead},"behind_by":1}}"#);
        let mem = Mem::one(reply(200, body));
        let c = client(&mem).compare("o/r", "main", C40).await.unwrap();
        assert_eq!(c.head_in_base(), want, "{status} {ahead}");
    }
}

#[tokio::test]
async fn a_compare_without_its_counts_is_malformed() {
    for body in [
        r#"{"status":"behind","behind_by":1}"#,
        r#"{"status":"behind","ahead_by":0}"#,
        r#"{"ahead_by":0,"behind_by":1}"#,
    ] {
        let mem = Mem::one(reply(200, body));
        let err = client(&mem).compare("o/r", "main", C40).await.unwrap_err();
        assert!(matches!(err, SourceError::Malformed(_)), "{err:?}");
    }
}

// ---- one file at one commit (P3-02) ----

use hub::base64::encode_std;
use hub::sources::github::{FILE_MAX, FileAt};

fn file_body(data: &[u8]) -> String {
    let text = encode_std(data);
    let wrapped: Vec<&str> = text
        .as_bytes()
        .chunks(60)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect();
    let content = wrapped.join("\\n") + "\\n";
    format!(
        r#"{{"type":"file","encoding":"base64","size":{},"name":"x","path":"x","content":"{content}"}}"#,
        data.len()
    )
}

async fn read_one(body: impl AsRef<[u8]>) -> Result<FileAt, SourceError> {
    let mem = Mem::one(reply(200, body));
    client(&mem).file_at("o/r", "Cargo.toml", C40).await
}

fn malformed_without_body(r: Result<FileAt, SourceError>) {
    let err = r.unwrap_err();
    assert!(matches!(err, SourceError::Malformed(_)), "{err:?}");
    no_secret(&err);
}

#[tokio::test]
async fn file_at_asks_for_exactly_one_path_with_the_ref() {
    for (path, commit) in [
        ("Cargo.toml", C40.to_string()),
        ("Cargo.toml", c64()),
        ("crates/hub/Cargo.toml", c64()),
    ] {
        let mem = Mem::one(reply(200, file_body(b"x")));
        client(&mem).file_at("o/r", path, &commit).await.unwrap();
        assert_eq!(
            mem.seen(),
            [format!("/repos/o/r/contents/{path}?ref={commit}")]
        );
    }
}

#[tokio::test]
async fn file_at_decodes_content_wrapped_with_line_feeds_or_carriage_returns() {
    let data: Vec<u8> = (0..200u8).map(|i| b'a' + i % 26).collect();
    let body = file_body(&data);
    assert!(body.contains("\\n"));
    assert_eq!(read_one(&body).await.unwrap(), FileAt::Found(data.clone()));
    let crlf = body.replace("\\n", "\\r\\n");
    assert_eq!(read_one(&crlf).await.unwrap(), FileAt::Found(data));
}

#[tokio::test]
async fn file_at_refuses_a_bad_commit_before_any_request() {
    let mem = Mem::one(reply(200, file_body(b"x")));
    let c = client(&mem);
    let upper = C40.to_uppercase();
    for bad in [
        "main",
        "0123456",
        &upper,
        &C40[..39],
        &format!("{C40}0"),
        &c64()[..63],
        &format!("{}0", c64()),
        "",
    ] {
        let err = c.file_at("o/r", "Cargo.toml", bad).await.unwrap_err();
        assert!(matches!(err, SourceError::Refused(_)), "{err:?}");
        no_secret(&err);
    }
    assert!(mem.seen().is_empty());
}

#[tokio::test]
async fn file_at_refuses_a_bad_path_or_repo_before_any_request_and_does_not_echo_it() {
    let mem = Mem::one(reply(200, file_body(b"x")));
    let c = client(&mem);
    let long = "a".repeat(201);
    for bad in [
        "",
        "../x",
        "a/../b",
        "/Cargo.toml",
        "a//b",
        "./a",
        "a b",
        "a%2e",
        "a?ref=x",
        "a#b",
        "a\\b",
        "é",
        "a/",
        long.as_str(),
    ] {
        let err = c.file_at("o/r", bad, C40).await.unwrap_err();
        assert!(matches!(err, SourceError::Refused(_)), "{err:?}");
        let text = format!("{err} {err:?}");
        if !bad.is_empty() {
            assert!(!text.contains(bad), "{text}");
        }
    }
    assert!(c.file_at("bad", "Cargo.toml", C40).await.is_err());
    assert!(mem.seen().is_empty());
}

#[tokio::test]
async fn file_at_maps_statuses() {
    let mem = Mem::one(reply(404, format!("{{\"message\":\"{SECRET}\"}}")));
    assert_eq!(
        client(&mem).file_at("o/r", "Cargo.toml", C40).await,
        Ok(FileAt::Missing)
    );
    let mem = Mem::one(reply(403, format!("{{\"message\":\"{SECRET}\"}}")));
    let err = client(&mem)
        .file_at("o/r", "Cargo.toml", C40)
        .await
        .unwrap_err();
    assert!(matches!(err, SourceError::Refused(_)), "{err:?}");
    no_secret(&err);
    let mem = Mem::one(reply(500, "x"));
    let err = client(&mem)
        .file_at("o/r", "Cargo.toml", C40)
        .await
        .unwrap_err();
    assert!(matches!(err, SourceError::Unavailable(_)), "{err:?}");
}

#[tokio::test]
async fn file_at_reads_a_body_by_its_kind() {
    assert_eq!(read_one("[{\"type\":\"file\"}]").await, Ok(FileAt::Missing));
    assert_eq!(
        read_one(r#"["file","base64",1,"eA=="]"#).await,
        Ok(FileAt::Missing)
    );
    assert_eq!(read_one("[]").await, Ok(FileAt::Missing));
    for kind in ["symlink", "submodule", "dir"] {
        let body = format!(r#"{{"type":"{kind}","size":1,"encoding":"base64","content":"eA=="}}"#);
        assert_eq!(read_one(body).await, Ok(FileAt::Missing), "{kind}");
    }
    malformed_without_body(read_one(format!("\"{SECRET}\"")).await);
    malformed_without_body(read_one("12").await);
    malformed_without_body(read_one(format!("{{\"type\": \"{SECRET}")).await);
    malformed_without_body(read_one("").await);
}

#[tokio::test]
async fn file_at_wants_type_size_encoding_and_content() {
    let ok = |extra: &str| format!(r#"{{{extra}}}"#);
    for body in [
        ok(r#""size":1,"encoding":"base64","content":"eA==""#),
        ok(r#""type":"file","encoding":"base64","content":"eA==""#),
        ok(r#""type":"file","size":1,"encoding":"base64""#),
        ok(r#""type":"file","size":1,"content":"eA==""#),
        ok(r#""type":1,"size":1,"encoding":"base64","content":"eA==""#),
        ok(r#""type":"file","size":"1","encoding":"base64","content":"eA==""#),
        ok(r#""type":"file","size":-1,"encoding":"base64","content":"eA==""#),
        ok(r#""type":"file","size":1.5,"encoding":"base64","content":"eA==""#),
        ok(r#""type":"file","size":1,"encoding":"base64","content":5"#),
        ok(&format!(
            r#""type":"file","size":1,"encoding":"{SECRET}","content":"eA==""#
        )),
    ] {
        malformed_without_body(read_one(&body).await);
    }
}

#[tokio::test]
async fn file_at_is_too_large_by_size_or_encoding_whatever_the_content() {
    let over = FILE_MAX + 1;
    for body in [
        format!(r#"{{"type":"file","size":{over},"encoding":"base64","content":"eA=="}}"#),
        format!(r#"{{"type":"file","size":{over},"encoding":"base64","content":5}}"#),
        format!(r#"{{"type":"file","size":{over},"encoding":"none","content":""}}"#),
        r#"{"type":"file","size":3,"encoding":"none","content":""}"#.to_string(),
        r#"{"type":"file","size":3,"encoding":"none"}"#.to_string(),
    ] {
        assert_eq!(read_one(&body).await, Ok(FileAt::TooLarge), "{body}");
    }
    // The cap itself is allowed, and decoded bytes are what size counts.
    let full = vec![b'x'; FILE_MAX];
    assert_eq!(
        read_one(file_body(&full)).await,
        Ok(FileAt::Found(full.clone()))
    );
}

#[tokio::test]
async fn file_at_is_malformed_on_a_bad_decode_or_a_size_that_differs() {
    // A space stays and makes the decode fail.
    malformed_without_body(
        read_one(r#"{"type":"file","size":1,"encoding":"base64","content":"eA ="}"#).await,
    );
    malformed_without_body(
        read_one(r#"{"type":"file","size":1,"encoding":"base64","content":"eA=\t="}"#).await,
    );
    malformed_without_body(
        read_one(r#"{"type":"file","size":1,"encoding":"base64","content":"!!!!"}"#).await,
    );
    malformed_without_body(
        read_one(r#"{"type":"file","size":2,"encoding":"base64","content":"eA=="}"#).await,
    );
    malformed_without_body(
        read_one(r#"{"type":"file","size":0,"encoding":"base64","content":"eA=="}"#).await,
    );
}

#[tokio::test]
async fn file_at_reads_the_fixtures() {
    let body = fixture(&format!(
        "repos/NinjaGoldfinch/riot-proxy/contents/{}/Cargo.toml.json",
        "a1".repeat(32)
    ));
    let FileAt::Found(bytes) = read_one(body).await.unwrap() else {
        panic!("not found");
    };
    assert!(String::from_utf8(bytes).unwrap().contains("2.14.0"));
}

#[test]
fn an_all_string_array_is_never_a_found_file() {
    let body = br#"["file","base64","1","eA=="]"#;
    let parsed = hub::sources::github::parse_file_contents(body);
    assert!(
        !matches!(parsed, Ok(hub::sources::github::FileAt::Found(..))),
        "{parsed:?}"
    );
}

#[test]
fn the_release_page_parsers_read_the_recorded_shapes() {
    use hub::sources::github::{
        parse_branch_commit, parse_commits_since, parse_default_branch, parse_gh_release,
        parse_tag_ref,
    };
    let root = hub::sources::fake::fixtures_dir().join("github/repos/NinjaGoldfinch/riot-proxy");
    let read = |rel: &str| fs::read(root.join(rel)).unwrap();
    assert_eq!(parse_default_branch(&read("repo.json")).unwrap(), "main");
    assert_eq!(
        parse_branch_commit(&read("branches/main.json")).unwrap(),
        "a1".repeat(32)
    );
    assert!(parse_branch_commit(br#"{"commit":{"sha":"main"}}"#).is_err());
    assert!(parse_default_branch(b"{}").is_err());
    let name = format!("commits-since/v2.13.0...{}.json", "a1".repeat(32));
    let since = parse_commits_since(&read(&name)).unwrap();
    assert_eq!((since.total, since.commits.len()), (2, 2));
    assert_eq!(since.commits[1].title, "Fix the other thing");
    assert!(parse_commits_since(b"{}").is_err());
    let rel = parse_gh_release(&read("releases/tags/v2.13.0.json")).unwrap();
    assert_eq!(
        (rel.id, rel.tag_name.as_str(), rel.draft),
        (555_001, "v2.13.0", false)
    );
    assert_eq!(
        parse_gh_release(br#"{"id":1,"tag_name":"v1","draft":true,"body":null}"#)
            .unwrap()
            .body,
        ""
    );
    assert!(parse_gh_release(br#"{"id":"1","tag_name":"v1","draft":true}"#).is_err());
    let r = parse_tag_ref(&read("git/ref/tags/v2.13.0.json")).unwrap();
    assert_eq!((r.sha, r.kind), ("d4".repeat(32), "tag".to_string()));
}

#[tokio::test]
async fn a_shared_transport_answers_the_same_as_the_plain_one() {
    let first = "/repos/o/r/tags?per_page=100";
    let mem = Mem::routes(vec![(first, reply(200, tags_body(&["v1.0.0", "v1.1.0"])))]);
    let plain = client(&mem).tags("o/r").await.unwrap();
    let shared = RestGitHub::with_clock(std::sync::Arc::new(&mem), now)
        .tags("o/r")
        .await
        .unwrap();
    assert_eq!(plain, shared);
    assert_eq!(mem.seen(), [first, first]);
}

// ---- the follow's reads (P3-04) ----

#[tokio::test]
async fn the_run_list_of_a_pushed_commit_is_one_fixed_path_and_is_parsed() {
    let sha = "d".repeat(40);
    let path = format!(
        "/repos/o/r/actions/workflows/release.yml/runs?event=push&head_sha={sha}&per_page=20"
    );
    let body = fixture(&format!(
        "repos/NinjaGoldfinch/riot-proxy/actions/workflows/release.yml/runs/{sha}.json"
    ));
    let mem = Mem::routes(vec![(path.as_str(), reply(200, body))]);
    let runs = client(&mem)
        .workflow_runs("o/r", "release.yml", &sha)
        .await
        .unwrap();
    assert_eq!(mem.seen(), [path]);
    assert_eq!(runs.len(), 1);
    assert_eq!(
        (
            runs[0].id,
            runs[0].event.as_str(),
            runs[0].head_branch.as_deref()
        ),
        (9004, "push", Some("v2.14.0"))
    );
}

#[tokio::test]
async fn a_run_list_with_a_bad_name_or_commit_is_refused_before_any_request() {
    let mem = Mem::one(reply(200, r#"{"workflow_runs":[]}"#));
    let c = client(&mem);
    let sha = "a".repeat(40);
    for (repo, wf, commit) in [
        ("o/r", "../x.yml", sha.as_str()),
        ("o/r", "x.sh", sha.as_str()),
        ("o/r", ".yml", sha.as_str()),
        ("o/r", "a/b.yml", sha.as_str()),
        ("o/r", "release.yml", "abc"),
        ("o/r", "release.yml", "main"),
        ("o", "release.yml", sha.as_str()),
    ] {
        assert!(
            c.workflow_runs(repo, wf, commit).await.is_err(),
            "{wf} {commit}"
        );
    }
    assert!(mem.seen().is_empty());
    // A 64-character id is a full commit id too.
    let long = "2".repeat(64);
    assert!(c.workflow_runs("o/r", "ci.yaml", &long).await.is_ok());
}

#[test]
fn run_lists_drop_entries_without_an_id() {
    use hub::sources::github::parse_workflow_runs;
    let runs = parse_workflow_runs(
        br#"{"workflow_runs":[{"status":"queued"},{"id":5,"status":"queued","conclusion":null,"event":"push","head_sha":"x","head_branch":null}]}"#,
    )
    .unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].id, 5);
    assert_eq!(runs[0].conclusion, None);
    assert_eq!(runs[0].head_branch, None);
    assert!(parse_workflow_runs(b"{}").is_err());
    assert!(parse_workflow_runs(b"[]").is_err());
}

#[test]
fn release_assets_are_names_only_cut_at_twenty() {
    use hub::sources::github::parse_gh_release;
    let root = hub::sources::fake::fixtures_dir().join("github/repos/NinjaGoldfinch/riot-proxy");
    let read = |rel: &str| fs::read(root.join(rel)).unwrap();
    let ok = parse_gh_release(&read("releases/tags/v2.14.0.json")).unwrap();
    assert_eq!(ok.assets.len(), 3);
    assert!(!ok.assets_cut && !ok.draft);
    assert!(
        parse_gh_release(&read("releases/tags/v2.14.0-draft.json"))
            .unwrap()
            .draft
    );
    assert!(
        parse_gh_release(&read("releases/tags/v2.14.0-bare.json"))
            .unwrap()
            .assets
            .is_empty()
    );
    // No `assets` key at all is none.
    assert!(
        parse_gh_release(br#"{"id":1,"tag_name":"v1","draft":false}"#)
            .unwrap()
            .assets
            .is_empty()
    );
    let many: Vec<String> = (0..25).map(|i| format!(r#"{{"name":"f{i}"}}"#)).collect();
    let body = format!(
        r#"{{"id":1,"tag_name":"v1","draft":false,"assets":[{}]}}"#,
        many.join(",")
    );
    let r = parse_gh_release(body.as_bytes()).unwrap();
    assert_eq!(r.assets.len(), 20);
    assert!(r.assets_cut);
    let long = format!(
        r#"{{"id":1,"tag_name":"v1","draft":false,"assets":[{{"name":"{}"}}]}}"#,
        "n".repeat(300)
    );
    let r = parse_gh_release(long.as_bytes()).unwrap();
    assert_eq!(r.assets[0].chars().count(), 100);
}

#[test]
fn the_bump_pull_request_body_names_the_release_and_deploy_page() {
    let version = hub::release_rules::Version {
        major: 0,
        minor: 4,
        patch: 2,
    };
    let body = hub::sources::github_rest::pull_body(
        &version,
        "release-bump/v0.4.2",
        "main",
        &["Cargo.toml", "Cargo.lock"],
    );
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        v["body"],
        "Opened from the Release and deploy page of ninja-admin. It changes only the version: Cargo.toml, Cargo.lock."
    );
}
