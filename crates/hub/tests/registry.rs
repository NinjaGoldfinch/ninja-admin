//! The service registry (P1-04, box 1): `[[service]]` tables in the config.

use std::path::Path;

use hub::config::Config;
use hub::registry::{AdminUrl, AdminUrlError, Route, service_repos, service_token_var};
use hub::release_rules::TagPattern;

const BASE: &str = "[server]\nlisten = \"127.0.0.1:1\"\nadmin_listen = \"127.0.0.1:2\"\n[storage]\ndatabase = \"x.db\"\n";
const MARKER: &str = "marker-value-zq7";

fn parse(extra: &str) -> Result<Config, String> {
    Config::parse(&format!("{BASE}{extra}"), "test.toml")
}

fn service(fields: &str) -> String {
    format!("\n[[service]]\n{fields}\n")
}

fn no_echo(err: &str) {
    assert!(!err.contains(MARKER), "{err}");
}

#[test]
fn two_services_parse_and_the_one_without_admin_url_is_listed() {
    let c = parse(&format!(
        "{}{}",
        service(
            "name = \"riot-proxy\"\nrepo = \"NinjaGoldfinch/riot-proxy\"\ningest_host = \"ngf-prod-syd1\"\ndeploy = { workflow = \"deploy.yml\", environments = [\"staging\", \"prod\"] }"
        ),
        service(
            "name = \"other\"\nrepo = \"NinjaGoldfinch/other\"\nadmin_url = \"http://other:9000/admin/v1\""
        )
    ))
    .unwrap();
    assert_eq!(c.services.len(), 2);
    assert_eq!(c.services[0].name, "riot-proxy");
    assert!(c.services[0].admin_url.is_none());
    assert!(c.services[1].admin_url.is_some());
}

#[test]
fn a_config_with_no_service_has_an_empty_registry() {
    assert!(parse("").unwrap().services.is_empty());
}

#[test]
fn the_example_services_file_validates_inside_a_config() {
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/services.example.toml"),
    )
    .unwrap();
    let c = parse(&text).unwrap();
    assert_eq!(c.services[0].name, "riot-proxy");
}

#[test]
fn an_unknown_service_key_is_named_and_its_value_is_not_echoed() {
    let err = parse(&service(&format!(
        "name = \"a\"\nrepo = \"o/a\"\ntoken = \"{MARKER}\""
    )))
    .unwrap_err();
    assert!(err.contains("token"), "{err}");
    no_echo(&err);
    let err = parse(&service(&format!(
        "name = \"a\"\nrepo = \"o/a\"\ndeploy = {{ workflow = \"d.yml\", environments = [\"p\"], extra = \"{MARKER}\" }}"
    )))
    .unwrap_err();
    assert!(err.contains("extra"), "{err}");
    no_echo(&err);
}

#[test]
fn a_bad_name_is_named_by_position_and_never_echoed() {
    let ok = service("name = \"first\"\nrepo = \"o/a\"");
    let bad = service(&format!("name = \"Bad-{MARKER}\"\nrepo = \"o/a\""));
    let err = parse(&format!("{ok}{bad}")).unwrap_err();
    assert!(err.contains("service 2"), "{err}");
    no_echo(&err);
    for name in ["", "1a", "a_b", "a b", &"a".repeat(64)] {
        let err = parse(&service(&format!("name = \"{name}\"\nrepo = \"o/a\""))).unwrap_err();
        assert!(err.contains("service 1"), "{err}");
    }
}

#[test]
fn a_duplicate_name_is_refused() {
    let one = service("name = \"a\"\nrepo = \"o/a\"");
    let err = parse(&format!("{one}{one}")).unwrap_err();
    assert!(err.contains("service a"), "{err}");
}

#[test]
fn a_bad_repo_is_refused_with_the_same_rule_as_the_github_client() {
    for repo in [
        "noslash", "a/b/c", "/b", "a/", "./b", "a/..", "a b/c", MARKER,
    ] {
        let err = parse(&service(&format!("name = \"a\"\nrepo = \"{repo}\""))).unwrap_err();
        assert!(err.contains("repo"), "{err}");
        no_echo(&err);
    }
    parse(&service("name = \"a\"\nrepo = \"Own_er/na.me-1\"")).unwrap();
}

#[test]
fn a_bad_ingest_host_is_refused() {
    for host in [
        "",
        ".",
        "..",
        "a/b",
        "a b",
        "é",
        &format!("{MARKER}/"),
        &"a".repeat(254),
    ] {
        let err = parse(&service(&format!(
            "name = \"a\"\nrepo = \"o/a\"\ningest_host = \"{host}\""
        )))
        .unwrap_err();
        assert!(err.contains("ingest_host"), "{err}");
        no_echo(&err);
    }
    parse(&service(
        "name = \"a\"\nrepo = \"o/a\"\ningest_host = \"ngf-prod-syd1.example\"",
    ))
    .unwrap();
}

