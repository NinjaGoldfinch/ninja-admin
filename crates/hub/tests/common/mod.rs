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

// ---- sign-in (P1-07) ----

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use hub::auth::random::{Random, RandomError};
use hub::stream::Clock;
use ring::rand::SystemRandom as RingRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use serde_json::{Value, json};
use tower::ServiceExt;

/// A made-up key that protects nothing. See `tests/keys/README.md`.
pub const P256_PKCS8: &[u8] = include_bytes!("../keys/throwaway-p256-pkcs8.der");

pub const RP_ID: &str = "hub.example.test";
pub const ORIGIN: &str = "https://hub.example.test";
pub const HOST: &str = "hub.example.test";
pub const COOKIE: &str = "__Host-ninja-admin-session";
/// A made-up setup code.
pub const SETUP_CODE: &str = "setup-code-placeholder-0000";
pub const DAY: u64 = 86_400_000;
pub const T0: u64 = 1_800_000_000_000;

/// A clock the test moves by hand.
pub struct TestClock(pub AtomicU64);

impl TestClock {
    pub fn new(ms: u64) -> Arc<TestClock> {
        Arc::new(TestClock(AtomicU64::new(ms)))
    }
    pub fn set(&self, ms: u64) {
        self.0.store(ms, Ordering::SeqCst);
    }
    pub fn advance(&self, ms: u64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for TestClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// Bytes from a counter, never from the system. It can be told to fail.
pub struct FakeRandom {
    counter: AtomicU64,
    pub fail: AtomicBool,
}

impl FakeRandom {
    pub fn new() -> Arc<FakeRandom> {
        Arc::new(FakeRandom {
            counter: AtomicU64::new(1),
            fail: AtomicBool::new(false),
        })
    }
}

impl Random for FakeRandom {
    fn fill(&self, buf: &mut [u8]) -> Result<(), RandomError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(RandomError);
        }
        let n = self.counter.fetch_add(1, Ordering::SeqCst);
        let d = ring::digest::digest(&ring::digest::SHA256, &n.to_be_bytes());
        for (b, s) in buf.iter_mut().zip(d.as_ref().iter().cycle()) {
            *b = *s;
        }
        Ok(())
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

pub fn sha256_hex(text: &str) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, text.as_bytes()).as_ref())
}

/// The `[auth]` table for the made-up relying party.
pub fn auth_config_text() -> String {
    format!("\n[auth]\nrp_id = \"{RP_ID}\"\norigin = \"{ORIGIN}\"\n")
}

pub fn secrets_with_setup_code() -> hub::secrets::Secrets {
    hub::secrets::Secrets::from_lookup(|k| {
        (k == hub::secrets::SETUP_CODE_VAR).then(|| sha256_hex(SETUP_CODE))
    })
    .unwrap()
}

pub fn b64(data: &[u8]) -> String {
    hub::base64::encode_url(data)
}

/// A made-up authenticator with one P-256 key. Its fields can be changed
/// to make a bad ceremony.
pub struct Authenticator {
    pub key: EcdsaKeyPair,
    pub credential_id: Vec<u8>,
    pub rp_id: String,
    pub origin: String,
    pub flags: u8,
    pub counter: u32,
}

