//! The signing key parser and the tag signature (P3-03), against tag objects
//! that real git made with a throwaway key (`gpg.format=ssh`).

use hub::base64;
use hub::config::Config;
use hub::release_rules::{Candidate, check as rules_check};
use hub::signing::{
    KeyError, SignedTag, SigningKey, Tagger, payload, rfc3339, sign_tag, valid_tagger_email,
    valid_tagger_name,
};
use hub::sources::github::{CheckRun, RefStatuses};
use hub::version_file::{self, Matched};

const KEY_FILE: &[u8] = include_bytes!("keys/throwaway-ed25519-openssh");
const SHA1_OBJECT: &str = include_str!("../../../fixtures/signing/git_tag_object_sha1.txt");
const SHA256_OBJECT: &str = include_str!("../../../fixtures/signing/git_tag_object_sha256.txt");
const SHA1_COMMIT: &str = "3409cbe932d0ad26876c5c6cd0323b6b813b441c";
const SHA256_COMMIT: &str = "cf3135055a8756bd7a54b095032cc319ce7592fc09ca27cb51162de722a19c0c";
const SECS: u64 = 1_797_411_600;
const BASE: &str = "[server]\nlisten = \"127.0.0.1:1\"\nadmin_listen = \"127.0.0.1:2\"\n[storage]\ndatabase = \"x.db\"\n";
const BEGIN: &str = concat!("-----BEGIN OPENSSH ", "PRIVATE KEY-----\n");
const END: &str = concat!("-----END OPENSSH ", "PRIVATE KEY-----\n");

fn key_b64() -> String {
    base64::encode_std(KEY_FILE)
}

fn key() -> SigningKey {
    SigningKey::from_b64(&key_b64()).unwrap()
}

fn tagger() -> Tagger {
    Tagger {
        name: "ninja-admin-hub".into(),
        email: "tagger@example.com".into(),
    }
}

/// A `Matched` made through the real chain, never by hand.
fn matched(commit: &str, tag: &str) -> Matched {
    let text = format!("{BASE}\n[[service]]\nname = \"svc\"\nrepo = \"O/svc\"\nrelease = {{}}\n");
    let service = Config::parse(&text, "t.toml").unwrap().services.remove(0);
    let runs = vec![CheckRun {
        name: "check".into(),
        status: "completed".into(),
        conclusion: Some("success".into()),
    }];
    let statuses = RefStatuses {
        sha: commit.into(),
        statuses: vec![],
    };
    let cand = Candidate {
        commit,
        on_default_branch: true,
        check_runs: &runs,
        statuses: &statuses,
    };
    let allowed = rules_check(&service, &cand, &[], tag).unwrap();
    version_file::check(&allowed, tag.trim_start_matches('v')).unwrap()
}

/// What git stores: the signed text, then the armour after the message.
fn whole(s: &SignedTag) -> String {
    let head = s.payload().strip_suffix("Release v1.2.3\n").unwrap();
    format!("{head}{}", s.message())
}

#[test]
fn the_fingerprint_is_ssh_keygens() {
    assert_eq!(
        key().fingerprint(),
        "SHA256:QfToW2S+8HcpZ258qUNDfEOtXAPFtqKQgmsDKSZFEo4"
    );
}

#[test]
fn a_40_character_commit_gives_the_bytes_git_made() {
    let s = sign_tag(&matched(SHA1_COMMIT, "v1.2.3"), &key(), &tagger(), SECS);
    assert_eq!(whole(&s), SHA1_OBJECT);
    assert_eq!(s.date(), "2026-12-16T09:00:00Z");
}

#[test]
fn a_64_character_commit_gives_the_bytes_git_made() {
    let s = sign_tag(&matched(SHA256_COMMIT, "v1.2.3"), &key(), &tagger(), SECS);
    assert_eq!(whole(&s), SHA256_OBJECT);
    assert_eq!(
        s.payload(),
        payload(SHA256_COMMIT, "v1.2.3", &tagger(), SECS)
    );
    assert!(
        s.message()
            .starts_with("Release v1.2.3\n-----BEGIN SSH SIGNATURE-----\n")
    );
    assert!(s.message().ends_with("-----END SSH SIGNATURE-----\n"));
}