#[test]
fn a_bad_deploy_is_refused() {
    let deploy = |d: &str| {
        parse(&service(&format!(
            "name = \"a\"\nrepo = \"o/a\"\ndeploy = {d}"
        )))
    };
    for d in [
        format!("{{ workflow = \"{MARKER}\", environments = [\"p\"] }}"),
        "{ workflow = \"a/b.yml\", environments = [\"p\"] }".into(),
        "{ workflow = \".yml\", environments = [\"p\"] }".into(),
        "{ workflow = \"d.yml\", environments = [] }".into(),
        "{ workflow = \"d.yml\", environments = [\"p\", \"p\"] }".into(),
        format!("{{ workflow = \"d.yml\", environments = [\"{MARKER}/x\"] }}"),
        "{ workflow = \"d.yml\", environments = [\"\"] }".into(),
    ] {
        let err = deploy(&d).unwrap_err();
        assert!(err.contains("deploy"), "{err}");
        no_echo(&err);
    }
    deploy("{ workflow = \"d.yaml\", environments = [\"p.1\", \"s_2\"] }").unwrap();
}

#[test]
fn a_bad_admin_url_is_refused_and_never_echoed() {
    for url in [
        format!("http://user:{MARKER}@host/admin/v1"),
        format!("ftp://{MARKER}/admin/v1"),
        format!("http://host/admin/v1?x={MARKER}"),
        format!("http://host/admin/v1#{MARKER}"),
        format!("http://host/{MARKER}"),
        format!("http://hôst-{MARKER}/admin/v1"),
        "http://0x08080808/admin/v1".to_string(),
    ] {
        let err = parse(&service(&format!(
            "name = \"a\"\nrepo = \"o/a\"\nadmin_url = \"{url}\""
        )))
        .unwrap_err();
        assert!(err.contains("admin_url"), "{err}");
        no_echo(&err);
    }
}

fn bad(url: &str) -> AdminUrlError {
    AdminUrl::parse(url).unwrap_err()
}

#[test]
fn numeric_looking_host_names_are_refused() {
    use AdminUrlError::Host;
    for url in [
        "http://0x08080808/admin/v1",
        "http://0x7f000001/admin/v1",
        "http://0x8.0x8.0x8.0x8/admin/v1",
        "http://1host/admin/v1",
        "http://0x/admin/v1",
        "https://0x08080808/admin/v1",
        "http://134744072/admin/v1",
        "http://010.010.010.010/admin/v1",
        "http://8.8.2056/admin/v1",
    ] {
        assert_eq!(bad(url), Host, "{url}");
    }
    for ok in [
        "http://machine/admin/v1",
        "http://localhost:3000/admin/v1",
        "http://host.tail1234.ts.net/admin/v1",
        "http://1host.tail1234.ts.net/admin/v1",
        "https://1host.example.com/admin/v1",
    ] {
        AdminUrl::parse(ok).unwrap_or_else(|e| panic!("{ok}: {e}"));
    }
}

#[test]
fn admin_url_checks_the_text_itself() {
    use AdminUrlError::*;
    // What a lenient URL parser lets through.
    assert_eq!(bad("http://user:pw@host/admin/v1"), Characters);
    assert_eq!(bad("http://host/admin/v1#frag"), Characters);
    assert_eq!(bad("http://host/admin/v1?x=1"), Characters);
    assert_eq!(bad("http://host:/admin/v1"), Port);
    assert_eq!(bad("http://host:99999/admin/v1"), Port);
    assert_eq!(bad("http://host:65536/admin/v1"), Port);
    assert_eq!(bad("http://host:0/admin/v1"), Port);
    assert_eq!(bad("http://host:1x/admin/v1"), Port);
    assert_eq!(bad("//host/admin/v1"), Scheme);
    assert_eq!(bad("HTTP://host/admin/v1"), Scheme);
    assert_eq!(bad("Http://host/admin/v1"), Scheme);
    assert_eq!(bad("http://Host/admin/v1"), Host);
    assert_eq!(bad("http://host/a/../admin/v1"), Path);
    assert_eq!(bad("http://host//admin/v1"), Path);
    assert_eq!(bad("http://host/%2e%2e/admin/v1"), Characters);
    assert_eq!(bad("http://host\\admin/v1"), Characters);
    assert_eq!(bad("http://host /admin/v1"), Characters);
    assert_eq!(bad("http://host/admin/v1 "), Characters);
    assert_eq!(bad("http://host/admin/v1//"), Path);
    assert_eq!(bad("http://host/admin/v2"), Path);
    assert_eq!(bad("http://host/admin/v1/x"), Path);
    assert_eq!(bad("http://host"), Path);
    assert_eq!(bad("http:///admin/v1"), Host);
    assert_eq!(bad("https://a..b/admin/v1"), Host);
    assert_eq!(bad("https://-a.example/admin/v1"), Host);
    assert_eq!(bad("https://1.2.3/admin/v1"), Host);
    assert_eq!(bad("https://[::1/admin/v1"), Host);
    assert_eq!(bad("https://[nope]/admin/v1"), Host);
    assert_eq!(bad("https://[::1]x/admin/v1"), Host);
    assert_eq!(bad("https://a:1:2/admin/v1"), Port);
    assert_eq!(bad("http://ünï/admin/v1"), Characters);
}

