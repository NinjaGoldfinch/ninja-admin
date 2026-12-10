//! Points the UI embed at `web/dist` when it is built, and at an empty
//! directory (with a cargo warning) when it is not, so a fresh clone compiles.

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let dist = manifest.join("../../web/dist");
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed={}", dist.display());

    let dir = if dist.join("index.html").is_file() {
        dist.canonicalize().expect("web/dist resolves")
    } else {
        let empty = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR")).join("empty-web");
        fs::create_dir_all(&empty).expect("create the empty web directory");
        println!(
            "cargo::warning=web/dist/index.html is missing; the hub is built without its UI (run `just build-web`)"
        );
        empty
    };
    println!("cargo::rustc-env=NINJA_ADMIN_HUB_WEB_DIR={}", dir.display());
}
