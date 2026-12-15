//! No file under `fixtures/` holds a token, an account id, a zone id, an email
//! address or a private or tailnet address (P0-07).
//!
//! The scanner is hand-written; no regex crate is used. The unit tests build
//! their samples from pieces so that this file is itself clean.

use std::fs;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '~' | '+' | '/' | '=')
}

/// Counts the run of characters accepted by `ok` at the start of `s`.
fn run_len(s: &str, ok: impl Fn(char) -> bool) -> usize {
    s.chars().take_while(|c| ok(*c)).count()
}

fn is_private(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 10
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 100 && (64..=127).contains(&b))
}

fn allowed_domain(domain: &str) -> bool {
    ["example.com", "example.org", "example.net"]
        .iter()
        .any(|d| domain == *d || domain.ends_with(&format!(".{d}")))
}

/// What is wrong with `text`, one line per finding. Empty means clean.
fn findings(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lower = text.to_ascii_lowercase();

    // Token prefixes, in either case.
    for (prefix, min) in [
        ("ghp_", 20),
        ("gho_", 20),
        ("ghu_", 20),
        ("ghs_", 20),
        ("ghr_", 20),
        ("github_pat_", 20),
    ] {
        for (at, _) in lower.match_indices(prefix) {
            let rest = &text[at + prefix.len()..];
            if run_len(rest, |c| c.is_ascii_alphanumeric() || c == '_') >= min {
                out.push(format!("token with prefix {prefix}"));
            }
        }
    }
    for (at, _) in lower.match_indices("bearer ") {
        if run_len(&text[at + 7..], is_token_char) >= 16 {
            out.push("Bearer header with a token".into());
        }
    }
    if lower.contains("private key") {
        out.push("private key".into());
    }

    // A maximal run of exactly 32 hex characters: a Cloudflare id.
    let mut run = String::new();
    for c in text.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_hexdigit() {
            run.push(c);
            continue;
        }
        let first = run.chars().next();
        if run.len() == 32
            && !run
                .chars()
                .all(|x| Some(x.to_ascii_lowercase()) == first.map(|f| f.to_ascii_lowercase()))
        {
            out.push("32 hex characters (an account or zone id?)".into());
        }
        run.clear();
    }

    // Private addresses, also inside a URL or before a port.
    for piece in text.split(|c: char| !(c.is_ascii_digit() || c == '.')) {
        if let Ok(ip) = piece.trim_matches('.').parse::<Ipv4Addr>()
            && is_private(ip)
        {
            out.push(format!("private address {ip}"));
        }
    }
    if lower.contains(".ts.net") {
        out.push("tailnet name".into());
    }
    if lower.contains("fd7a:115c:a1e0") {
        out.push("tailnet IPv6 address".into());
    }

    // Email addresses.
    for (at, _) in text.match_indices('@') {
        let local = text[..at]
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
            .count();
        let domain: String = text[at + 1..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
            .collect();
        let domain = domain.trim_end_matches('.').to_ascii_lowercase();
        if local > 0 && domain.contains('.') && !allowed_domain(&domain) {
            out.push("email address".into());
        }
    }
    out
}

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
        .map(|e| e.expect("directory entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            walk(&path, files);
        } else {
            files.push(path);
        }
    }
}

#[test]
fn every_fixture_file_is_clean() {
    let root = fixtures_dir();
    let mut files = Vec::new();
    walk(&root, &mut files);
    let mut bad = Vec::new();
    let mut seen = Vec::new();
    for path in &files {
        let rel = path
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let bytes = fs::read(path).unwrap_or_else(|e| panic!("cannot read {rel}: {e}"));
        let Ok(text) = String::from_utf8(bytes) else {
            bad.push(format!("{rel}: not UTF-8"));
            continue;
        };
        for finding in findings(&text) {
            bad.push(format!("{rel}: {finding}"));
        }
        seen.push(rel);
    }
    assert!(
        bad.is_empty(),
        "fixtures hold what they must not:\n{}",
        bad.join("\n")
    );
    assert!(
        seen.iter().any(|f| f == "contract/status.json"),
        "contract/status.json was not read"
    );
    for dir in ["github/", "ingest/", "cloudflare/"] {
        assert!(
            seen.iter().any(|f| f.starts_with(dir)),
            "no file read under {dir}"
        );
    }
}

