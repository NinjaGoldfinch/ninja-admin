//! The base64 functions and the GitHub App sign-in (P1-01). No network.
//!
//! The RSA key is the throwaway one under `tests/keys`.

mod common;

use hub::base64::{decode_std, decode_url, encode_std, encode_url};
use hub::sources::SourceError;
use hub::sources::github_app::{
    AppKey, GitHubApp, InstallationToken, READ_PERMISSIONS, TOKEN_LIFETIME_SECS, TokenCache, jwt,
    parse_token_answer, token_request_body,
};
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};

const NOW: u64 = 1_700_000_000;

// ---- base64 ----

const VECTORS: [(&str, &str); 7] = [
    ("", ""),
    ("f", "Zg=="),
    ("fo", "Zm8="),
    ("foo", "Zm9v"),
    ("foob", "Zm9vYg=="),
    ("fooba", "Zm9vYmE="),
    ("foobar", "Zm9vYmFy"),
];

#[test]
fn standard_base64_matches_the_rfc_4648_vectors() {
    for (plain, coded) in VECTORS {
        assert_eq!(encode_std(plain.as_bytes()), coded);
        assert_eq!(decode_std(coded).unwrap(), plain.as_bytes());
    }
}

#[test]
fn url_base64_has_no_padding_and_its_own_alphabet() {
    for (plain, coded) in VECTORS {
        let unpadded = coded.trim_end_matches('=');
        assert_eq!(encode_url(plain.as_bytes()), unpadded);
        assert_eq!(decode_url(unpadded).unwrap(), plain.as_bytes());
    }
    assert_eq!(encode_url(&[0xfb, 0xff]), "-_8");
    assert_eq!(encode_std(&[0xfb, 0xff]), "+/8=");
    assert_eq!(decode_url("-_8").unwrap(), [0xfb, 0xff]);
    assert_eq!(
        encode_url(br#"{"alg":"RS256","typ":"JWT"}"#),
        "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9"
    );
}

#[test]
fn every_byte_value_round_trips() {
    let all: Vec<u8> = (0..=255).collect();
    for n in 0..all.len() {
        assert_eq!(decode_std(&encode_std(&all[..n])).unwrap(), &all[..n]);
        assert_eq!(decode_url(&encode_url(&all[..n])).unwrap(), &all[..n]);
    }
}

#[test]
fn bad_base64_is_refused() {
    for bad in [
        "Z", "Zg", "Zg=", "Zg===", "Zm9v=", "Z===", "Zm 9v", "Zm9v\\n", "-_8=", "Zh==", "Zm9=",
        "=Zg=", "Zg==Zg==",
    ] {
        assert!(decode_std(bad).is_err(), "{bad:?}");
    }
    for bad in ["Z", "Zg==", "+/8", "Zm9v ", "Zh", "Zm9"] {
        assert!(decode_url(bad).is_err(), "{bad:?}");
    }
    assert_eq!(
        decode_std("Zh==").unwrap_err().to_string(),
        "not valid base64"
    );
}

// ---- the key ----

fn app_from(pem: &str) -> GitHubApp {
    GitHubApp {
        client_id: "Iv1.0123456789abcdef".into(),
        installation_id: 42,
        key: AppKey::from_pem(pem).expect("the test key"),
    }
}

#[test]
fn both_key_formats_are_read_and_garbage_is_not() {
    assert!(AppKey::from_pem(common::KEY_PKCS1).is_ok());
    assert!(AppKey::from_pem(common::KEY_PKCS8).is_ok());
    assert!(AppKey::from_pem_b64(&common::key_b64()).is_ok());
    assert!(AppKey::from_pem_b64(&format!("  {}\n", common::key_b64())).is_ok());
    let truncated = &common::KEY_PKCS1[..common::KEY_PKCS1.len() / 2];
    let mut bad = vec![
        String::new(),
        "not a pem file".to_string(),
        truncated.to_string(),
        // The right armour, a body that is no key.
        common::KEY_PKCS1.replace('A', "B").replace('Q', "R"),
    ];
    bad.push(common::KEY_PKCS1.replacen("RSA ", "", 2));
    for pem in &bad {
        assert!(AppKey::from_pem(pem).is_err());
    }
    for line in ["", "!!!", "bm90IGEga2V5", &encode_std(b"not a pem file")] {
        let err = AppKey::from_pem_b64(line).unwrap_err();
        assert_eq!(err.to_string(), "not a usable RSA key");
    }
}

#[test]
fn the_key_and_the_app_print_nothing() {
    let app = app_from(common::KEY_PKCS1);
    assert_eq!(format!("{app:?}"), "GitHubApp(<set>)");
    assert_eq!(format!("{:?}", app.key), "AppKey(<set>)");
    assert!(!format!("{app:?}").contains(&app.client_id));
}

// ---- the JSON Web Token ----

fn verify(token: &str) -> bool {
    let (signed, signature) = token.rsplit_once('.').unwrap();
    let signature = decode_url(signature).unwrap();
    UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, common::KEY_PUBLIC_DER)
        .verify(signed.as_bytes(), &signature)
        .is_ok()
}