#[test]
fn admin_url_builds_each_url_from_its_parts() {
    let url = |t: &str, r| AdminUrl::parse(t).unwrap().join(r).unwrap().to_string();
    assert_eq!(
        url("http://riot-proxy:9000/admin/v1", Route::Manifest),
        "http://riot-proxy:9000/admin/v1/manifest"
    );
    // One trailing slash is dropped.
    assert_eq!(
        url("https://svc.example.com/admin/v1/", Route::Status),
        "https://svc.example.com/admin/v1/status"
    );
    assert_eq!(
        url("http://100.64.0.7:65535/admin/v1", Route::Metrics),
        "http://100.64.0.7:65535/admin/v1/metrics"
    );
    // An IPv6 host keeps its brackets.
    assert_eq!(
        url("http://[::1]:8081/admin/v1", Route::Status),
        "http://[::1]:8081/admin/v1/status"
    );
    assert_eq!(
        url("https://[2001:db8::1]/admin/v1", Route::Status),
        "https://[2001:db8::1]/admin/v1/status"
    );
    // The built URL has the scheme and the authority that were checked.
    let parsed = AdminUrl::parse("https://svc.example.com:8443/admin/v1").unwrap();
    let uri = parsed.join(Route::Status).unwrap();
    assert_eq!(uri.scheme_str(), Some("https"));
    assert_eq!(uri.authority().unwrap().as_str(), parsed.authority());
    assert!(parsed.is_https());
}

#[test]
fn plain_http_is_for_the_tailnet_and_this_machine_only() {
    for ok in [
        "http://100.64.0.1/admin/v1",
        "http://100.127.255.254/admin/v1",
        "http://127.0.0.1/admin/v1",
        "http://127.5.5.5:8080/admin/v1",
        "http://[::1]/admin/v1",
        "http://[fd7a:115c:a1e0::1]/admin/v1",
        "http://[fd7a:115c:a1e0:ab12:1:2:3:4]:9/admin/v1",
        "http://host.tail1234.ts.net/admin/v1",
        "http://machine/admin/v1",
        "http://localhost:3000/admin/v1",
    ] {
        AdminUrl::parse(ok).unwrap_or_else(|e| panic!("{ok}: {e}"));
    }
    for refused in [
        "http://100.63.255.255/admin/v1",
        "http://100.128.0.0/admin/v1",
        "http://10.0.0.1/admin/v1",
        "http://192.168.1.1/admin/v1",
        "http://8.8.8.8/admin/v1",
        "http://[fd7a:115c:a1e1::1]/admin/v1",
        "http://[2001:db8::1]/admin/v1",
        "http://example.com/admin/v1",
        "http://evil-ts.net/admin/v1",
        "http://a.ts.net.example.com/admin/v1",
    ] {
        assert_eq!(bad(refused), AdminUrlError::PlainHttp, "{refused}");
    }
    // The text says what to do, and holds no value.
    let text = AdminUrlError::PlainHttp.to_string();
    assert!(text.contains("https") && text.contains("tailnet"), "{text}");
    // `https` may name any host.
    AdminUrl::parse("https://example.com/admin/v1").unwrap();
    AdminUrl::parse("https://8.8.8.8:443/admin/v1").unwrap();
}

#[test]
fn admin_url_debug_and_display_print_no_path() {
    let u = AdminUrl::parse("http://riot-proxy:9000/admin/v1").unwrap();
    assert_eq!(u.to_string(), "http://riot-proxy:9000");
    let debug = format!("{u:?}");
    assert!(!debug.contains("admin"), "{debug}");
    assert!(debug.contains("riot-proxy:9000"), "{debug}");
}

#[test]
fn service_repos_merges_environments_by_repository_in_first_seen_order() {
    let c = parse(&format!(
        "{}{}{}{}",
        service(
            "name = \"web\"\nrepo = \"o/shared\"\ndeploy = { workflow = \"d.yml\", environments = [\"staging\", \"prod\"] }"
        ),
        service("name = \"solo\"\nrepo = \"o/solo\""),
        service(
            "name = \"worker\"\nrepo = \"o/shared\"\ndeploy = { workflow = \"d.yml\", environments = [\"prod\", \"canary\"] }"
        ),
        service("name = \"bare\"\nrepo = \"o/shared\"")
    ))
    .unwrap();
    let repos = service_repos(&c.services);
    assert_eq!(repos.len(), 2);
    assert_eq!(repos[0].name, "web");
    assert_eq!(repos[0].repo, "o/shared");
    assert_eq!(repos[0].environments, ["staging", "prod", "canary"]);
    assert_eq!(repos[1].repo, "o/solo");
    assert!(repos[1].environments.is_empty());
}

#[test]
fn the_token_variable_is_the_upper_cased_name() {
    assert_eq!(
        service_token_var("riot-proxy"),
        "NINJA_ADMIN_HUB_SERVICE_READ_TOKEN_RIOT_PROXY"
    );
    assert_eq!(
        service_token_var("a1"),
        "NINJA_ADMIN_HUB_SERVICE_READ_TOKEN_A1"
    );
}