#[test]
fn the_signature_is_the_same_each_time() {
    let a = sign_tag(&matched(SHA1_COMMIT, "v1.2.3"), &key(), &tagger(), SECS);
    let b = sign_tag(&matched(SHA1_COMMIT, "v1.2.3"), &key(), &tagger(), SECS);
    assert_eq!(a, b);
}

#[test]
fn the_date_text_is_right_at_the_known_seconds() {
    assert_eq!(rfc3339(946_684_800), "2000-01-01T00:00:00Z");
    assert_eq!(rfc3339(1_797_411_600), "2026-12-16T09:00:00Z");
    assert_eq!(rfc3339(1_803_859_200), "2027-03-01T00:00:00Z");
    assert_eq!(rfc3339(1_835_481_599), "2028-02-29T23:59:59Z");
}

// ---- the parser ----

/// The decoded OpenSSH body of the throwaway key.
fn body() -> Vec<u8> {
    let t = String::from_utf8(KEY_FILE.to_vec()).unwrap();
    let lines: Vec<&str> = t.lines().collect();
    base64::decode_std(&lines[1..lines.len() - 1].concat()).unwrap()
}

fn armour(body: &[u8]) -> String {
    let b = base64::encode_std(body);
    let mut out = String::from(BEGIN);
    for c in b.as_bytes().chunks(70) {
        out.push_str(std::str::from_utf8(c).unwrap());
        out.push('\n');
    }
    out.push_str(END);
    out
}

fn parse_body(b: &[u8]) -> Result<SigningKey, KeyError> {
    SigningKey::from_b64(&base64::encode_std(armour(b).as_bytes()))
}

fn err(r: Result<SigningKey, KeyError>) -> KeyError {
    r.unwrap_err()
}

/// Offset of the private section's first byte: the last 152 bytes.
fn private_at(b: &[u8]) -> usize {
    b.len() - 152
}

#[test]
fn the_rebuilt_body_parses() {
    assert!(parse_body(&body()).is_ok());
}

#[test]
fn bad_text_and_armour_are_refused() {
    assert_eq!(err(SigningKey::from_b64("!!!")), KeyError::Encoding);
    assert_eq!(
        err(SigningKey::from_b64(&base64::encode_std(&[0xff, 0xfe]))),
        KeyError::Encoding
    );
    assert_eq!(
        err(SigningKey::from_b64(&base64::encode_std(b"hello"))),
        KeyError::Armour
    );
    let mut t = String::from_utf8(KEY_FILE.to_vec()).unwrap();
    t.push_str("x\n");
    assert_eq!(
        err(SigningKey::from_b64(&base64::encode_std(t.as_bytes()))),
        KeyError::Armour
    );
}

#[test]
fn the_magic_is_checked() {
    let mut b = body();
    b[0] = b'x';
    assert_eq!(err(parse_body(&b)), KeyError::Magic);
}

#[test]
fn an_encrypted_key_is_refused() {
    let mut b = body();
    b[15 + 4..15 + 8].copy_from_slice(b"aes2");
    assert_eq!(err(parse_body(&b)), KeyError::Encrypted);
    let mut b = body();
    b[15 + 8 + 4..15 + 8 + 8].copy_from_slice(b"bcry");
    assert_eq!(err(parse_body(&b)), KeyError::Encrypted);
}

#[test]
fn two_keys_are_refused() {
    let mut b = body();
    b[15 + 8 + 8 + 4 + 3] = 2;
    assert_eq!(err(parse_body(&b)), KeyError::KeyCount);
}

#[test]
fn a_wrong_key_type_is_refused() {
    let mut b = body();
    // The public blob follows its length (4): then the type's length (4).
    let at = 15 + 8 + 8 + 4 + 4 + 4;
    let _ = at;
    b[at + 4] = b'x';
    assert_eq!(err(parse_body(&b)), KeyError::KeyType);
}

#[test]
fn check_numbers_must_be_equal() {
    let mut b = body();
    let at = private_at(&b);
    b[at] ^= 1;
    assert_eq!(err(parse_body(&b)), KeyError::CheckNumbers);
}

