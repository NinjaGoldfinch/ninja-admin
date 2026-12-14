//! A source check that nothing in the workspace opens a network connection
//! (P0-07, box 4).
//!
//! It is not a sandbox. It reads every Rust source, build script and test, and
//! `Cargo.lock`. It does not see what a dependency or a spawned process does,
//! and it does not cover the `web/` suites, which talk only to a local browser
//! over loopback. A runtime check is not possible: the implement stage cannot
//! unshare, and GitHub's runner has network.
//!
//! The needles and the violating snippets are built from pieces, so that this
//! file does not trip its own scan.

use std::fs;
use std::path::{Path, PathBuf};

/// Names that mean a connection, a name lookup or an HTTP client.
fn needles() -> Vec<&'static str> {
    vec![
        concat!("Tcp", "Stream"),
        concat!("Udp", "Socket"),
        concat!("Tcp", "Socket"),
        concat!("lookup", "_host"),
        concat!("to_socket", "_addrs"),
        concat!("To", "SocketAddrs"),
        concat!("req", "west::"),
        concat!("u", "req::"),
        concat!("is", "ahc::"),
        concat!("cu", "rl::"),
        concat!("hyper", "::client"),
        concat!("hyper_util", "::client"),
        concat!("Command::new(\"", "curl\")"),
        concat!("Command::new(\"", "wget\")"),
        concat!("Command::new(\"", "ssh\")"),
    ]
}

/// Where the binary binds its own listeners.
const BINARY: &str = "crates/hub/src/main.rs";

/// What is wrong with one file. `path` is relative, with `/` separators.
fn violations(path: &str, text: &str) -> Vec<String> {
    let bind = concat!("Tcp", "Listener::bind");
    let loopback = ["127.0.0.1", "[::1]", "localhost", "LOCALHOST"];
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        for needle in needles() {
            if line.contains(needle) {
                out.push(format!("{path}:{}: {needle}", n + 1));
            }
        }
        if line.contains(bind) && path != BINARY && !loopback.iter().any(|l| line.contains(l)) {
            out.push(format!("{path}:{}: {bind} on more than loopback", n + 1));
        }
    }
    out
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every file under `dir` for which `keep` is true, skipping build output.
fn walk(dir: &Path, keep: &dyn Fn(&Path) -> bool, files: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
        .map(|e| e.expect("directory entry").path())
        .collect();
    entries.sort();
    for path in entries {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if path.is_dir() {
            if !matches!(name, "target" | "node_modules" | ".git") {
                walk(&path, keep, files);
            }
        } else if keep(&path) {
            files.push(path);
        }
    }
}

fn relative(path: &Path) -> String {
    let root = fs::canonicalize(root()).expect("workspace root");
    let path = fs::canonicalize(path).expect("file path");
    path.strip_prefix(root)
        .expect("under the workspace")
        .to_string_lossy()
        .replace('\\', "/")
}

#[test]
fn no_rust_source_or_test_opens_a_connection() {
    let mut files = Vec::new();
    walk(
        &root().join("crates"),
        &|p| p.extension().is_some_and(|e| e == "rs"),
        &mut files,
    );
    let mut seen = Vec::new();
    let mut found = Vec::new();
    for path in &files {
        let rel = relative(path);
        let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {rel}: {e}"));
        found.extend(violations(&rel, &text));
        seen.push(rel);
    }
    assert!(
        found.is_empty(),
        "network use in the source:\n{}",
        found.join("\n")
    );
    for must in [BINARY, "crates/contract/src/lib.rs"] {
        assert!(seen.iter().any(|f| f == must), "{must} was not read");
    }
}

/// Crates that mean an HTTP client, a TLS stack or a resolver.
const DENIED_CRATES: &[&str] = &[
    "reqwest",
    "ureq",
    "isahc",
    "curl",
    "curl-sys",
    "attohttpc",
    "surf",
    "hyper-tls",
    "hyper-rustls",
    "native-tls",
    "openssl",
    "openssl-sys",
    "rustls",
    "tokio-rustls",
    "tokio-native-tls",
    "hickory-resolver",
    "trust-dns-resolver",
];

