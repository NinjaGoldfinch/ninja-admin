//! The WebAuthn checks against the vectors of the W3C specification's "Test
//! Vectors" section (all with RP id `example.org`), and against made-up
//! credentials built with the throwaway key.

mod common;

use hub::auth::cbor;
use hub::auth::webauthn::{
    Refusal, parse_auth_data, parse_client_data, verify_assertion, verify_registration,
};
use ring::digest::{SHA256, digest};

use common::{hex, unhex};

const RP: &str = "example.org";
const ORIGIN: &str = "https://example.org";

// V-REG: a registration (packed, self attestation, flags 0x5d, counter 0).
const REG_CHALLENGE: &str = "7869c2b772d4b58eba9378cf8f29e26cf935aa77df0da89fa99c0bdc0a76f7e5";
const REG_CLIENT_DATA: &str = r#"{"type":"webauthn.create","challenge":"eGnCt3LUtY66k3jPjynibPk1qnffDaifqZwL3Ap29-U","origin":"https://example.org","crossOrigin":false,"extraData":"clientDataJSON may be extended with additional fields in the future, such as this: U9hTXvKE2URkMnb_0xYHVg"}"#;
const REG_ATTESTATION: &str = "a363666d74667061636b65646761747453746d74a263616c672663736967584630440220067a20754ab925005dbf378097c92120031581c73228d1fb4f5b881bcd7da98302207fc7b147558c7c0eba3af18bd9d121fa3d3a26d17fe3f220272178f473b6006d68617574684461746158a4bfabc37432958b063360d3ad6461c9c4735ae7f8edd46592a5e0f01452b2e4b55d00000000df850e09db6afbdfab51697791506cfc0020455ef34e2043a87db3d4afeb39bbcb6cc32df9347c789a865ecdca129cbef58ca5010203262001215820eb151c8176b225cc651559fecf07af450fd85802046656b34c18f6cf193843c5225820927b8aa427a2be1b8834d233a2d34f61f13bfd44119c325d5896e183fee484f2";
const REG_CREDENTIAL_ID: &str = "455ef34e2043a87db3d4afeb39bbcb6cc32df9347c789a865ecdca129cbef58c";
const REG_PUBLIC_KEY: &str = "04eb151c8176b225cc651559fecf07af450fd85802046656b34c18f6cf193843c5927b8aa427a2be1b8834d233a2d34f61f13bfd44119c325d5896e183fee484f2";

// V-AUTH: a sign-in (flags 0x0d, counter 0).
const AUTH_KEY: &str = "041cf27f25da591208a4239c2e324f104f585525479a29edeedd830f48e77aeae559e4b7da6c0106e206ce390c93ab98a15a5ec3887e57f0cc2bece803b920c423";
const AUTH_CHALLENGE: &str = "b1106fa46a57bef1781511c0557dc898a03413d5f0f17d244630c194c7e1adb5";
const AUTH_DATA: &str =
    "bfabc37432958b063360d3ad6461c9c4735ae7f8edd46592a5e0f01452b2e4b50d00000000";
const AUTH_CLIENT_DATA: &str = r#"{"type":"webauthn.get","challenge":"sRBvpGpXvvF4FRHAVX3ImKA0E9Xw8X0kRjDBlMfhrbU","origin":"https://example.org","crossOrigin":false,"extraData":"clientDataJSON may be extended with additional fields in the future, such as this: AZMwyMxIbD8-uguFNp6r8Q"}"#;
const AUTH_SIGNATURE: &str = "30450220694969d3ee928de6f02ef23a9c644d7d779916451734a94b432542f498a1ebe90221008b0819c824218a97152cd099c55bfb1477b29d900a49a64018314f9bfccda163";

// V-NOUV: a sign-in with no user verification (flags 0x19).
const NOUV_KEY: &str = "04afefa16f97ca9b2d23eb86ccb64098d20db90856062eb249c33a9b672f26df61930a56b87a2fca66334b03458abf879717c12cc68ed73290af2e2664796b9220";
const NOUV_CHALLENGE: &str = "39c0e7521417ba54d43e8dc95174f423dee9bf3cd804ff6d65c857c9abf4d408";
const NOUV_DATA: &str =
    "bfabc37432958b063360d3ad6461c9c4735ae7f8edd46592a5e0f01452b2e4b51900000000";