impl Authenticator {
    pub fn new() -> Authenticator {
        let rng = RingRandom::new();
        Authenticator {
            key: EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, P256_PKCS8, &rng)
                .unwrap(),
            credential_id: (0u8..32).collect(),
            rp_id: RP_ID.to_string(),
            origin: ORIGIN.to_string(),
            flags: 0x05,
            counter: 0,
        }
    }

    pub fn public_key(&self) -> Vec<u8> {
        self.key.public_key().as_ref().to_vec()
    }

    pub fn client_data(&self, kind: &str, challenge: &str) -> Vec<u8> {
        format!(
            "{{\"type\":\"{kind}\",\"challenge\":\"{challenge}\",\"origin\":\"{}\",\"crossOrigin\":false}}",
            self.origin
        )
        .into_bytes()
    }

    pub fn rp_hash(&self) -> Vec<u8> {
        ring::digest::digest(&ring::digest::SHA256, self.rp_id.as_bytes())
            .as_ref()
            .to_vec()
    }

    /// The COSE key of the public key.
    pub fn cose_key(&self) -> Vec<u8> {
        let p = self.public_key();
        let mut k = vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20];
        k.extend_from_slice(&p[1..33]);
        k.extend_from_slice(&[0x22, 0x58, 0x20]);
        k.extend_from_slice(&p[33..65]);
        k
    }

    pub fn registration_auth_data(&self) -> Vec<u8> {
        let mut d = self.rp_hash();
        d.push(self.flags | 0x40);
        d.extend_from_slice(&self.counter.to_be_bytes());
        d.extend_from_slice(&[0u8; 16]);
        d.extend_from_slice(
            &u16::try_from(self.credential_id.len())
                .unwrap()
                .to_be_bytes(),
        );
        d.extend_from_slice(&self.credential_id);
        d.extend_from_slice(&self.cose_key());
        d
    }

    /// An attestation object with fmt `none` around `auth_data`.
    pub fn attestation_object(auth_data: &[u8]) -> Vec<u8> {
        let mut o = vec![0xa3, 0x63];
        o.extend_from_slice(b"fmt");
        o.extend_from_slice(&[0x64]);
        o.extend_from_slice(b"none");
        o.push(0x67);
        o.extend_from_slice(b"attStmt");
        o.push(0xa0);
        o.push(0x68);
        o.extend_from_slice(b"authData");
        o.extend_from_slice(&[0x59]);
        o.extend_from_slice(&u16::try_from(auth_data.len()).unwrap().to_be_bytes());
        o.extend_from_slice(auth_data);
        o
    }

    /// The body of `/auth/register/finish` for `options`.
    pub fn register_body(&self, options: &Value, setup_code: Option<&str>) -> Value {
        let challenge = options["challenge"].as_str().unwrap();
        let cd = self.client_data("webauthn.create", challenge);
        let att = Self::attestation_object(&self.registration_auth_data());
        let mut body = json!({
            "id": b64(&self.credential_id),
            "rawId": b64(&self.credential_id),
            "type": "public-key",
            "response": {"clientDataJSON": b64(&cd), "attestationObject": b64(&att)}
        });
        if let Some(code) = setup_code {
            body["setup_code"] = json!(code);
        }
        body
    }

    pub fn assertion_auth_data(&self) -> Vec<u8> {
        let mut d = self.rp_hash();
        d.push(self.flags);
        d.extend_from_slice(&self.counter.to_be_bytes());
        d
    }

    /// The body of `/auth/login/finish` for `options`.
    pub fn login_body(&self, options: &Value) -> Value {
        let challenge = options["challenge"].as_str().unwrap();
        let cd = self.client_data("webauthn.get", challenge);
        let ad = self.assertion_auth_data();
        let mut signed = ad.clone();
        signed.extend_from_slice(ring::digest::digest(&ring::digest::SHA256, &cd).as_ref());
        let sig = self.key.sign(&RingRandom::new(), &signed).unwrap();
        json!({
            "id": b64(&self.credential_id),
            "rawId": b64(&self.credential_id),
            "type": "public-key",
            "response": {
                "clientDataJSON": b64(&cd),
                "authenticatorData": b64(&ad),
                "signature": b64(sig.as_ref())
            }
        })
    }
}

pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    /// The `name=value` of the session cookie this reply sets, if it does.
    pub fn cookie(&self) -> Option<String> {
        self.headers
            .get_all("set-cookie")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find(|v| v.starts_with(COOKIE))
            .map(|v| v.split(';').next().unwrap().to_string())
    }
}

/// A request with exactly the headers given.
pub async fn send(
    router: &Router,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> Reply {
    let mut b = Request::builder().method(method).uri(path);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let res = router
        .clone()
        .oneshot(b.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    let body = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap()
        .to_vec();
    Reply {
        status,
        headers,
        body,
    }
}

/// A GET with the right Host and, when given, the cookie.
pub async fn get_as(router: &Router, path: &str, cookie: Option<&str>) -> Reply {
    let mut h = vec![("host", HOST)];
    if let Some(c) = cookie {
        h.push(("cookie", c));
    }
    send(router, "GET", path, &h, vec![]).await
}

/// A POST of JSON with the right Host, Origin and Content-Type.
pub async fn post_as(router: &Router, path: &str, cookie: Option<&str>, body: &Value) -> Reply {
    let mut h = vec![
        ("host", HOST),
        ("origin", ORIGIN),
        ("content-type", "application/json"),
    ];
    if let Some(c) = cookie {
        h.push(("cookie", c));
    }
    send(router, "POST", path, &h, serde_json::to_vec(body).unwrap()).await
}

/// Registers the authenticator in first run.
pub async fn register_first_run(router: &Router, a: &Authenticator) -> Reply {
    let start = post_as(
        router,
        "/auth/register/start",
        None,
        &json!({"setup_code": SETUP_CODE}),
    )
    .await;
    assert_eq!(start.status, StatusCode::OK);
    let body = a.register_body(&start.json(), Some(SETUP_CODE));
    post_as(router, "/auth/register/finish", None, &body).await
}

/// One sign-in ceremony. `cookie` is sent when given.
pub async fn login(router: &Router, a: &Authenticator, cookie: Option<&str>) -> Reply {
    let start = post_as(router, "/auth/login/start", cookie, &json!({})).await;
    assert_eq!(start.status, StatusCode::OK);
    let body = a.login_body(&start.json());
    post_as(router, "/auth/login/finish", cookie, &body).await
}

/// Registers a passkey in first run, signs in, and returns the cookie
/// (`name=value`). The hub must have `[auth]` and the setup code of
/// [`SETUP_CODE`].
pub async fn sign_in(hub: &hub::Hub) -> String {
    let a = Authenticator::new();
    let reg = register_first_run(&hub.public, &a).await;
    assert_eq!(reg.status, StatusCode::OK);
    let res = login(&hub.public, &a, None).await;
    assert_eq!(res.status, StatusCode::OK);
    res.cookie().expect("a cookie")
}

pub mod fake_backend;