#[test]
fn the_jwt_has_the_header_the_claims_and_a_good_signature_for_both_key_formats() {
    for pem in [common::KEY_PKCS1, common::KEY_PKCS8] {
        let app = app_from(pem);
        let token = jwt(&app, NOW).unwrap();
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0], "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9");
        let claims = String::from_utf8(decode_url(parts[1]).unwrap()).unwrap();
        assert_eq!(
            claims,
            format!(
                r#"{{"iat":{},"exp":{},"iss":"Iv1.0123456789abcdef"}}"#,
                NOW - 60,
                NOW + 540
            )
        );
        assert!(verify(&token));
    }
}

#[test]
fn a_changed_payload_or_signature_does_not_verify() {
    let app = app_from(common::KEY_PKCS1);
    let token = jwt(&app, NOW).unwrap();
    let other = jwt(&app, NOW + 1).unwrap();
    let parts: Vec<&str> = token.split('.').collect();
    let others: Vec<&str> = other.split('.').collect();
    let forged = format!("{}.{}.{}", parts[0], others[1], parts[2]);
    assert!(verify(&token));
    assert!(!verify(&forged));
}

#[test]
fn the_jwt_lives_under_ten_minutes() {
    let app = app_from(common::KEY_PKCS1);
    let token = jwt(&app, NOW).unwrap();
    let claims: serde_json::Value =
        serde_json::from_slice(&decode_url(token.split('.').nth(1).unwrap()).unwrap()).unwrap();
    let (iat, exp) = (
        claims["iat"].as_u64().unwrap(),
        claims["exp"].as_u64().unwrap(),
    );
    assert!(exp - iat <= 600 && exp - NOW <= 9 * 60 && NOW - iat == 60);
}

// ---- the installation token ----

#[test]
fn the_token_request_asks_for_read_on_exactly_seven_permissions() {
    let body: serde_json::Value = serde_json::from_str(&token_request_body()).unwrap();
    let permissions = body["permissions"].as_object().unwrap();
    assert_eq!(body.as_object().unwrap().len(), 1);
    assert_eq!(permissions.len(), 7);
    for name in [
        "metadata",
        "contents",
        "pull_requests",
        "checks",
        "statuses",
        "deployments",
        "actions",
    ] {
        assert_eq!(permissions[name], "read", "{name}");
        assert!(READ_PERMISSIONS.contains(&name));
    }
}