const NOUV_CLIENT_DATA: &str = r#"{"type":"webauthn.get","challenge":"OcDnUhQXulTUPo3JUXT0I97pvzzYBP9tZchXyav01Ag","origin":"https://example.org","crossOrigin":false}"#;
const NOUV_SIGNATURE: &str = "3046022100f50a4e2e4409249c4a853ba361282f09841df4dd4547a13a87780218deffcd380221008480ac0f0b93538174f575bf11a1dd5d78c6e486013f937295ea13653e331e87";

fn sha(data: &[u8]) -> String {
    hex(digest(&SHA256, data).as_ref())
}

#[test]
fn the_vector_constants_are_what_the_specification_gives() {
    let text = |s: &str| sha(s.as_bytes());
    let bin = |s: &str| sha(&unhex(s));
    assert_eq!(
        bin(REG_CHALLENGE),
        "fd72848305bc81d7a366b536f195841d210014b8ae02bf5f149bb56cff6157b5"
    );
    assert_eq!(
        text(REG_CLIENT_DATA),
        "dba5494aa6958e286220403054776b48578239a1fd3bb5233a0e170bec926dce"
    );
    assert_eq!(REG_CLIENT_DATA.len(), 255);
    assert_eq!(
        bin(REG_ATTESTATION),
        "69499bf5257be4e618f4462e458666d9827a713bca423b8bb77e8ef214f49f9f"
    );
    assert_eq!(
        bin(REG_CREDENTIAL_ID),
        "dc62dab716aec44344ab3cacde1e12b38e5c68aad509d706761b11d2c36cafc6"
    );
    assert_eq!(
        bin(REG_PUBLIC_KEY),
        "d788bca3ac940eae84e7dc8ab7ca8f5e08227dd6f62484358a2b9a24b410dde2"
    );
    assert_eq!(
        bin(AUTH_KEY),
        "c9a2e0fcf6b4f8648e6f55d60c08e6c1aebc7dd8c248ddf29bdb882b1f40fb50"
    );
    assert_eq!(
        bin(AUTH_CHALLENGE),
        "53ddad6a77c43bb249e90607b239349256992e377b0ce82a4187057049b5a47b"
    );
    assert_eq!(
        bin(AUTH_DATA),
        "9be5db22cd8c08f6307b8e68b41cb0c89f68fc49062b60caf80a4d3fab018d9c"
    );
    assert_eq!(
        text(AUTH_CLIENT_DATA),
        "1f830b6dcd0c81fde2f326f7d7bb47c94534ea17cb4a74fc35b5f0850e22932d"
    );
    assert_eq!(
        bin(AUTH_SIGNATURE),
        "b0aca0f05fe415d3769bbb8a5ec36adcda0184a12ae337abb8360a6ae78b46c3"
    );
    assert_eq!(
        bin(NOUV_KEY),
        "d8fd8fbfd67dc06cd4b744695c4318f5862413de162d1dacc7b64438ea82202c"
    );
    assert_eq!(
        bin(NOUV_CHALLENGE),
        "9aa9ebb892c8c52a35eacb706f1eaa1ce01f72a70849a9f55ea6683ccc2f0970"
    );
    assert_eq!(
        bin(NOUV_DATA),
        "2fa3688ce26520481b38f218e1289f8db04f2726fa5d0007a8b2db6c66b4eeab"
    );
    assert_eq!(
        text(NOUV_CLIENT_DATA),
        "676a6e380fd31ea5710705c7be1ac4889b037895d0a25291f51251b7d7b1df02"
    );
    assert_eq!(
        bin(NOUV_SIGNATURE),
        "e6b84e03104e4fc5f59dee5f5bab455b61775d2725e21d87c11e894815b36119"
    );
}

fn reg(
    att: &[u8],
    cd: &str,
    challenge: &str,
    rp: &str,
    origin: &str,
) -> Result<hub::auth::webauthn::NewCredential, Refusal> {
    verify_registration(cd.as_bytes(), att, rp, origin, &unhex(challenge))
}