// ---- P1-06: the AdminUrl results are pinned, and IngestUrl ----

#[test]
fn the_error_of_each_bad_admin_url_is_pinned() {
    use AdminUrlError::{Characters, Host, Path, PlainHttp, Port, Scheme};
    for (url, want) in [
        ("http://bad_host", Path),
        ("http://host:0", Path),
        ("http://host:99999", Path),
        ("https://host", Path),
        ("http://0x7f000001/admin/v1", Host),
        ("http://Host/admin/v1", Host),
        ("http://example.com/admin/v1", PlainHttp),
        ("ftp://host/admin/v1", Scheme),
        ("HTTP://host/admin/v1", Scheme),
        ("http://host/admin/v1?x=1", Characters),
        ("http://user@host/admin/v1", Characters),
        ("http://host /admin/v1", Characters),
        ("http://host/admin", Path),
        ("http://host:0/admin/v1", Port),
        ("http://host:99999/admin/v1", Port),
    ] {
        assert_eq!(bad(url), want, "{url}");
    }
}

mod ingest_url {
    use hub::config::Config;
    use hub::registry::{IngestPath, IngestUrl, IngestUrlError};

    const BASE: &str = "[server]\nlisten = \"127.0.0.1:1\"\nadmin_listen = \"127.0.0.1:2\"\n[storage]\ndatabase = \"x.db\"\n";
    const MARKER: &str = "marker-value-zq7";

    fn bad(url: &str) -> IngestUrlError {
        IngestUrl::parse(url).unwrap_err()
    }

    #[test]
    fn tailnet_and_https_urls_are_accepted() {
        for ok in [
            "http://ingest:9091",
            "http://ingest:9091/",
            "http://ingest",
            "http://ingest.tail1234.ts.net:9091",
            "http://100.64.0.7:9091",
            "http://100.127.255.255",
            "http://127.0.0.1:9091",
            "http://[::1]:9091",
            "http://[fd7a:115c:a1e0::1]:9091",
            "https://ingest.example.com",
            "https://ingest.example.com:8443/",
        ] {
            IngestUrl::parse(ok).unwrap_or_else(|e| panic!("{ok}: {e}"));
        }
    }

    #[test]
    fn each_bad_url_gets_its_own_error() {
        use IngestUrlError::{Characters, Host, Path, PlainHttp, Port, Scheme};
        for (url, want) in [
            ("http://ingest.example.com", PlainHttp),
            ("http://8.8.8.8:9091", PlainHttp),
            ("http://100.128.0.1", PlainHttp),
            ("http://1234", Host),
            ("http://0x7f000001", Host),
            ("http://0x08080808:9091", Host),
            ("http://134744072", Host),
            ("http://ingest/hosts", Path),
            ("http://ingest/admin/v1", Path),
            ("http://ingest//", Path),
            ("http://user@ingest", Characters),
            ("http://ingest?x=1", Characters),
            ("http://ingest/#f", Characters),
            ("http://ingest%2f", Characters),
            ("http://ingest name", Characters),
            ("ftp://ingest", Scheme),
            ("ingest:9091", Scheme),
            ("HTTP://ingest", Scheme),
            ("http://ingest:0", Port),
            ("http://ingest:99999", Port),
            ("http://ingest:80a", Port),
            ("http://Ingest", Host),
            ("http://", Host),
        ] {
            assert_eq!(bad(url), want, "{url}");
        }
    }

    #[test]
    fn the_url_is_kept_as_parts_and_never_prints_a_path() {
        let u = IngestUrl::parse("http://ingest:9091/").unwrap();
        assert_eq!(u.to_string(), "http://ingest:9091");
        assert_eq!(format!("{u:?}"), "IngestUrl(http://ingest:9091)");
        assert!(!u.is_https());
        assert_eq!(u.authority(), "ingest:9091");
        let v = IngestUrl::parse("https://[fd7a:115c:a1e0::1]").unwrap();
        assert_eq!(v.authority(), "[fd7a:115c:a1e0::1]");
        assert!(v.is_https());
    }

    #[test]
    fn only_three_shapes_are_joined() {
        let u = IngestUrl::parse("http://ingest:9091").unwrap();
        let uri = |p| u.join(p).unwrap().to_string();
        assert_eq!(uri(IngestPath::Hosts), "http://ingest:9091/hosts");
        assert_eq!(
            uri(IngestPath::Stats("ngf-1.x")),
            "http://ingest:9091/hosts/ngf-1.x/stats"
        );
        assert_eq!(
            uri(IngestPath::Alerts("h")),
            "http://ingest:9091/hosts/h/alerts?limit=100"
        );
        assert_eq!(hub::registry::ALERT_LIMIT, 100);
        for host in [
            "", ".", "..", "a/b", "a%2fb", "a?b", "a#b", "a b", "a_b", "h\n",
        ] {
            assert!(u.join(IngestPath::Stats(host)).is_err(), "{host:?}");
            assert!(u.join(IngestPath::Alerts(host)).is_err(), "{host:?}");
        }
    }

