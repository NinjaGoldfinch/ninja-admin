#![allow(dead_code)]

use std::fs;
use std::path::PathBuf;

/// A fresh directory under the target tmp dir, named after the test.
pub fn test_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create test dir");
    dir
}

pub fn config_text(db: &std::path::Path) -> String {
    format!(
        "[server]\nlisten = \"127.0.0.1:18480\"\nadmin_listen = \"127.0.0.1:18481\"\n\n[storage]\ndatabase = \"{}\"\n",
        db.display()
    )
}