#[test]
fn v_reg_passes_and_gives_its_credential_id_and_key() {
    let c = reg(
        &unhex(REG_ATTESTATION),
        REG_CLIENT_DATA,
        REG_CHALLENGE,
        RP,
        ORIGIN,
    )
    .unwrap();
    assert_eq!(hex(&c.credential_id), REG_CREDENTIAL_ID);
    assert_eq!(hex(&c.public_key), REG_PUBLIC_KEY);
    assert_eq!(c.sign_count, 0);
}

#[test]
fn v_reg_fails_with_another_challenge_origin_rp_or_type() {
    let att = unhex(REG_ATTESTATION);
    let other = "0000000000000000000000000000000000000000000000000000000000000000";
    assert_eq!(
        reg(&att, REG_CLIENT_DATA, other, RP, ORIGIN).unwrap_err(),
        Refusal::Challenge
    );
    assert_eq!(
        reg(
            &att,
            REG_CLIENT_DATA,
            REG_CHALLENGE,
            RP,
            "https://example.com"
        )
        .unwrap_err(),
        Refusal::Origin
    );
    assert_eq!(
        reg(&att, REG_CLIENT_DATA, REG_CHALLENGE, "example.com", ORIGIN).unwrap_err(),
        Refusal::RpIdHash
    );
    let get = REG_CLIENT_DATA.replace("webauthn.create", "webauthn.get");
    assert_eq!(
        reg(&att, &get, REG_CHALLENGE, RP, ORIGIN).unwrap_err(),
        Refusal::Type
    );
    let cross = REG_CLIENT_DATA.replace("\"crossOrigin\":false", "\"crossOrigin\":true");
    assert_eq!(
        reg(&att, &cross, REG_CHALLENGE, RP, ORIGIN).unwrap_err(),
        Refusal::CrossOrigin
    );
    let top = REG_CLIENT_DATA.replace(
        "\"crossOrigin\":false",
        "\"topOrigin\":\"https://example.org\"",
    );
    assert_eq!(
        reg(&att, &top, REG_CHALLENGE, RP, ORIGIN).unwrap_err(),
        Refusal::TopOrigin
    );
}

/// The index of the flags byte in V-REG's attestation object.
fn reg_flags_at(att: &[u8]) -> usize {
    let ad = unhex(&REG_ATTESTATION[REG_ATTESTATION.find("bfabc374").unwrap()..][..74]);
    let at = att.windows(ad.len()).position(|w| w == &ad[..]).unwrap();
    at + 32
}

#[test]
fn v_reg_fails_without_user_presence_or_verification_or_attested_data() {
    let att = unhex(REG_ATTESTATION);
    let at = reg_flags_at(&att);
    assert_eq!(att[at], 0x5d);
    for (flags, want) in [
        (0x5d & !0x01, Refusal::UserPresence),
        (0x5d & !0x04, Refusal::UserVerification),
        (0x5d & !0x40, Refusal::AuthData),
    ] {
        let mut a = att.clone();
        a[at] = flags;
        assert_eq!(
            reg(&a, REG_CLIENT_DATA, REG_CHALLENGE, RP, ORIGIN).unwrap_err(),
            want,
            "{flags:x}"
        );
    }
    // BE and BS (0x08, 0x10) are ignored; ED (0x80) with no map after the key
    // is refused.
    let mut a = att.clone();
    a[at] = 0x5d | 0x80;
    assert_eq!(
        reg(&a, REG_CLIENT_DATA, REG_CHALLENGE, RP, ORIGIN).unwrap_err(),
        Refusal::AuthData
    );
}