    fn parse(extra: &str) -> Result<Config, String> {
        Config::parse(&format!("{BASE}{extra}"), "test.toml")
    }

    #[test]
    fn the_ingest_table_is_optional_and_checked() {
        assert!(parse("").unwrap().ingest.is_none());
        let c = parse("[ingest]\nurl = \"http://ingest:9091\"\n").unwrap();
        assert_eq!(c.ingest.unwrap().url.to_string(), "http://ingest:9091");
    }

    #[test]
    fn no_error_echoes_the_value() {
        for url in [
            format!("http://{MARKER}.example.com"),
            format!("http://{MARKER}/path"),
            format!("http://{MARKER}:99999"),
            format!("http://user@{MARKER}"),
            format!("ftp://{MARKER}"),
            format!("http://{MARKER}?q=1"),
        ] {
            let err = parse(&format!("[ingest]\nurl = \"{url}\"\n")).unwrap_err();
            assert!(err.contains("ingest.url"), "{err}");
            assert!(!err.contains(MARKER), "{err}");
        }
    }

    #[test]
    fn another_key_in_the_table_is_refused_without_its_value() {
        let err = parse(&format!(
            "[ingest]\nurl = \"http://ingest\"\ntoken = \"{MARKER}\"\n"
        ))
        .unwrap_err();
        assert!(err.contains("token"), "{err}");
        assert!(!err.contains(MARKER), "{err}");
        let err = parse("[ingest]\n").unwrap_err();
        assert!(err.contains("url"), "{err}");
    }
}

// ---- the release table (P3-01) ----

fn release(table: &str) -> Result<Config, String> {
    parse(&service(&format!(
        "name = \"a\"\nrepo = \"o/a\"\nrelease = {table}"
    )))
}

#[test]
fn a_service_with_no_release_table_has_none() {
    let c = parse(&service("name = \"a\"\nrepo = \"o/a\"")).unwrap();
    assert!(c.services[0].release.is_none());
}

#[test]
fn an_empty_release_table_turns_releases_on_with_the_defaults() {
    let c = release("{}").unwrap();
    let r = c.services[0].release.as_ref().unwrap();
    assert_eq!(r.tag_pattern, TagPattern::default());
    assert_eq!(r.tag_pattern.prefix(), "v");
    assert_eq!(r.tag_pattern.text(), "v<semver>");
    assert!(r.required_checks.is_empty());
}

#[test]
fn a_custom_tag_pattern_and_required_checks_are_read() {
    let c = release(
        "{ tag_pattern = \"rel-<semver>\", required_checks = [\"check\", \"ci / build\"] }",
    )
    .unwrap();
    let r = c.services[0].release.as_ref().unwrap();
    assert_eq!(r.tag_pattern.prefix(), "rel-");
    assert_eq!(r.required_checks, ["check", "ci / build"]);
    // A bare pattern has an empty prefix, and a 32 character prefix is the most.
    assert_eq!(
        release("{ tag_pattern = \"<semver>\" }").unwrap().services[0]
            .release
            .as_ref()
            .unwrap()
            .tag_pattern
            .prefix(),
        ""
    );
    let long = format!("{{ tag_pattern = \"{}<semver>\" }}", "a".repeat(32));
    assert!(release(&long).is_ok());
}

#[test]
fn a_bad_tag_pattern_is_refused_and_its_value_is_not_echoed() {
    let long = format!("{MARKER}x{}<semver>", "a".repeat(33));
    for pattern in [
        format!("{MARKER}x"),
        format!("{MARKER}x<semver><semver>"),
        format!("{MARKER}x<semver>x"),
        format!("{MARKER}x<semver>-{MARKER}x"),
        format!("-{MARKER}x<semver>"),
        format!("{MARKER}x1<semver>"),
        format!("{MARKER}x.<semver>"),
        format!("{MARKER}x/<semver>"),
        format!("{MARKER}x <semver>"),
        format!("{MARKER}x<semver"),
        format!("{MARKER}x<<semver>"),
        format!("{MARKER}x>"),
        long,
        "a".repeat(33) + "<semver>",
        String::new(),
    ] {
        let err = release(&format!("{{ tag_pattern = \"{pattern}\" }}")).unwrap_err();
        assert!(err.contains("release.tag_pattern"), "{err}");
        no_echo(&err);
    }
}

#[test]
fn an_unknown_key_in_the_release_table_is_refused() {
    let err = release(&format!("{{ {MARKER} = 1 }}")).unwrap_err();
    assert!(err.contains("unknown field"), "{err}");
    let err = release("{ tag_prefix = \"v\" }").unwrap_err();
    assert!(err.contains("unknown field"), "{err}");
}