/// The names of the packages in a `Cargo.lock`.
fn locked_names(lock: &str) -> Vec<&str> {
    lock.lines()
        .filter_map(|l| l.strip_prefix("name = \""))
        .filter_map(|l| l.strip_suffix('"'))
        .collect()
}

fn denied_in(lock: &str) -> Vec<&'static str> {
    let names = locked_names(lock);
    DENIED_CRATES
        .iter()
        .copied()
        .filter(|d| names.contains(d))
        .collect()
}

// A later task (P1-01 or P4-01) adds the hub's real HTTP client and so puts a
// client crate in Cargo.lock. That task narrows this rule to "the client crate
// is named only in the real client's module, never in a test or a fake", and
// says so in its plan.
#[test]
fn cargo_lock_holds_no_http_client() {
    let lock = fs::read_to_string(root().join("Cargo.lock")).expect("Cargo.lock");
    assert!(
        locked_names(&lock).contains(&"axum"),
        "Cargo.lock was not read"
    );
    let denied = denied_in(&lock);
    assert!(
        denied.is_empty(),
        "Cargo.lock holds an HTTP client or TLS crate: {denied:?}"
    );
}

/// Manifest lines that give hyper or hyper-util a client feature.
fn hyper_clients(manifest: &str) -> Vec<String> {
    manifest
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("hyper") && l.contains("\"client"))
        .map(str::to_string)
        .collect()
}

#[test]
fn no_manifest_enables_a_hyper_client() {
    let mut files = Vec::new();
    walk(
        &root(),
        &|p| p.file_name().is_some_and(|n| n == "Cargo.toml"),
        &mut files,
    );
    assert!(
        files.len() >= 3,
        "workspace and crate manifests were not found"
    );
    for path in files {
        let text = fs::read_to_string(&path).expect("manifest");
        let found = hyper_clients(&text);
        assert!(
            found.is_empty(),
            "{} enables a hyper client: {found:?}",
            path.display()
        );
    }
}

#[test]
fn flags_connections_lookups_and_clients() {
    for needle in needles() {
        let snippet = format!("let x = {needle}(a);");
        assert!(
            !violations("crates/hub/tests/x.rs", &snippet).is_empty(),
            "{needle}"
        );
    }
    let connect = format!(
        "{}::connect(\"192.0.2.1:80\")",
        concat!("std::net::Tcp", "Stream")
    );
    assert_eq!(violations("crates/hub/tests/zz.rs", &connect).len(), 1);
}

#[test]
fn allows_loopback_binds_and_the_binarys_own() {
    let bind = concat!("Tcp", "Listener::bind");
    for ok in ["127.0.0.1:0", "[::1]:0", "localhost:0", "LOCALHOST"] {
        assert!(
            violations("crates/hub/tests/x.rs", &format!("{bind}(\"{ok}\")")).is_empty(),
            "{ok}"
        );
    }
    let wide = format!("{bind}(\"0.0.0.0:80\")");
    assert_eq!(violations("crates/hub/tests/x.rs", &wide).len(), 1);
    let var = format!("{bind}(addr)");
    assert_eq!(violations("crates/hub/src/other.rs", &var).len(), 1);
    assert!(violations(BINARY, &var).is_empty());
}

#[test]
fn flags_a_client_crate_in_a_lock_file() {
    let lock = "[[package]]\nname = \"axum\"\n\n[[package]]\nname = \"req".to_string() + "west\"\n";
    assert_eq!(denied_in(&lock), vec!["req".to_string() + "west"]);
    assert!(denied_in("[[package]]\nname = \"hyper\"\n[[package]]\nname = \"mio\"\n").is_empty());
}

#[test]
fn flags_a_hyper_client_feature() {
    assert_eq!(
        hyper_clients("hyper-util = { version = \"0.1\", features = [\"client\"] }").len(),
        1
    );
    assert_eq!(
        hyper_clients("hyper = { version = \"1\", features = [\"http1\", \"client\"] }").len(),
        1
    );
    assert!(hyper_clients("hyper = { version = \"1\", features = [\"server\"] }").is_empty());
    assert!(hyper_clients("axum = { features = [\"client\"] }").is_empty());
}
