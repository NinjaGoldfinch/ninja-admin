//! WebAuthn checks as pure functions: bytes in, a verdict out. The relying
//! party's id, the origin and the expected challenge are inputs. Only ES256
//! (COSE algorithm -7) is accepted. Signatures are checked by ring.
//!
//! A refusal is an enum with a fixed name: it never holds input, so it is safe
//! to log.

use ring::digest::{SHA256, digest};
use ring::signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey};

use super::cbor::{self, Value};
use crate::base64;

/// Authenticator data flags that are read. BE, BS and the reserved bits are
/// ignored.
pub const FLAG_UP: u8 = 0x01;
pub const FLAG_UV: u8 = 0x04;
pub const FLAG_AT: u8 = 0x40;
pub const FLAG_ED: u8 = 0x80;

pub const MAX_CLIENT_DATA: usize = 4 * 1024;
pub const MAX_CREDENTIAL_ID: usize = 1023;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    ClientDataSize,
    ClientDataJson,
    Type,
    Challenge,
    Origin,
    CrossOrigin,
    TopOrigin,
    Attestation,
    AttestationFormat,
    AuthData,
    RpIdHash,
    UserPresence,
    UserVerification,
    AttestedData,
    UnexpectedAttestedData,
    CredentialId,
    PublicKey,
    Signature,
}

impl Refusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Refusal::ClientDataSize => "client data size",
            Refusal::ClientDataJson => "client data json",
            Refusal::Type => "type",
            Refusal::Challenge => "challenge",
            Refusal::Origin => "origin",
            Refusal::CrossOrigin => "cross origin",
            Refusal::TopOrigin => "top origin",
            Refusal::Attestation => "attestation object",
            Refusal::AttestationFormat => "attestation format",
            Refusal::AuthData => "authenticator data",
            Refusal::RpIdHash => "rp id hash",
            Refusal::UserPresence => "user presence",
            Refusal::UserVerification => "user verification",
            Refusal::AttestedData => "attested credential data",
            Refusal::UnexpectedAttestedData => "unexpected attested credential data",
            Refusal::CredentialId => "credential id",
            Refusal::PublicKey => "public key",
            Refusal::Signature => "signature",
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Compares every byte, with no early exit on a difference. The lengths are not
/// secret.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let d = digest(&SHA256, data);
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

/// The parts of `clientDataJSON` that are read.
#[derive(Clone, PartialEq, Eq)]
pub struct ClientData {
    pub kind: String,
    pub challenge: Vec<u8>,
    pub origin: String,
    pub cross_origin: bool,
    pub has_top_origin: bool,
}

impl std::fmt::Debug for ClientData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClientData(<redacted>)")
    }
}

/// A JSON value that refuses an object with a repeated key, at any depth.
/// serde_json keeps the last of two equal keys, so a plain parse would let two
/// readers see two different values.
struct Unique(serde_json::Value);

impl<'de> serde::Deserialize<'de> for Unique {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::{Error, MapAccess, SeqAccess, Visitor};
        use serde_json::Value;

        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Unique;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON value")
            }
            fn visit_bool<E: Error>(self, v: bool) -> Result<Unique, E> {
                Ok(Unique(Value::Bool(v)))
            }
            fn visit_i64<E: Error>(self, v: i64) -> Result<Unique, E> {
                Ok(Unique(Value::from(v)))
            }
            fn visit_u64<E: Error>(self, v: u64) -> Result<Unique, E> {
                Ok(Unique(Value::from(v)))
            }
            fn visit_f64<E: Error>(self, v: f64) -> Result<Unique, E> {
                serde_json::Number::from_f64(v)
                    .map(|n| Unique(Value::Number(n)))
                    .ok_or_else(|| E::custom("number"))
            }
            fn visit_str<E: Error>(self, v: &str) -> Result<Unique, E> {
                Ok(Unique(Value::String(v.to_string())))
            }
            fn visit_string<E: Error>(self, v: String) -> Result<Unique, E> {
                Ok(Unique(Value::String(v)))
            }
            fn visit_unit<E: Error>(self) -> Result<Unique, E> {
                Ok(Unique(Value::Null))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Unique, A::Error> {
                let mut items = Vec::new();
                while let Some(Unique(v)) = seq.next_element()? {
                    items.push(v);
                }
                Ok(Unique(Value::Array(items)))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Unique, A::Error> {
                let mut map = serde_json::Map::new();
                while let Some(key) = access.next_key::<String>()? {
                    if map.contains_key(&key) {
                        return Err(A::Error::custom("repeated key"));
                    }
                    let Unique(v) = access.next_value()?;
                    map.insert(key, v);
                }
                Ok(Unique(Value::Object(map)))
            }
        }
        d.deserialize_any(V)
    }
}