#[test]
fn the_required_checks_have_limits_and_the_errors_hold_no_value() {
    let names = |n: usize| -> String {
        (0..n)
            .map(|i| format!("\"{MARKER}{i}\""))
            .collect::<Vec<_>>()
            .join(", ")
    };
    assert!(release(&format!("{{ required_checks = [{}] }}", names(32))).is_ok());
    let hundred = "x".repeat(100);
    assert!(release(&format!("{{ required_checks = [\"{hundred}\"] }}")).is_ok());
    for bad in [
        format!("{{ required_checks = [{}] }}", names(33)),
        "{ required_checks = [\"\"] }".to_string(),
        format!("{{ required_checks = [\"{MARKER}{hundred}\"] }}"),
        format!("{{ required_checks = [\"a\\u0007{MARKER}\"] }}"),
        format!("{{ required_checks = [\"a\\n{MARKER}\"] }}"),
        format!("{{ required_checks = [\" {MARKER}\"] }}"),
        format!("{{ required_checks = [\"{MARKER} \"] }}"),
        format!("{{ required_checks = [\"{MARKER}\", \"{MARKER}\"] }}"),
    ] {
        let err = release(&bad).unwrap_err();
        assert!(
            err.contains("service a: release.required_checks"),
            "{err} for {bad}"
        );
        no_echo(&err);
    }
}

#[test]
fn the_example_file_turns_releases_on_for_its_service() {
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/services.example.toml"),
    )
    .unwrap();
    let c = parse(&text).unwrap();
    let r = c.services[0].release.as_ref().unwrap();
    assert_eq!(r.tag_pattern, TagPattern::default());
}

// ---- the version file (P3-02) ----

use hub::version_file::VersionKind;

fn version_file(of: &Config) -> (&str, VersionKind) {
    let v = &of.services[0].release.as_ref().unwrap().version_file;
    (v.path.as_str(), v.kind)
}

#[test]
fn an_absent_version_file_is_cargo_toml_read_as_cargo() {
    let c = release("{}").unwrap();
    assert_eq!(version_file(&c), ("Cargo.toml", VersionKind::Cargo));
    let c = release("{ tag_pattern = \"v<semver>\" }").unwrap();
    assert_eq!(version_file(&c), ("Cargo.toml", VersionKind::Cargo));
}

#[test]
fn a_pyproject_table_is_read() {
    let c = release(
        "{ required_checks = [\"check\"], version_file = { path = \"pyproject.toml\", kind = \"pyproject\" } }",
    )
    .unwrap();
    assert_eq!(version_file(&c), ("pyproject.toml", VersionKind::Pyproject));
    let r = c.services[0].release.as_ref().unwrap();
    assert_eq!(r.required_checks, vec!["check".to_string()]);
}

#[test]
fn an_npm_table_and_a_nested_path_are_read() {
    let c = release("{ version_file = { path = \"package.json\", kind = \"npm\" } }").unwrap();
    assert_eq!(version_file(&c), ("package.json", VersionKind::Npm));
    let c = release("{ version_file = { path = \"crates/hub-x/Cargo.toml\", kind = \"cargo\" } }")
        .unwrap();
    assert_eq!(
        version_file(&c),
        ("crates/hub-x/Cargo.toml", VersionKind::Cargo)
    );
    let two200 = format!("{}/{}", "a".repeat(100), "b".repeat(99));
    assert_eq!(two200.len(), 200);
    assert!(
        release(&format!(
            "{{ version_file = {{ path = \"{two200}\", kind = \"npm\" }} }}"
        ))
        .is_ok()
    );
}

#[test]
fn a_bad_version_file_path_is_refused_by_key_and_not_echoed() {
    let long = "a".repeat(201);
    for bad in [
        format!("../{MARKER}"),
        format!("a/../{MARKER}"),
        format!("/{MARKER}"),
        format!("a//{MARKER}"),
        format!("./{MARKER}"),
        format!("a {MARKER}"),
        format!("{MARKER}%2e"),
        format!("{MARKER}?ref=x"),
        format!("{MARKER}/"),
        format!("{MARKER}{long}"),
        "".to_string(),
    ] {
        let table = format!("{{ version_file = {{ path = \"{bad}\", kind = \"cargo\" }} }}");
        let err = release(&table).unwrap_err();
        assert!(err.contains("release.version_file.path"), "{err} for {bad}");
        no_echo(&err);
    }
}

#[test]
fn a_bad_version_file_kind_is_refused_by_key_and_not_echoed() {
    for bad in [
        MARKER,
        "Cargo",
        "CARGO",
        "npm ",
        "",
        "yarn",
        "Pyproject",
        "pyproject ",
        "python",
        "poetry",
        "uv",
    ] {
        let table = format!("{{ version_file = {{ path = \"a\", kind = \"{bad}\" }} }}");
        let err = release(&table).unwrap_err();
        assert!(err.contains("release.version_file.kind"), "{err} for {bad}");
        assert!(err.contains("cargo, npm or pyproject"), "{err} for {bad}");
        no_echo(&err);
    }
}

