//! The hub's release signing (P3-03): one ed25519 SSH key that signs the tag
//! objects of releases, in the form `git tag -s` makes with `gpg.format=ssh`.
//!
//! The key is parsed here by hand from an unencrypted OpenSSH private key. No
//! error, `Debug` or `Display` in this module holds a byte of it. A
//! [`SignedTag`] can be made only by [`sign_tag`], which takes a
//! [`version_file::Matched`](crate::version_file::Matched): the tag and the
//! commit come from it and from nowhere else. Nothing here reads the clock.

use std::fmt;

use ring::digest;
use ring::signature::Ed25519KeyPair;

use crate::base64;
use crate::version_file::Matched;

const BEGIN: &str = concat!("-----BEGIN OPENSSH ", "PRIVATE KEY-----");
const END: &str = concat!("-----END OPENSSH ", "PRIVATE KEY-----");
const MAGIC: &[u8] = b"openssh-key-v1\0";
const KEY_TYPE: &[u8] = b"ssh-ed25519";
const NAMESPACE: &[u8] = b"git";
const HASH_ALG: &[u8] = b"sha512";
const SIG_BEGIN: &str = "-----BEGIN SSH SIGNATURE-----";
const SIG_END: &str = "-----END SSH SIGNATURE-----";

/// Why a key was not accepted. Fixed text; nothing of the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyError {
    Encoding,
    Armour,
    Magic,
    Encrypted,
    KeyCount,
    KeyType,
    Truncated,
    CheckNumbers,
    PublicMismatch,
    Padding,
    Trailing,
    Rejected,
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            KeyError::Encoding => "not base64 of text",
            KeyError::Armour => "no OpenSSH private key armour",
            KeyError::Magic => "not an OpenSSH private key",
            KeyError::Encrypted => "the key is encrypted",
            KeyError::KeyCount => "not exactly one key",
            KeyError::KeyType => "not an ed25519 key",
            KeyError::Truncated => "the key is cut short",
            KeyError::CheckNumbers => "the check numbers differ",
            KeyError::PublicMismatch => "the public key does not match",
            KeyError::Padding => "bad padding",
            KeyError::Trailing => "bytes after the key",
            KeyError::Rejected => "the key pair is not usable",
        })
    }
}

impl std::error::Error for KeyError {}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], KeyError> {
        if self.0.len() < n {
            return Err(KeyError::Truncated);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u32(&mut self) -> Result<u32, KeyError> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn string(&mut self) -> Result<&'a [u8], KeyError> {
        let n = usize::try_from(self.u32()?).map_err(|_| KeyError::Truncated)?;
        self.take(n)
    }
}

fn put_string(out: &mut Vec<u8>, bytes: &[u8]) {
    let n = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&n.to_be_bytes());
    out.extend_from_slice(bytes);
}

/// The hub's signing key. No `Clone`, `Display` or `Serialize`; `Debug` shows
/// nothing of the key.
pub struct SigningKey {
    pair: Ed25519KeyPair,
    blob: Vec<u8>,
}

impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SigningKey(<set>)")
    }
}

impl SigningKey {
    /// Reads the value of the key variable: the standard base64, on one line,
    /// of the key file's bytes (armour lines included).
    pub fn from_b64(value: &str) -> Result<SigningKey, KeyError> {
        let file = base64::decode_std(value.trim()).map_err(|_| KeyError::Encoding)?;
        let text = String::from_utf8(file).map_err(|_| KeyError::Encoding)?;
        let body = text.strip_suffix('\n').unwrap_or(&text);
        let inner = body
            .strip_prefix(BEGIN)
            .and_then(|r| r.strip_prefix('\n'))
            .and_then(|r| r.strip_suffix(END))
            .and_then(|r| r.strip_suffix('\n'))
            .ok_or(KeyError::Armour)?;
        let joined: String = inner.split('\n').collect();
        let raw = base64::decode_std(&joined).map_err(|_| KeyError::Armour)?;
        Self::from_openssh(&raw)
    }

    fn from_openssh(raw: &[u8]) -> Result<SigningKey, KeyError> {
        let mut r = Reader(raw);
        if r.take(MAGIC.len())? != MAGIC {
            return Err(KeyError::Magic);
        }
        let cipher = r.string()?;
        let kdf = r.string()?;
        let kdf_options = r.string()?;
        if cipher != b"none" || kdf != b"none" || !kdf_options.is_empty() {
            return Err(KeyError::Encrypted);
        }
        if r.u32()? != 1 {
            return Err(KeyError::KeyCount);
        }
        let blob = r.string()?;
        let mut b = Reader(blob);
        if b.string()? != KEY_TYPE {
            return Err(KeyError::KeyType);
        }
        let public = b.string()?;
        if public.len() != 32 {
            return Err(KeyError::KeyType);
        }
        if !b.0.is_empty() {
            return Err(KeyError::Trailing);
        }
        let private = r.string()?;
        if !r.0.is_empty() {
            return Err(KeyError::Trailing);
        }
        let mut p = Reader(private);
        if p.u32()? != p.u32()? {
            return Err(KeyError::CheckNumbers);
        }
        if p.string()? != KEY_TYPE {
            return Err(KeyError::KeyType);
        }
        if p.string()? != public {
            return Err(KeyError::PublicMismatch);
        }
        let pair_bytes = p.string()?;
        if pair_bytes.len() != 64 || &pair_bytes[32..] != public {
            return Err(KeyError::PublicMismatch);
        }
        p.string()?; // the comment, thrown away
        if p.0.len() >= 8
            || !p
                .0
                .iter()
                .enumerate()
                .all(|(i, b)| usize::from(*b) == i + 1)
        {
            return Err(KeyError::Padding);
        }
        let pair = Ed25519KeyPair::from_seed_and_public_key(&pair_bytes[..32], public)
            .map_err(|_| KeyError::Rejected)?;
        Ok(SigningKey {
            pair,
            blob: blob.to_vec(),
        })
    }