#[test]
fn the_attestation_object_is_checked_strictly() {
    let att = unhex(REG_ATTESTATION);
    let run = |a: &[u8]| reg(a, REG_CLIENT_DATA, REG_CHALLENGE, RP, ORIGIN).unwrap_err();
    // Trailing bytes after the object.
    let mut a = att.clone();
    a.push(0);
    assert_eq!(run(&a), Refusal::Attestation);
    // Another format name of the same length: "packed" to "tpm   " is not
    // possible, so change the text to "fido-u2f" by rebuilding with `none` and
    // an unknown format.
    let mut a = att.clone();
    let i = a.windows(6).position(|w| w == b"packed").unwrap();
    a[i..i + 6].copy_from_slice(b"packeX");
    assert_eq!(run(&a), Refusal::AttestationFormat);
    // A fourth key.
    let mut a = vec![0xa4];
    a.extend_from_slice(&att[1..]);
    a.extend_from_slice(&[0x61, b'x', 0x00]);
    assert_eq!(run(&a), Refusal::Attestation);
    // Not a map.
    assert_eq!(run(&[0x80]), Refusal::Attestation);
    assert_eq!(run(&[]), Refusal::Attestation);
}

#[test]
fn a_cose_key_with_the_wrong_algorithm_curve_or_length_is_refused() {
    let att = unhex(REG_ATTESTATION);
    let run = |a: &[u8]| reg(a, REG_CLIENT_DATA, REG_CHALLENGE, RP, ORIGIN).unwrap_err();
    // The key starts a5 01 02 03 26 20 01 21 58 20.
    let k = att
        .windows(6)
        .position(|w| w == [0xa5, 1, 2, 3, 0x26, 0x20])
        .unwrap();
    let mut a = att.clone();
    a[k + 4] = 0x27; // alg -8
    assert_eq!(run(&a), Refusal::PublicKey);
    let mut a = att.clone();
    a[k + 6] = 0x02; // crv 2
    assert_eq!(run(&a), Refusal::PublicKey);
    let mut a = att.clone();
    a[k + 2] = 0x01; // kty OKP
    assert_eq!(run(&a), Refusal::PublicKey);
    // A 31-byte x: the authData byte string length no longer fits, so build the
    // key map directly.
    let mut ad = unhex(&REG_ATTESTATION[REG_ATTESTATION.find("bfabc374").unwrap()..][..74]);
    ad.extend_from_slice(&[0u8; 0]);
    let short = [0xa5, 1, 2, 3, 0x26, 0x20, 1, 0x21, 0x58, 0x1f];
    let mut data =
        unhex(&REG_ATTESTATION[REG_ATTESTATION.find("bfabc374").unwrap()..][..(37 + 18 + 32) * 2]);
    data.extend_from_slice(&short);
    data.extend_from_slice(&[7u8; 31]);
    data.extend_from_slice(&[0x22, 0x58, 0x20]);
    data.extend_from_slice(&[8u8; 32]);
    assert_eq!(parse_auth_data(&data, true).err(), Some(Refusal::PublicKey));
}

#[test]
fn auth_data_extensions_and_trailing_bytes() {
    let ad = unhex(AUTH_DATA);
    assert!(parse_auth_data(&ad, false).is_ok());
    // Trailing bytes with ED clear.
    let mut a = ad.clone();
    a.push(0);
    assert_eq!(parse_auth_data(&a, false).err(), Some(Refusal::AuthData));
    // ED set, one map follows.
    let mut a = ad.clone();
    a[32] |= 0x80;
    a.extend_from_slice(&[0xa1, 0x61, b'x', 0x01]);
    assert!(parse_auth_data(&a, false).is_ok());
    // ED set, a map and then more.
    a.push(0);
    assert_eq!(parse_auth_data(&a, false).err(), Some(Refusal::AuthData));
    // ED set, something that is not a map.
    let mut a = ad.clone();
    a[32] |= 0x80;
    a.push(0x01);
    assert_eq!(parse_auth_data(&a, false).err(), Some(Refusal::AuthData));
    // ED set, nothing follows.
    let mut a = ad.clone();
    a[32] |= 0x80;
    assert_eq!(parse_auth_data(&a, false).err(), Some(Refusal::AuthData));
    // AT set in a sign-in.
    let mut a = ad.clone();
    a[32] |= 0x40;
    assert_eq!(
        parse_auth_data(&a, false).err(),
        Some(Refusal::UnexpectedAttestedData)
    );
    // Too short.
    assert_eq!(
        parse_auth_data(&ad[..36], false).err(),
        Some(Refusal::AuthData)
    );
    // BE and BS are ignored.
    let mut a = ad.clone();
    a[32] |= 0x18;
    assert!(parse_auth_data(&a, false).is_ok());
}