#[test]
fn readme_says_how_to_record_and_what_never_to_commit() {
    let readme = fs::read_to_string(fixtures_dir().join("README.md")).expect("fixtures/README.md");
    let lower = readme.to_ascii_lowercase();
    for word in [
        "token",
        "account id",
        "zone id",
        "email address",
        "private",
        "tailnet",
        "recording a real fixture",
    ] {
        assert!(lower.contains(word), "README does not mention {word:?}");
    }
}

fn join(parts: &[&str]) -> String {
    parts.concat()
}

fn flagged(text: &str) -> bool {
    !findings(text).is_empty()
}

#[test]
fn flags_github_tokens_in_either_case() {
    let tail = "A1b2C3d4E5f6G7h8I9j0K";
    for prefix in [
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "GHP_",
    ] {
        assert!(flagged(&join(&[prefix, tail])), "{prefix}");
    }
    assert!(!flagged(&join(&["ghp_", "short"])));
    assert!(!flagged("ghp_<TOKEN>"));
}

#[test]
fn flags_bearer_headers_with_a_token() {
    assert!(flagged(&join(&[
        "Authorization: Bearer ",
        "abcdefghijklmnop0123"
    ])));
    assert!(flagged(&join(&[
        "authorization: bearer ",
        "abcdefghijklmnop0123"
    ])));
    assert!(!flagged("Authorization: Bearer <TOKEN>"));
    assert!(!flagged("Bearer short"));
}

#[test]
fn flags_private_keys() {
    assert!(flagged(&join(&["-----BEGIN RSA PRIVATE", " KEY-----"])));
}

#[test]
fn flags_32_hex_ids_but_not_placeholders_or_commit_ids() {
    let id = "0123456789abcdef0123456789abcdef";
    assert_eq!(id.len(), 32);
    assert!(flagged(id));
    assert!(flagged(&id.to_ascii_uppercase()));
    assert!(flagged(&format!("{{\"accountTag\": \"{id}\"}}")));
    assert!(!flagged(&"a".repeat(32)));
    assert!(!flagged("<ACCOUNT_ID> <ZONE_ID>"));
    assert!(!flagged(&format!("{id}{id}")), "a 64 character commit id");
    assert!(
        !flagged("0123456789abcdef0123456789abcdef01234567"),
        "a 40 character commit id"
    );
}

#[test]
fn flags_private_addresses_inside_urls_and_before_ports() {
    for ip in [
        "10.0.0.5",
        "10.255.1.1",
        "172.16.0.1",
        "172.31.255.1",
        "192.168.1.20",
        "100.64.0.1",
        "100.127.9.9",
    ] {
        assert!(flagged(ip), "{ip}");
        assert!(flagged(&format!("http://{ip}:8080/admin")), "{ip} in a URL");
        assert!(flagged(&format!("\"{ip}\"")), "{ip} quoted");
    }
}

#[test]
fn does_not_flag_public_loopback_or_version_numbers() {
    for ok in [
        "127.0.0.1",
        "172.32.0.1",
        "172.15.0.1",
        "100.63.0.1",
        "100.128.0.1",
        "192.169.0.1",
        "203.0.113.7",
        "v2.13.0",
        "1.2.3.4.5",
        "0.1.0",
    ] {
        assert!(!flagged(ok), "{ok}");
    }
}

#[test]
fn flags_tailnet_names_and_addresses() {
    assert!(flagged(&join(&["host.tail1234", ".ts.net"])));
    assert!(flagged(&join(&["HOST.TAIL1234", ".TS.NET"])));
    assert!(flagged(&join(&["fd7a:115c", ":a1e0::1"])));
    assert!(!flagged("tailnet"));
}

#[test]
fn flags_email_addresses_outside_example_domains() {
    assert!(flagged(&join(&["someone", "@", "gmail.com"])));
    assert!(flagged(&join(&["a.b+c", "@", "mail.example.co.uk"])));
    assert!(!flagged(&join(&["someone", "@", "example.com"])));
    assert!(!flagged(&join(&["someone", "@", "sub.example.org"])));
    assert!(!flagged(&join(&["someone", "@", "example.net"])));
    assert!(!flagged("@types/node"));
    assert!(!flagged("ninja-monitor/0.4.0"));
}