#[test]
fn the_public_halves_must_agree() {
    let mut b = body();
    // Last byte of the 64 private bytes: then the comment (4 + 18) and 3
    // bytes of padding.
    let at = b.len() - 3 - 4 - 18 - 1;
    b[at] ^= 1;
    assert_eq!(err(parse_body(&b)), KeyError::PublicMismatch);
}

#[test]
fn padding_and_trailing_bytes_are_refused() {
    let mut b = body();
    let n = b.len();
    b[n - 1] = 9;
    assert_eq!(err(parse_body(&b)), KeyError::Padding);
    let mut b = body();
    b.push(0);
    assert_eq!(err(parse_body(&b)), KeyError::Trailing);
}

#[test]
fn a_cut_key_is_refused() {
    let b = body();
    assert_eq!(err(parse_body(&b[..b.len() - 40])), KeyError::Truncated);
    assert_eq!(err(parse_body(&b[..10])), KeyError::Truncated);
}

#[test]
fn no_error_or_debug_holds_the_key() {
    let whole_b64 = key_b64();
    let k = key();
    assert_eq!(format!("{k:?}"), "SigningKey(<set>)");
    let mut bad = body();
    let at = bad.len() - 3 - 4 - 18 - 1;
    bad[at] ^= 1;
    let e = parse_body(&bad).unwrap_err();
    for text in [format!("{e}"), format!("{e:?}")] {
        assert!(!text.contains(&whole_b64));
        assert!(text.len() < 40);
    }
}

// ---- the tagger ----

#[test]
fn tagger_names() {
    for ok in ["ninja-admin-hub", "A", "a b", "Hub 2.0_x"] {
        assert!(valid_tagger_name(ok), "{ok}");
    }
    for bad in [
        "",
        " a",
        "a ",
        "a  b",
        "-a",
        "a-",
        "a,b",
        "a<b",
        "a>b",
        "a:b",
        "a\"b",
        "a\nb",
        "é",
        "a.",
        "a_",
        &"a".repeat(101),
    ] {
        assert!(!valid_tagger_name(bad), "{bad:?}");
    }
    assert!(valid_tagger_name(&"a".repeat(100)));
}

#[test]
fn tagger_emails() {
    for ok in ["a@b", "tagger@example.com", "a.b+c_d-e@x.org"] {
        assert!(valid_tagger_email(ok), "{ok}");
    }
    for bad in [
        "",
        "a@",
        "@b",
        "ab",
        "a@b@c",
        ".a@b",
        "a@b.",
        "a b@c",
        "a<b@c",
        "a@b>",
        "é@b",
        &format!("{}@b", "a".repeat(253)),
    ] {
        assert!(!valid_tagger_email(bad), "{bad:?}");
    }
}

#[test]
fn trailing_bytes_in_the_public_blob_are_refused() {
    let mut b = body();
    assert_eq!(b[39..43], 51u32.to_be_bytes());
    b.insert(94, 0);
    b[39..43].copy_from_slice(&52u32.to_be_bytes());
    assert_eq!(err(parse_body(&b)), KeyError::Trailing);
}

#[test]
fn the_private_sections_public_key_must_match_the_outer_one() {
    let mut b = body();
    let at = private_at(&b);
    assert_eq!(b[at + 27..at + 59], b[62..94]);
    assert_eq!(b[at + 95..at + 127], b[62..94]);
    b[at + 27] ^= 1;
    assert_eq!(err(parse_body(&b)), KeyError::PublicMismatch);
}

#[test]
fn a_signed_tags_debug_shows_lengths_only() {
    let s = sign_tag(&matched(SHA1_COMMIT, "v1.2.3"), &key(), &tagger(), SECS);
    let want = format!(
        "SignedTag {{ tag_len: {}, commit_len: {}, message_len: {}, payload_len: {}, .. }}",
        s.tag().len(),
        s.commit().len(),
        s.message().len(),
        s.payload().len()
    );
    assert_eq!(format!("{s:?}"), want);
    for text in [format!("{s:?}"), format!("{s:#?}")] {
        for secret in [
            "ninja-admin-hub",
            "tagger@example.com",
            SHA1_COMMIT,
            "v1.2.3",
            "SSH SIGNATURE",
            s.payload(),
        ] {
            assert!(!text.contains(secret), "{secret}");
        }
    }
}
