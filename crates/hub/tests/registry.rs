//! The service registry (P1-04, box 1): `[[service]]` tables in the config.

use std::path::Path;

use hub::config::Config;
use hub::registry::{AdminUrl, AdminUrlError, Route, service_repos, service_token_var};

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