/// Parses `clientDataJSON` as received. Unknown fields are ignored. An object
/// with a repeated key, at any depth, is refused.
pub fn parse_client_data(raw: &[u8]) -> Result<ClientData, Refusal> {
    if raw.len() > MAX_CLIENT_DATA {
        return Err(Refusal::ClientDataSize);
    }
    let Unique(value) = serde_json::from_slice(raw).map_err(|_| Refusal::ClientDataJson)?;
    let serde_json::Value::Object(map) = value else {
        return Err(Refusal::ClientDataJson);
    };
    let text = |key: &str| {
        map.get(key)
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or(Refusal::ClientDataJson)
    };
    let cross_origin = match map.get("crossOrigin") {
        None => false,
        Some(serde_json::Value::Bool(b)) => *b,
        Some(_) => return Err(Refusal::ClientDataJson),
    };
    Ok(ClientData {
        kind: text("type")?,
        challenge: base64::decode_url(&text("challenge")?).map_err(|_| Refusal::Challenge)?,
        origin: text("origin")?,
        cross_origin,
        has_top_origin: map.contains_key("topOrigin"),
    })
}

fn check_client_data(
    raw: &[u8],
    kind: &str,
    origin: &str,
    challenge: &[u8],
) -> Result<(), Refusal> {
    let cd = parse_client_data(raw)?;
    if cd.kind != kind {
        return Err(Refusal::Type);
    }
    if !ct_eq(&cd.challenge, challenge) {
        return Err(Refusal::Challenge);
    }
    if cd.origin != origin {
        return Err(Refusal::Origin);
    }
    if cd.cross_origin {
        return Err(Refusal::CrossOrigin);
    }
    if cd.has_top_origin {
        return Err(Refusal::TopOrigin);
    }
    Ok(())
}

/// The credential a registration gives.
#[derive(Clone, PartialEq, Eq)]
pub struct NewCredential {
    pub credential_id: Vec<u8>,
    /// 0x04, x, y.
    pub public_key: Vec<u8>,
    pub sign_count: u32,
}

impl std::fmt::Debug for NewCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NewCredential(<redacted>)")
    }
}

/// Authenticator data, parsed.
pub struct AuthData {
    pub rp_id_hash: [u8; 32],
    pub flags: u8,
    pub sign_count: u32,
    pub attested: Option<(Vec<u8>, Vec<u8>)>,
}

/// Checks a COSE key and returns the 65-byte uncompressed point.
fn parse_cose_key(key: &Value) -> Result<Vec<u8>, Refusal> {
    let int = |label: i128| match key.get_int(label) {
        Some(Value::Int(n)) => Some(*n),
        _ => None,
    };
    let coord = |label: i128| match key.get_int(label) {
        Some(Value::Bytes(b)) if b.len() == 32 => Some(b.clone()),
        _ => None,
    };
    if int(1) != Some(2) || int(3) != Some(-7) || int(-1) != Some(1) {
        return Err(Refusal::PublicKey);
    }
    let (x, y) = coord(-2).zip(coord(-3)).ok_or(Refusal::PublicKey)?;
    let mut point = Vec::with_capacity(65);
    point.push(0x04);
    point.extend_from_slice(&x);
    point.extend_from_slice(&y);
    Ok(point)
}

/// Parses authenticator data. With `FLAG_AT` the attested credential data must
/// follow; with `FLAG_ED` exactly one CBOR map must follow and reach the end.
/// Nothing else may follow. `allow_attested` is false for a sign-in.
pub fn parse_auth_data(data: &[u8], allow_attested: bool) -> Result<AuthData, Refusal> {
    if data.len() < 37 {
        return Err(Refusal::AuthData);
    }
    let mut rp_id_hash = [0u8; 32];
    rp_id_hash.copy_from_slice(&data[..32]);
    let flags = data[32];
    let sign_count = u32::from_be_bytes([data[33], data[34], data[35], data[36]]);
    let mut rest = &data[37..];
    let mut attested = None;
    if flags & FLAG_AT != 0 {
        if !allow_attested {
            return Err(Refusal::UnexpectedAttestedData);
        }
        // The AAGUID, then a two-byte length, the id and the COSE key.
        if rest.len() < 18 {
            return Err(Refusal::AttestedData);
        }
        let len = usize::from(u16::from_be_bytes([rest[16], rest[17]]));
        if len == 0 || len > MAX_CREDENTIAL_ID {
            return Err(Refusal::CredentialId);
        }
        let id_end = 18 + len;
        let id = rest.get(18..id_end).ok_or(Refusal::AttestedData)?;
        let (key, used) = cbor::parse(&rest[id_end..]).map_err(|_| Refusal::PublicKey)?;
        attested = Some((id.to_vec(), parse_cose_key(&key)?));
        rest = &rest[id_end + used..];
    }
    if flags & FLAG_ED != 0 {
        let (ext, used) = cbor::parse(rest).map_err(|_| Refusal::AuthData)?;
        if !matches!(ext, Value::Map(_)) || used != rest.len() {
            return Err(Refusal::AuthData);
        }
    } else if !rest.is_empty() {
        return Err(Refusal::AuthData);
    }
    Ok(AuthData {
        rp_id_hash,
        flags,
        sign_count,
        attested,
    })
}