#[test]
fn an_unknown_missing_or_misplaced_version_file_key_is_refused() {
    let err = release(&format!(
        "{{ version_file = {{ path = \"a\", kind = \"npm\", {MARKER} = 1 }} }}"
    ))
    .unwrap_err();
    assert!(err.contains("unknown field"), "{err}");
    let err = release("{ version_file = { kind = \"npm\" } }").unwrap_err();
    assert!(err.contains("missing field `path`"), "{err}");
    let err = release("{ version_file = { kind = \"pyproject\" } }").unwrap_err();
    assert!(err.contains("missing field `path`"), "{err}");
    let err = release("{ version_file = { path = \"package.json\" } }").unwrap_err();
    assert!(err.contains("missing field `kind`"), "{err}");
    // There is no "none" and no list.
    assert!(release("{ version_file = \"none\" }").is_err());
    assert!(release("{ version_file = [] }").is_err());
    assert!(release("{ version_file = {} }").is_err());
}

#[test]
fn the_example_file_reads_cargo_for_its_service() {
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/services.example.toml"),
    )
    .unwrap();
    let c = parse(&text).unwrap();
    assert_eq!(version_file(&c), ("Cargo.toml", VersionKind::Cargo));
}

#[test]
fn release_config_does_not_derive_default() {
    let text =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/registry.rs"))
            .unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.trim_start().starts_with("pub struct ReleaseConfig"))
        .unwrap();
    let attrs: Vec<&str> = lines[..at]
        .iter()
        .rev()
        .take_while(|l| l.trim_start().starts_with("#["))
        .copied()
        .collect();
    assert!(attrs.iter().any(|l| l.contains("derive")), "{attrs:?}");
    assert!(attrs.iter().all(|l| !l.contains("Default")), "{attrs:?}");
}

// ---- release.workflow (P3-04) ----

#[test]
fn the_release_workflow_defaults_to_release_yml_and_takes_a_bare_name() {
    let wf = |c: Config| c.services[0].release.as_ref().unwrap().workflow.clone();
    assert_eq!(wf(release("{}").unwrap()), "release.yml");
    assert_eq!(wf(release("{ workflow = \"ci.yml\" }").unwrap()), "ci.yml");
    assert_eq!(
        wf(release("{ workflow = \"ship.yaml\" }").unwrap()),
        "ship.yaml"
    );
    // The same file may be the alpha workflow too.
    assert!(
        release("{ workflow = \"ci.yml\", prerelease = { workflow = \"ci.yml\", input = \"x\" } }")
            .is_ok()
    );
}

#[test]
fn a_bad_release_workflow_is_refused_with_no_value_in_the_error() {
    for bad in [
        format!("../{MARKER}.yml"),
        format!("{MARKER}.sh"),
        ".yml".to_string(),
        format!("a/{MARKER}.yml"),
    ] {
        let err = release(&format!("{{ workflow = \"{bad}\" }}")).unwrap_err();
        assert!(err.contains("release.workflow"), "{err}");
        assert!(!err.contains(MARKER), "{err}");
    }
}

// ---- release.prerelease (alpha builds) ----

#[test]
fn a_prerelease_table_is_accepted_and_absent_means_none() {
    let c =
        release("{ prerelease = { workflow = \"ci.yml\", input = \"publish_release\" } }").unwrap();
    let p = c.services[0]
        .release
        .as_ref()
        .unwrap()
        .prerelease
        .as_ref()
        .unwrap();
    assert_eq!(
        (p.workflow.as_str(), p.input.as_str()),
        ("ci.yml", "publish_release")
    );
    assert!(
        release("{}").unwrap().services[0]
            .release
            .as_ref()
            .unwrap()
            .prerelease
            .is_none()
    );
    assert!(release("{ prerelease = { workflow = \"ci.yaml\", input = \"_x-1\" } }").is_ok());
}

#[test]
fn a_bad_prerelease_table_is_refused_with_no_value_in_the_error() {
    let cases: Vec<(String, &str)> = vec![
        (
            format!("{{ prerelease = {{ workflow = \"{MARKER}\", input = \"x\" }} }}"),
            "release.prerelease.workflow",
        ),
        (
            format!("{{ prerelease = {{ workflow = \"../{MARKER}.yml\", input = \"x\" }} }}"),
            "release.prerelease.workflow",
        ),
        (
            format!("{{ prerelease = {{ workflow = \"a/{MARKER}.yml\", input = \"x\" }} }}"),
            "release.prerelease.workflow",
        ),
        (
            format!("{{ prerelease = {{ workflow = \"ci.yml\", input = \"{MARKER} x\" }} }}"),
            "release.prerelease.input",
        ),
        (
            "{ prerelease = { workflow = \"ci.yml\", input = \"1abc\" } }".to_string(),
            "release.prerelease.input",
        ),
        (
            "{ prerelease = { workflow = \"ci.yml\", input = \"\" } }".to_string(),
            "release.prerelease.input",
        ),
        (
            "{ prerelease = { workflow = \"ci.yml\" } }".to_string(),
            "missing field",
        ),
        (
            "{ prerelease = { input = \"x\" } }".to_string(),
            "missing field",
        ),
        (
            format!("{{ prerelease = {{ workflow = \"ci.yml\", input = \"x\", {MARKER} = 1 }} }}"),
            "unknown field",
        ),
    ];
    for (table, want) in cases {
        let err = release(&table).unwrap_err();
        assert!(err.contains(want), "{err} for {table}");
        assert!(!err.contains(MARKER) || want == "unknown field", "{err}");
    }
}

