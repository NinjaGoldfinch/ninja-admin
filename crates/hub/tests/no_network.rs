//! A source check that nothing in the workspace opens a network connection
//! (P0-07, box 4).
//!
//! It is not a sandbox. It reads every Rust source, build script and test, and
//! `Cargo.lock` and the manifests. It does not see what a dependency or a spawned process does,
//! and it does not cover the `web/` suites, which talk only to a local browser
//! over loopback. A runtime check is not possible: the implement stage cannot
//! unshare, and GitHub's runner has network.
//!
//! The needles and the violating snippets are built from pieces, so that this
//! file does not trip its own scan.

use std::fs;
use std::path::{Path, PathBuf};

/// Names that mean a connection or a name lookup. They are banned in every
/// file, including the client module.
fn connection_needles() -> Vec<&'static str> {
    vec![
        concat!("Tcp", "Stream"),
        concat!("Udp", "Socket"),
        concat!("Tcp", "Socket"),
        concat!("lookup", "_host"),
        concat!("to_socket", "_addrs"),
        concat!("To", "SocketAddrs"),
        concat!("Command::new(\"", "curl\")"),
        concat!("Command::new(\"", "wget\")"),
        concat!("Command::new(\"", "ssh\")"),
    ]
}

/// Names that mean an HTTP client crate. They are allowed only in
/// [`CLIENT_MODULE`], never in a test, a fake or any other file.
fn client_needles() -> Vec<&'static str> {
    vec![
        concat!("req", "west::"),
        concat!("u", "req::"),
        concat!("is", "ahc::"),
        concat!("cu", "rl::"),
        concat!("hyper", "::client"),
        concat!("hyper_util", "::client"),
    ]
}

/// The one file that may name a client crate: the real HTTPS transport.
const CLIENT_MODULE: &str = "crates/hub/src/sources/https.rs";

/// Where the binary binds its own listeners.
const BINARY: &str = "crates/hub/src/main.rs";