fn auth(
    key: &str,
    data: &[u8],
    cd: &str,
    sig: &str,
    challenge: &str,
    rp: &str,
    origin: &str,
) -> Result<u32, Refusal> {
    verify_assertion(
        cd.as_bytes(),
        data,
        &unhex(sig),
        &unhex(key),
        rp,
        origin,
        &unhex(challenge),
    )
}

#[test]
fn v_auth_passes() {
    let n = auth(
        AUTH_KEY,
        &unhex(AUTH_DATA),
        AUTH_CLIENT_DATA,
        AUTH_SIGNATURE,
        AUTH_CHALLENGE,
        RP,
        ORIGIN,
    );
    assert_eq!(n, Ok(0));
}

#[test]
fn v_auth_fails_when_any_one_byte_changes() {
    let data = unhex(AUTH_DATA);
    let sig = unhex(AUTH_SIGNATURE);
    for i in 0..data.len() {
        let mut d = data.clone();
        d[i] ^= 1;
        let r = verify_assertion(
            AUTH_CLIENT_DATA.as_bytes(),
            &d,
            &sig,
            &unhex(AUTH_KEY),
            RP,
            ORIGIN,
            &unhex(AUTH_CHALLENGE),
        );
        assert!(r.is_err(), "authData byte {i}");
    }
    for i in 0..AUTH_CLIENT_DATA.len() {
        let mut cd = AUTH_CLIENT_DATA.as_bytes().to_vec();
        cd[i] ^= 1;
        let r = verify_assertion(
            &cd,
            &data,
            &sig,
            &unhex(AUTH_KEY),
            RP,
            ORIGIN,
            &unhex(AUTH_CHALLENGE),
        );
        assert!(r.is_err(), "clientDataJSON byte {i}");
    }
    for i in 0..sig.len() {
        let mut s = sig.clone();
        s[i] ^= 1;
        let r = verify_assertion(
            AUTH_CLIENT_DATA.as_bytes(),
            &data,
            &s,
            &unhex(AUTH_KEY),
            RP,
            ORIGIN,
            &unhex(AUTH_CHALLENGE),
        );
        assert!(r.is_err(), "signature byte {i}");
    }
}

#[test]
fn v_auth_fails_with_another_origin_rp_id_or_challenge() {
    let d = unhex(AUTH_DATA);
    let run = |challenge: &str, rp: &str, origin: &str| {
        auth(
            AUTH_KEY,
            &d,
            AUTH_CLIENT_DATA,
            AUTH_SIGNATURE,
            challenge,
            rp,
            origin,
        )
    };
    assert_eq!(
        run(AUTH_CHALLENGE, RP, "https://example.com"),
        Err(Refusal::Origin)
    );
    assert_eq!(
        run(AUTH_CHALLENGE, RP, "http://example.org"),
        Err(Refusal::Origin)
    );
    assert_eq!(
        run(AUTH_CHALLENGE, "example.com", ORIGIN),
        Err(Refusal::RpIdHash)
    );
    assert_eq!(run(NOUV_CHALLENGE, RP, ORIGIN), Err(Refusal::Challenge));
    // Another stored key.
    assert_eq!(
        auth(
            NOUV_KEY,
            &d,
            AUTH_CLIENT_DATA,
            AUTH_SIGNATURE,
            AUTH_CHALLENGE,
            RP,
            ORIGIN
        ),
        Err(Refusal::Signature)
    );
    // A registration's type in a sign-in.
    let cd = AUTH_CLIENT_DATA.replace("webauthn.get", "webauthn.create");
    assert_eq!(
        auth(
            AUTH_KEY,
            &d,
            &cd,
            AUTH_SIGNATURE,
            AUTH_CHALLENGE,
            RP,
            ORIGIN
        ),
        Err(Refusal::Type)
    );
}