#[test]
fn the_prerelease_workflow_must_not_be_the_deploy_workflow() {
    let err = parse(&service(
        "name = \"a\"\nrepo = \"o/a\"\ndeploy = { workflow = \"ci.yml\", environments = [\"prod\"] }\n\
         release = { prerelease = { workflow = \"ci.yml\", input = \"x\" } }",
    ))
    .unwrap_err();
    assert!(
        err.contains("release.prerelease.workflow") && err.contains("deploy.workflow"),
        "{err}"
    );
    assert!(!err.contains("ci.yml"), "{err}");
}

// ---- release.bump_files (P3-05) ----

mod bump_files {
    use super::*;

    fn release(release: &str) -> Result<Config, String> {
        parse(&service(&format!(
            "name = \"svc\"\nrepo = \"O/svc\"\nrelease = {release}"
        )))
    }

    fn files(entries: &str) -> String {
        format!("{{ bump_files = [{entries}] }}")
    }

    #[test]
    fn the_three_kinds_parse_and_absent_means_none() {
        let c = release("{}").unwrap();
        assert!(
            c.services[0]
                .release
                .as_ref()
                .unwrap()
                .bump_files
                .is_empty()
        );
        let c = release(&files(r#"{ path = "Cargo.lock", kind = "cargo-lock" }"#)).unwrap();
        let f = &c.services[0].release.as_ref().unwrap().bump_files;
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].path.as_str(), "Cargo.lock");
        assert_eq!(f[0].kind.name(), "cargo-lock");
        let both = r#"{ path = "uv.lock", kind = "uv-lock" }, { path = "openapi.json", kind = "openapi" }"#;
        let text = format!(
            "{{ version_file = {{ path = \"pyproject.toml\", kind = \"pyproject\" }}, bump_files = [{both}] }}"
        );
        assert_eq!(
            release(&text).unwrap().services[0]
                .release
                .as_ref()
                .unwrap()
                .bump_files
                .len(),
            2
        );
        // `openapi` goes with any kind of version file.
        let text = r#"{ version_file = { path = "package.json", kind = "npm" }, bump_files = [{ path = "api/openapi.json", kind = "openapi" }] }"#;
        assert!(release(text).is_ok());
    }

    #[test]
    fn each_bad_entry_gets_a_fixed_error_that_does_not_hold_the_value() {
        let py = r#"version_file = { path = "pyproject.toml", kind = "pyproject" }"#;
        let cases: Vec<(String, &str)> = vec![
            (
                files(&format!(r#"{{ path = "x.lock", kind = "{MARKER}" }}"#)),
                "must be cargo-lock, uv-lock or openapi",
            ),
            (
                files(&format!(
                    r#"{{ path = "{MARKER}/../x", kind = "openapi" }}"#
                )),
                "relative path",
            ),
            (
                files(r#"{ path = "x.json", kind = "openapi", extra = 1 }"#),
                "unknown field",
            ),
            (files(r#"{ path = "x.json" }"#), "missing field"),
            (
                files(
                    &(1..=5)
                        .map(|i| format!(r#"{{ path = "f{i}.json", kind = "openapi" }}"#))
                        .collect::<Vec<_>>()
                        .join(","),
                ),
                "more than 4 entries",
            ),
            (
                files(
                    r#"{ path = "a.json", kind = "openapi" }, { path = "a.json", kind = "openapi" }"#,
                ),
                "repeats an earlier path",
            ),
            (
                files(r#"{ path = "Cargo.toml", kind = "cargo-lock" }"#),
                "must not be the version_file.path",
            ),
            (
                files(r#"{ path = "uv.lock", kind = "uv-lock" }"#),
                "does not go with the version_file kind",
            ),
            (
                files(
                    r#"{ path = "Cargo.lock", kind = "cargo-lock" }, { path = "Other.lock", kind = "cargo-lock" }"#,
                ),
                "repeats an earlier kind",
            ),
            (
                format!(
                    "{{ {py}, bump_files = [{{ path = \"Cargo.lock\", kind = \"cargo-lock\" }}] }}"
                ),
                "does not go with the version_file kind",
            ),
            (
                format!(
                    "{{ {py}, bump_files = [{{ path = \"uv.lock\", kind = \"uv-lock\" }}, {{ path = \"b.lock\", kind = \"uv-lock\" }}] }}"
                ),
                "repeats an earlier kind",
            ),
            (
                format!(
                    "{{ {py}, bump_files = [{{ path = \"pyproject.toml\", kind = \"openapi\" }}] }}"
                ),
                "must not be the version_file.path",
            ),
        ];
        for (text, want) in cases {
            let err = release(&text).unwrap_err();
            assert!(err.contains(want), "{text}: {err}");
            no_echo(&err);
        }
    }

    #[test]
    fn two_openapi_files_are_allowed() {
        let text = files(
            r#"{ path = "a.json", kind = "openapi" }, { path = "b.json", kind = "openapi" }"#,
        );
        assert!(release(&text).is_ok());
    }
}