/// What is wrong with one file. `path` is relative, with `/` separators.
fn violations(path: &str, text: &str) -> Vec<String> {
    let bind = concat!("Tcp", "Listener::bind");
    let loopback = ["127.0.0.1", "[::1]", "localhost", "LOCALHOST"];
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let clients = if path == CLIENT_MODULE {
            Vec::new()
        } else {
            client_needles()
        };
        for needle in connection_needles().into_iter().chain(clients) {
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
    for must in [BINARY, "crates/contract/src/lib.rs", CLIENT_MODULE] {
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
    "aws-lc-rs",
    "aws-lc-sys",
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

/// The client and TLS crates the owner agreed on 2026-12-14 for the hub's real
/// HTTPS transport: exactly the denied names that `Cargo.lock` holds because of
/// `hyper-util`, `hyper-rustls` and `ring` (rustls with the `ring` provider and
/// the compiled-in roots). `aws-lc-rs`, `aws-lc-sys`, `openssl` and `native-tls`
/// are not agreed and stay denied.
const AGREED_CLIENT_CRATES: &[&str] = &["hyper-rustls", "rustls", "tokio-rustls"];

/// The only manifest that may name an agreed crate, and only under
/// `[dependencies]`.
const CLIENT_MANIFEST: &str = "crates/hub/Cargo.toml";

/// Denied crates found in a lock file that are not agreed.
fn unagreed_in(lock: &str, agreed: &[&str]) -> Vec<&'static str> {
    denied_in(lock)
        .into_iter()
        .filter(|d| !agreed.contains(d))
        .collect()
}

#[test]
fn cargo_lock_holds_no_client_or_tls_crate_the_owner_has_not_agreed() {
    let lock = fs::read_to_string(root().join("Cargo.lock")).expect("Cargo.lock");
    assert!(
        locked_names(&lock).contains(&"axum"),
        "Cargo.lock was not read"
    );
    let denied = unagreed_in(&lock, AGREED_CLIENT_CRATES);
    assert!(
        denied.is_empty(),
        "Cargo.lock holds an HTTP client or TLS crate that is not agreed: {denied:?}"
    );
}

/// Where in a manifest an agreed crate is named wrongly. `path` is relative.
fn misplaced_crates(path: &str, manifest: &str, agreed: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut table = String::new();
    for (n, line) in manifest.lines().enumerate() {
        let line = line.trim();
        if let Some(header) = line.strip_prefix('[') {
            table = header.trim_end_matches(']').trim().to_string();
        }
        for krate in agreed {
            let key = line.split('=').next().unwrap_or("").trim();
            let key_names = key == *krate || key.starts_with(&format!("{krate}."));
            let table_names = table.rsplit('.').next() == Some(krate)
                && table.contains("dependencies")
                && line.starts_with('[');
            if !key_names && !table_names {
                continue;
            }
            let plain = if table_names {
                table.strip_suffix(&format!(".{krate}")) == Some("dependencies")
            } else {
                table == "dependencies"
            };
            if path != CLIENT_MANIFEST || !plain {
                out.push(format!("{path}:{}: {krate} under [{table}]", n + 1));
            }
        }
    }
    out
}

#[test]
fn an_agreed_crate_is_named_only_in_the_hubs_dependencies() {
    let mut files = Vec::new();
    walk(
        &root(),
        &|p| p.file_name().is_some_and(|n| n == "Cargo.toml"),
        &mut files,
    );
    assert!(files.len() >= 3, "manifests were not found");
    let mut found = Vec::new();
    for path in files {
        let text = fs::read_to_string(&path).expect("manifest");
        found.extend(misplaced_crates(
            &relative(&path),
            &text,
            AGREED_CLIENT_CRATES,
        ));
    }
    assert!(found.is_empty(), "{found:?}");
}

/// Manifest lines that give hyper or hyper-util a client feature.
///
/// One exception: `client-legacy` on `hyper-util`, under `[dependencies]` of
/// [`CLIENT_MANIFEST`]. That is the hub's one HTTPS client. Any other client
/// feature, or the same feature in another manifest or table, is reported. The
/// table is tracked, and a `features` line in a `[..dependencies.hyper..]` table
/// is read too.
fn hyper_clients(path: &str, manifest: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut table = String::new();
    for line in manifest.lines().map(str::trim) {
        if let Some(header) = line.strip_prefix('[') {
            table = header.trim_end_matches(']').trim().to_string();
            continue;
        }
        let in_hyper_table = table
            .rsplit('.')
            .next()
            .is_some_and(|last| last.starts_with("hyper"))
            && table.contains("dependencies.");
        let names_hyper =
            line.starts_with("hyper") || (in_hyper_table && line.starts_with("features"));
        if !names_hyper || !line.contains("\"client") {
            continue;
        }
        let krate = if in_hyper_table {
            table.rsplit('.').next().unwrap_or("")
        } else {
            line.split(['=', '.']).next().unwrap_or("").trim()
        };
        let plain_dependencies = if in_hyper_table {
            table.strip_suffix(&format!(".{krate}")) == Some("dependencies")
        } else {
            table == "dependencies"
        };
        let mut features = line
            .split('"')
            .skip(1)
            .step_by(2)
            .filter(|f| f.starts_with("client"));
        let only_legacy = features.all(|f| f == "client-legacy");
        let allowed =
            path == CLIENT_MANIFEST && plain_dependencies && krate == "hyper-util" && only_legacy;
        if !allowed {
            out.push(line.to_string());
        }
    }
    out
}

#[test]
fn no_manifest_enables_a_hyper_client_but_the_hubs_one() {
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
    let mut allowed = 0;
    for path in files {
        let text = fs::read_to_string(&path).expect("manifest");
        let rel = relative(&path);
        let found = hyper_clients(&rel, &text);
        assert!(found.is_empty(), "{rel} enables a hyper client: {found:?}");
        if rel == CLIENT_MANIFEST {
            allowed += text.matches("client-legacy").count();
        }
    }
    assert_eq!(allowed, 1, "the hub's manifest names client-legacy once");
}

#[test]
fn flags_connections_lookups_and_clients() {
    for needle in connection_needles().into_iter().chain(client_needles()) {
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
fn a_client_crate_is_allowed_in_the_client_module_only() {
    for needle in client_needles() {
        let snippet = format!("let x = {needle}Client::new();");
        assert!(violations(CLIENT_MODULE, &snippet).is_empty(), "{needle}");
        for other in [
            "crates/hub/src/sources/fake.rs",
            "crates/hub/src/sources/github_rest.rs",
            "crates/hub/tests/github_rest.rs",
            "crates/hub/src/sources/https_other.rs",
        ] {
            assert_eq!(violations(other, &snippet).len(), 1, "{other} {needle}");
        }
    }
}

#[test]
fn connections_stay_banned_in_the_client_module() {
    for needle in connection_needles() {
        let snippet = format!("let x = {needle}(a);");
        assert_eq!(violations(CLIENT_MODULE, &snippet).len(), 1, "{needle}");
    }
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
fn a_denied_crate_in_the_lock_passes_only_when_agreed() {
    let client = "req".to_string() + "west";
    let lock = format!("[[package]]\nname = \"{client}\"\n[[package]]\nname = \"rustls\"\n");
    assert_eq!(unagreed_in(&lock, &[]), vec!["reqwest", "rustls"]);
    assert_eq!(unagreed_in(&lock, &["rustls"]), vec!["reqwest"]);
    assert!(unagreed_in(&lock, &["reqwest", "rustls"]).is_empty());
}

#[test]
fn an_agreed_crate_is_misplaced_outside_the_hubs_dependencies() {
    let agreed = ["somecrate"];
    let ok = "[dependencies]\nsomecrate = { version = \"1\" }\nother = \"1\"\n";
    assert!(misplaced_crates(CLIENT_MANIFEST, ok, &agreed).is_empty());
    let table = "[dependencies.somecrate]\nversion = \"1\"\n";
    assert!(misplaced_crates(CLIENT_MANIFEST, table, &agreed).is_empty());
    let dotted = "[dependencies]\nsomecrate.version = \"1\"\n";
    assert!(misplaced_crates(CLIENT_MANIFEST, dotted, &agreed).is_empty());
    for table in [
        "dev-dependencies",
        "build-dependencies",
        "workspace.dependencies",
    ] {
        let text = format!("[{table}]\nsomecrate = \"1\"\n");
        assert_eq!(
            misplaced_crates(CLIENT_MANIFEST, &text, &agreed).len(),
            1,
            "{table}"
        );
        let text = format!("[{table}.somecrate]\nversion = \"1\"\n");
        assert_eq!(
            misplaced_crates(CLIENT_MANIFEST, &text, &agreed).len(),
            1,
            "{table}"
        );
    }
    assert_eq!(
        misplaced_crates("crates/contract/Cargo.toml", ok, &agreed).len(),
        1
    );
    assert_eq!(misplaced_crates("Cargo.toml", ok, &agreed).len(), 1);
    assert!(misplaced_crates("Cargo.toml", ok, &[]).is_empty());
}

#[test]
fn flags_a_hyper_client_feature() {
    let util =
        |features: &str| format!("hyper-util = {{ version = \"0.1\", features = [{features}] }}");
    let hub_deps = |line: &str| format!("[dependencies]\n{line}\n");
    // Allowed: client-legacy on hyper-util in the hub's [dependencies].
    let ok = hub_deps(&util("\"client-legacy\", \"http1\", \"tokio\""));
    assert!(hyper_clients(CLIENT_MANIFEST, &ok).is_empty());
    let ok_table = "[dependencies.hyper-util]\nversion = \"0.1\"\nfeatures = [\"client-legacy\"]\n";
    assert!(hyper_clients(CLIENT_MANIFEST, ok_table).is_empty());
    // Flagged: anywhere else.
    for table in [
        "dev-dependencies",
        "build-dependencies",
        "workspace.dependencies",
        "target.'cfg(unix)'.dependencies",
    ] {
        let text = format!("[{table}]\n{}\n", util("\"client-legacy\""));
        assert_eq!(hyper_clients(CLIENT_MANIFEST, &text).len(), 1, "{table}");
        let text = format!("[{table}.hyper-util]\nfeatures = [\"client-legacy\"]\n");
        assert_eq!(hyper_clients(CLIENT_MANIFEST, &text).len(), 1, "{table}");
    }
    for other in [
        "Cargo.toml",
        "crates/contract/Cargo.toml",
        "crates/other/Cargo.toml",
    ] {
        assert_eq!(hyper_clients(other, &ok).len(), 1, "{other}");
    }
    // Flagged: any other client feature, or hyper itself, even in the hub.
    for features in [
        "\"client\"",
        "\"client-legacy\", \"client\"",
        "\"client-proxy\"",
    ] {
        assert_eq!(
            hyper_clients(CLIENT_MANIFEST, &hub_deps(&util(features))).len(),
            1,
            "{features}"
        );
    }
    let hyper = hub_deps("hyper = { version = \"1\", features = [\"http1\", \"client\"] }");
    assert_eq!(hyper_clients(CLIENT_MANIFEST, &hyper).len(), 1);
    let hyper = hub_deps("hyper = { version = \"1\", features = [\"client-legacy\"] }");
    assert_eq!(hyper_clients(CLIENT_MANIFEST, &hyper).len(), 1);
    let table = "[dependencies.hyper]\nfeatures = [\"client\"]\n";
    assert_eq!(hyper_clients(CLIENT_MANIFEST, table).len(), 1);
    // Not a client feature.
    assert!(
        hyper_clients(
            CLIENT_MANIFEST,
            &hub_deps("hyper = { version = \"1\", features = [\"server\"] }")
        )
        .is_empty()
    );
    assert!(
        hyper_clients(
            CLIENT_MANIFEST,
            &hub_deps("axum = { features = [\"client\"] }")
        )
        .is_empty()
    );
}

#[test]
fn aws_lc_and_native_tls_stay_denied_even_with_the_agreed_crates() {
    let lock = "[[package]]\nname = \"rustls\"\n[[package]]\nname = \"aws-lc-rs\"\n[[package]]\nname = \"openssl\"\n[[package]]\nname = \"native-tls\"\n";
    assert_eq!(
        unagreed_in(lock, AGREED_CLIENT_CRATES),
        vec!["aws-lc-rs", "native-tls", "openssl"]
    );
}

#[test]
fn the_client_module_is_read_and_still_may_not_connect() {
    let mut files = Vec::new();
    walk(
        &root().join("crates"),
        &|p| p.extension().is_some_and(|e| e == "rs"),
        &mut files,
    );
    let module = files
        .iter()
        .find(|p| relative(p) == CLIENT_MODULE)
        .expect("the client module was not read");
    let text = fs::read_to_string(module).expect("client module");
    assert!(violations(CLIENT_MODULE, &text).is_empty());
    assert!(text.contains(concat!("hyper_util", "::client")));
}