#[test]
fn v_nouv_is_refused_because_uv_is_not_set_although_its_signature_is_valid() {
    let d = unhex(NOUV_DATA);
    assert_eq!(d[32], 0x19);
    let r = auth(
        NOUV_KEY,
        &d,
        NOUV_CLIENT_DATA,
        NOUV_SIGNATURE,
        NOUV_CHALLENGE,
        RP,
        ORIGIN,
    );
    assert_eq!(r, Err(Refusal::UserVerification));
    // The signature is valid: with UV set by hand the check would reach it and
    // fail there instead, because the data is signed.
    let mut d2 = d.clone();
    d2[32] |= 0x04;
    let r = auth(
        NOUV_KEY,
        &d2,
        NOUV_CLIENT_DATA,
        NOUV_SIGNATURE,
        NOUV_CHALLENGE,
        RP,
        ORIGIN,
    );
    assert_eq!(r, Err(Refusal::Signature));
    // UP missing.
    let mut d3 = unhex(AUTH_DATA);
    d3[32] = 0x04;
    let r = auth(
        AUTH_KEY,
        &d3,
        AUTH_CLIENT_DATA,
        AUTH_SIGNATURE,
        AUTH_CHALLENGE,
        RP,
        ORIGIN,
    );
    assert_eq!(r, Err(Refusal::UserPresence));
}

#[test]
fn client_data_is_parsed_strictly() {
    let ok = r#"{"type":"webauthn.get","challenge":"AAAA","origin":"https://example.org"}"#;
    let cd = parse_client_data(ok.as_bytes()).unwrap();
    assert_eq!(cd.challenge, vec![0, 0, 0]);
    assert_eq!(format!("{cd:?}"), "ClientData(<redacted>)");
    for bad in [
        "",
        "[]",
        r#"{"type":"webauthn.get","origin":"x"}"#,
        r#"{"type":1,"challenge":"AAAA","origin":"x"}"#,
        r#"{"type":"webauthn.get","challenge":"AA==","origin":"x"}"#,
        r#"{"type":"webauthn.get","challenge":"AAAA","origin":"x","crossOrigin":"no"}"#,
    ] {
        assert!(parse_client_data(bad.as_bytes()).is_err(), "{bad}");
    }
    let big = format!(
        r#"{{"type":"webauthn.get","challenge":"AAAA","origin":"{}"}}"#,
        "a".repeat(4096)
    );
    assert_eq!(
        parse_client_data(big.as_bytes()).err(),
        Some(Refusal::ClientDataSize)
    );
}

#[test]
fn no_prefix_or_changed_byte_of_the_attestation_object_panics() {
    let att = unhex(REG_ATTESTATION);
    let run = |a: &[u8]| {
        let _ = reg(a, REG_CLIENT_DATA, REG_CHALLENGE, RP, ORIGIN);
        let _ = cbor::parse(a);
    };
    for n in 0..=att.len() {
        run(&att[..n]);
    }
    let mut refused = 0;
    for i in 0..att.len() {
        for delta in [1u8, 0x80, 0xff] {
            let mut a = att.clone();
            a[i] = a[i].wrapping_add(delta);
            run(&a);
            if reg(&a, REG_CLIENT_DATA, REG_CHALLENGE, RP, ORIGIN).is_err() {
                refused += 1;
            }
        }
    }
    assert!(refused > 100, "most changes to the structure are refused");
}

#[test]
fn a_long_credential_id_is_accepted_and_an_empty_or_over_long_one_is_not() {
    let make = |len: usize| {
        let mut d = unhex(&REG_ATTESTATION[REG_ATTESTATION.find("bfabc374").unwrap()..][..37 * 2]);
        d.extend_from_slice(&[0u8; 16]);
        d.extend_from_slice(&u16::try_from(len).unwrap().to_be_bytes());
        d.extend_from_slice(&vec![9u8; len]);
        d.extend_from_slice(&unhex(
            &REG_ATTESTATION[REG_ATTESTATION.find("a5010203").unwrap()..][..77 * 2],
        ));
        d
    };
    assert!(parse_auth_data(&make(1), true).is_ok());
    assert!(parse_auth_data(&make(1023), true).is_ok());
    assert_eq!(
        parse_auth_data(&make(0), true).err(),
        Some(Refusal::CredentialId)
    );
    assert_eq!(
        parse_auth_data(&make(1024), true).err(),
        Some(Refusal::CredentialId)
    );
}
