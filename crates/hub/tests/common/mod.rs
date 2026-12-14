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

// The keys below were made for the tests alone. They protect nothing and are
// registered with no GitHub App. See `tests/keys/README.md`.

/// A throwaway 2048-bit RSA key, PKCS#1 PEM.
pub const KEY_PKCS1: &str = include_str!("../keys/throwaway-rsa-2048.pem");
/// The same key, PKCS#8 PEM.
pub const KEY_PKCS8: &str = include_str!("../keys/throwaway-rsa-2048-pkcs8.pem");
/// The public half of the same key, PKCS#1 `RSAPublicKey` DER.
pub const KEY_PUBLIC_DER: &[u8] = include_bytes!("../keys/throwaway-rsa-2048-public.der");

/// The test key as the one base64 line the hub reads from its environment.
pub fn key_b64() -> String {
    hub::base64::encode_std(KEY_PKCS1.as_bytes())
}