fn check_flags_and_rp(ad: &AuthData, rp_id: &str) -> Result<(), Refusal> {
    if !ct_eq(&ad.rp_id_hash, &sha256(rp_id.as_bytes())) {
        return Err(Refusal::RpIdHash);
    }
    if ad.flags & FLAG_UP == 0 {
        return Err(Refusal::UserPresence);
    }
    if ad.flags & FLAG_UV == 0 {
        return Err(Refusal::UserVerification);
    }
    Ok(())
}

/// The whole registration check. The attestation statement is never read.
pub fn verify_registration(
    client_data_json: &[u8],
    attestation_object: &[u8],
    rp_id: &str,
    origin: &str,
    challenge: &[u8],
) -> Result<NewCredential, Refusal> {
    check_client_data(client_data_json, "webauthn.create", origin, challenge)?;
    let object = cbor::parse_all(attestation_object).map_err(|_| Refusal::Attestation)?;
    let Value::Map(pairs) = &object else {
        return Err(Refusal::Attestation);
    };
    if pairs.len() != 3 || pairs.iter().any(|(k, _)| !matches!(k, Value::Text(_))) {
        return Err(Refusal::Attestation);
    }
    let fmt = object.get_text("fmt").ok_or(Refusal::Attestation)?;
    if !matches!(object.get_text("attStmt"), Some(Value::Map(_))) {
        return Err(Refusal::Attestation);
    }
    let Some(Value::Bytes(auth_data)) = object.get_text("authData") else {
        return Err(Refusal::Attestation);
    };
    match fmt {
        Value::Text(t) if t == "none" || t == "packed" => {}
        _ => return Err(Refusal::AttestationFormat),
    }
    let ad = parse_auth_data(auth_data, true)?;
    check_flags_and_rp(&ad, rp_id)?;
    let (credential_id, public_key) = ad.attested.ok_or(Refusal::AttestedData)?;
    Ok(NewCredential {
        credential_id,
        public_key,
        sign_count: ad.sign_count,
    })
}

/// The whole sign-in check, signature included. It returns the new counter.
pub fn verify_assertion(
    client_data_json: &[u8],
    authenticator_data: &[u8],
    signature: &[u8],
    stored_key: &[u8],
    rp_id: &str,
    origin: &str,
    challenge: &[u8],
) -> Result<u32, Refusal> {
    check_client_data(client_data_json, "webauthn.get", origin, challenge)?;
    let ad = parse_auth_data(authenticator_data, false)?;
    check_flags_and_rp(&ad, rp_id)?;
    let mut signed = authenticator_data.to_vec();
    signed.extend_from_slice(&sha256(client_data_json));
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, stored_key)
        .verify(&signed, signature)
        .map_err(|_| Refusal::Signature)?;
    Ok(ad.sign_count)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"{"type":"webauthn.get","challenge":"AAAA","origin":"https://x.test"}"#;

    #[test]
    fn a_plain_object_parses_and_unknown_fields_are_ignored() {
        let text = r#"{"type":"webauthn.get","challenge":"AAAA","origin":"https://x.test","extra":{"a":[1,2.5,null,true]}}"#;
        assert!(parse_client_data(GOOD.as_bytes()).is_ok());
        assert!(parse_client_data(text.as_bytes()).is_ok());
    }

    #[test]
    fn a_repeated_key_is_refused_at_the_top_and_nested() {
        let top = r#"{"type":"webauthn.get","type":"webauthn.create","challenge":"AAAA","origin":"https://x.test"}"#;
        let nested = r#"{"type":"webauthn.get","challenge":"AAAA","origin":"https://x.test","extra":{"a":1,"a":2}}"#;
        let in_array = r#"{"type":"webauthn.get","challenge":"AAAA","origin":"https://x.test","extra":[{"a":1,"a":1}]}"#;
        // The escaped spelling of the same key is the same key.
        let escaped =
            r#"{"type":"webauthn.get","type":"x","challenge":"AAAA","origin":"https://x.test"}"#;
        for text in [top, nested, in_array, escaped] {
            assert_eq!(
                parse_client_data(text.as_bytes()),
                Err(Refusal::ClientDataJson),
                "{text}"
            );
        }
    }

    #[test]
    fn something_that_is_not_an_object_is_refused() {
        for text in ["[]", "1", "\"x\"", "null", ""] {
            assert_eq!(
                parse_client_data(text.as_bytes()),
                Err(Refusal::ClientDataJson)
            );
        }
    }
}