fn answer(token: &str, permissions: &str) -> Vec<u8> {
    format!(r#"{{"token":"{token}","expires_at":"x","permissions":{permissions}}}"#).into_bytes()
}

#[test]
fn a_token_answer_must_grant_read_and_nothing_else() {
    let ok = parse_token_answer(&answer("tok-1", r#"{"metadata":"read","actions":"read"}"#));
    assert_eq!(ok.unwrap().expose(), "tok-1");
    // `expires_at` is not read: it may be missing or nonsense.
    assert!(parse_token_answer(br#"{"token":"t","permissions":{}}"#).is_ok());
    for (body, kind) in [
        (answer("t", r#"{"actions":"write"}"#), "refused"),
        (
            answer("t", r#"{"metadata":"read","contents":"write"}"#),
            "refused",
        ),
        (answer("t", r#"{"administration":"read"}"#), "refused"),
        (answer("t", r#"{"metadata":"admin"}"#), "refused"),
        (answer("t", r#"{"metadata":1}"#), "refused"),
        (br#"{"token":"t"}"#.to_vec(), "malformed"),
        (br#"{"token":"t","permissions":null}"#.to_vec(), "malformed"),
        (answer("", "{}"), "malformed"),
        (answer("a b", "{}"), "malformed"),
        (answer("t\\u00e9", "{}"), "malformed"),
        (b"not json".to_vec(), "malformed"),
        (b"{}".to_vec(), "malformed"),
    ] {
        match (parse_token_answer(&body).err(), kind) {
            (Some(SourceError::Refused(_)), "refused")
            | (Some(SourceError::Malformed(_)), "malformed") => {}
            (other, _) => panic!("{other:?} for {}", String::from_utf8_lossy(&body)),
        }
    }
}

fn token(text: &str) -> InstallationToken {
    parse_token_answer(&answer(text, "{}")).unwrap()
}

#[test]
fn a_cached_token_is_current_for_fifty_minutes_from_when_it_was_made() {
    let mut cache = TokenCache::default();
    assert!(cache.current(NOW).is_none());
    cache.store(token("tok-a"), NOW);
    assert_eq!(TOKEN_LIFETIME_SECS, 3000);
    assert_eq!(cache.current(NOW), Some("tok-a"));
    assert_eq!(cache.current(NOW + 2999), Some("tok-a"));
    assert!(cache.current(NOW + 3000).is_none());
    assert!(cache.current(NOW + 4000).is_none());
    // A clock that went back is not trusted.
    assert!(cache.current(NOW - 1).is_none());
    cache.store(token("tok-b"), NOW + 3000);
    assert_eq!(cache.current(NOW + 3000), Some("tok-b"));
    cache.clear();
    assert!(cache.current(NOW + 3000).is_none());
}

#[test]
fn a_token_and_its_cache_print_nothing() {
    let mut cache = TokenCache::default();
    assert_eq!(format!("{cache:?}"), "TokenCache(<empty>)");
    cache.store(token("tok-secret"), NOW);
    assert_eq!(format!("{cache:?}"), "TokenCache(<set>)");
}

// ---- the per-bump token (P3-05) ----

mod bump_token {
    use hub::sources::github_app::{
        DispatchTokenError, bump_token_request_body, parse_bump_token_answer,
        parse_contents_token_answer, parse_dispatch_token_answer, parse_token_answer,
    };

    const REPO: &str = "NinjaGoldfinch/riot-proxy";

    fn body(token: &str, permissions: &str, selection: &str, repos: &str) -> Vec<u8> {
        format!(
            r#"{{"token":"{token}","permissions":{permissions},"repository_selection":"{selection}","repositories":{repos}}}"#
        )
        .into_bytes()
    }

    fn one(name: &str) -> String {
        format!(r#"[{{"id":1,"name":"x","full_name":"{name}"}}]"#)
    }

    const BOTH: &str = r#"{"contents":"write","pull_requests":"write"}"#;

    #[test]
    fn the_request_body_asks_for_one_repository_and_the_two_writes() {
        let v: serde_json::Value =
            serde_json::from_str(&bump_token_request_body("riot-proxy")).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "repositories": ["riot-proxy"],
                "permissions": { "contents": "write", "pull_requests": "write" }
            })
        );
    }

    #[test]
    fn both_writes_pass_with_and_without_metadata_read() {
        let t = parse_bump_token_answer(&body("tok-b", BOTH, "selected", &one(REPO)), REPO);
        assert_eq!(t.unwrap().expose(), "tok-b");
        let with = r#"{"contents":"write","pull_requests":"write","metadata":"read"}"#;
        assert!(parse_bump_token_answer(&body("t", with, "selected", &one(REPO)), REPO).is_ok());
        // The repository name is compared without regard to ASCII case.
        let lower = one("ninjagoldfinch/RIOT-proxy");
        assert!(parse_bump_token_answer(&body("t", BOTH, "selected", &lower), REPO).is_ok());
    }

    #[test]
    fn anything_else_is_refused() {
        let sel = one(REPO);
        let cases: Vec<(&str, Vec<u8>)> = vec![
            (
                "pull_requests read only",
                body(
                    "t",
                    r#"{"contents":"write","pull_requests":"read"}"#,
                    "selected",
                    &sel,
                ),
            ),
            (
                "pull_requests missing",
                body("t", r#"{"contents":"write"}"#, "selected", &sel),
            ),
            (
                "contents missing",
                body("t", r#"{"pull_requests":"write"}"#, "selected", &sel),
            ),
            (
                "contents read",
                body(
                    "t",
                    r#"{"contents":"read","pull_requests":"write"}"#,
                    "selected",
                    &sel,
                ),
            ),
            (
                "an extra permission",
                body(
                    "t",
                    r#"{"contents":"write","pull_requests":"write","actions":"write"}"#,
                    "selected",
                    &sel,
                ),
            ),
            (
                "metadata write",
                body(
                    "t",
                    r#"{"contents":"write","pull_requests":"write","metadata":"write"}"#,
                    "selected",
                    &sel,
                ),
            ),
            ("selection all", body("t", BOTH, "all", &sel)),
            (
                "two repositories",
                body(
                    "t",
                    BOTH,
                    "selected",
                    &format!(
                        r#"[{{"full_name":"{REPO}"}},{{"full_name":"NinjaGoldfinch/other"}}]"#
                    ),
                ),
            ),
            (
                "another repository",
                body("t", BOTH, "selected", &one("NinjaGoldfinch/other")),
            ),
            ("no repositories", body("t", BOTH, "selected", "[]")),
            (
                "no permissions",
                format!(
                    r#"{{"token":"t","repository_selection":"selected","repositories":{}}}"#,
                    one(REPO)
                )
                .into_bytes(),
            ),
            (
                "no selection",
                format!(
                    r#"{{"token":"t","permissions":{BOTH},"repositories":{}}}"#,
                    one(REPO)
                )
                .into_bytes(),
            ),
            (
                "no repositories field",
                format!(
                    r#"{{"token":"t","permissions":{BOTH},"repository_selection":"selected"}}"#
                )
                .into_bytes(),
            ),
        ];
        for (what, b) in cases {
            let r = parse_bump_token_answer(&b, REPO);
            assert_eq!(r.err(), Some(DispatchTokenError::TooWide), "{what}");
        }
        for b in [&b"not json"[..], b"{}", b"[]"] {
            let r = parse_bump_token_answer(b, REPO);
            assert_eq!(r.err(), Some(DispatchTokenError::Malformed));
        }
        let r = parse_bump_token_answer(&body("a b", BOTH, "selected", &sel), REPO);
        assert_eq!(r.err(), Some(DispatchTokenError::Malformed));
    }

    #[test]
    fn the_other_checks_refuse_each_others_answers() {
        let sel = one(REPO);
        let contents = body("t", r#"{"contents":"write"}"#, "selected", &sel);
        let bump = body("t", BOTH, "selected", &sel);
        assert!(parse_bump_token_answer(&contents, REPO).is_err());
        assert!(parse_contents_token_answer(&bump, REPO).is_err());
        assert!(parse_dispatch_token_answer(&bump, REPO).is_err());
        // The everyday check refuses any write.
        assert!(parse_token_answer(&bump).is_err());
        let read = body(
            "t",
            r#"{"contents":"read","pull_requests":"read"}"#,
            "selected",
            &sel,
        );
        assert!(parse_token_answer(&read).is_ok());
        assert!(parse_bump_token_answer(&read, REPO).is_err());
    }

    #[test]
    fn the_everyday_request_still_asks_for_read_only() {
        let v: serde_json::Value = serde_json::from_str(&super::token_request_body()).unwrap();
        let p = v["permissions"].as_object().unwrap();
        assert_eq!(p["pull_requests"], "read");
        assert!(p.values().all(|l| l == "read"));
        assert_eq!(p.len(), super::READ_PERMISSIONS.len());
    }
}