    /// `SHA256:` and the unpadded base64 of the SHA-256 of the public blob, as
    /// `ssh-keygen -l` prints it. Public.
    pub fn fingerprint(&self) -> String {
        let d = digest::digest(&digest::SHA256, &self.blob);
        let b = base64::encode_std(d.as_ref());
        format!("SHA256:{}", b.trim_end_matches('='))
    }
}

/// Who the tag says made it. The values are validated by the config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tagger {
    pub name: String,
    pub email: String,
}

/// 1 to 100 of letters, digits, space, `.`, `_` and `-`; the ends a letter or a
/// digit; no two spaces together. Narrow on purpose: git strips or drops other
/// characters, and the payload must be written exactly as signed.
pub fn valid_tagger_name(s: &str) -> bool {
    let n = s.chars().count();
    (1..=100).contains(&n)
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'))
        && s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.chars().last().is_some_and(|c| c.is_ascii_alphanumeric())
        && !s.contains("  ")
}

/// 3 to 254 of letters, digits, `.`, `_`, `+`, `-` and one `@` with text on both
/// sides; the ends a letter or a digit.
pub fn valid_tagger_email(s: &str) -> bool {
    let n = s.len();
    (3..=254).contains(&n)
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-' | '@'))
        && s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.chars().last().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.matches('@').count() == 1
}

/// Seconds since the epoch as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn rfc3339(secs: u64) -> String {
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rest = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// The fixed message of a release tag. Notes never go in it.
pub fn tag_message(tag: &str) -> String {
    format!("Release {tag}\n")
}

/// The bytes `git tag -s` signs for a tag on a commit.
pub fn payload(commit: &str, tag: &str, tagger: &Tagger, secs: u64) -> String {
    format!(
        "object {commit}\ntype commit\ntag {tag}\ntagger {} <{}> {secs} +0000\n\n{}",
        tagger.name,
        tagger.email,
        tag_message(tag)
    )
}

/// A tag object with its signature. Only [`sign_tag`] makes one.
/// `Debug` shows lengths only.
#[derive(Clone, PartialEq, Eq)]
pub struct SignedTag {
    tag: String,
    commit: String,
    tagger: Tagger,
    date: String,
    message: String,
    payload: String,
}

impl fmt::Debug for SignedTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignedTag")
            .field("tag_len", &self.tag.len())
            .field("commit_len", &self.commit.len())
            .field("message_len", &self.message.len())
            .field("payload_len", &self.payload.len())
            .finish_non_exhaustive()
    }
}

impl SignedTag {
    pub fn tag(&self) -> &str {
        &self.tag
    }
    pub fn commit(&self) -> &str {
        &self.commit
    }
    pub fn tagger(&self) -> &Tagger {
        &self.tagger
    }
    /// The tagger date, `YYYY-MM-DDTHH:MM:SSZ`.
    pub fn date(&self) -> &str {
        &self.date
    }
    /// The message with the armoured signature after it.
    pub fn message(&self) -> &str {
        &self.message
    }
    /// The text that was signed.
    pub fn payload(&self) -> &str {
        &self.payload
    }
}

/// Signs the tag object of a matched release.
pub fn sign_tag(matched: &Matched, key: &SigningKey, tagger: &Tagger, now_secs: u64) -> SignedTag {
    let (tag, commit) = (matched.tag(), matched.commit());
    let payload = payload(commit, tag, tagger, now_secs);
    let hash = digest::digest(&digest::SHA512, payload.as_bytes());

    let mut signed = b"SSHSIG".to_vec();
    put_string(&mut signed, NAMESPACE);
    put_string(&mut signed, b"");
    put_string(&mut signed, HASH_ALG);
    put_string(&mut signed, hash.as_ref());
    let sig = key.pair.sign(&signed);
    let mut sig_blob = Vec::new();
    put_string(&mut sig_blob, KEY_TYPE);
    put_string(&mut sig_blob, sig.as_ref());

    let mut blob = b"SSHSIG".to_vec();
    blob.extend_from_slice(&1u32.to_be_bytes());
    put_string(&mut blob, &key.blob);
    put_string(&mut blob, NAMESPACE);
    put_string(&mut blob, b"");
    put_string(&mut blob, HASH_ALG);
    put_string(&mut blob, &sig_blob);

    let b64 = base64::encode_std(&blob);
    let mut armour = format!("{SIG_BEGIN}\n");
    for line in b64.as_bytes().chunks(70) {
        armour.push_str(std::str::from_utf8(line).unwrap_or_default());
        armour.push('\n');
    }
    armour.push_str(SIG_END);
    armour.push('\n');
    SignedTag {
        tag: tag.to_string(),
        commit: commit.to_string(),
        tagger: tagger.clone(),
        date: rfc3339(now_secs),
        message: format!("{}{armour}", tag_message(tag)),
        payload,
    }
}
