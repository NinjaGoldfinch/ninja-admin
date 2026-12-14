//! Small base64 functions, written by hand because the hub needs only two
//! shapes: the standard alphabet with padding (the App key, which arrives as
//! one line) and the URL-safe alphabet without padding (the JSON Web Token).
//!
//! A refusal never holds the input.

/// Why a decode failed. The text is fixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeError;

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("not valid base64")
    }
}

impl std::error::Error for DecodeError {}

const STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn encode(data: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        let sextets = [(n >> 18) & 63, (n >> 12) & 63, (n >> 6) & 63, n & 63];
        let used = chunk.len() + 1;
        for (i, s) in sextets.iter().enumerate() {
            if i < used {
                out.push(char::from(alphabet[*s as usize]));
            } else if pad {
                out.push('=');
            }
        }
    }
    out
}

fn decode(text: &str, alphabet: &[u8; 64], pad: bool) -> Result<Vec<u8>, DecodeError> {
    let bytes = text.as_bytes();
    let body = if pad {
        let stripped = bytes
            .strip_suffix(b"==")
            .or_else(|| bytes.strip_suffix(b"="));
        if !bytes.len().is_multiple_of(4) {
            return Err(DecodeError);
        }
        stripped.unwrap_or(bytes)
    } else {
        bytes
    };
    if body.len() % 4 == 1 {
        return Err(DecodeError);
    }
    let mut out = Vec::with_capacity(body.len() / 4 * 3 + 2);
    for chunk in body.chunks(4) {
        let mut n: u32 = 0;
        for &c in chunk {
            let v = alphabet.iter().position(|&a| a == c).ok_or(DecodeError)?;
            n = (n << 6) | u32::try_from(v).map_err(|_| DecodeError)?;
        }
        n <<= 6 * (4 - chunk.len());
        let raw = n.to_be_bytes();
        let count = chunk.len() - 1;
        // The unused low bits must be zero, so each text has one reading.
        if raw[1 + count..].iter().any(|&b| b != 0) {
            return Err(DecodeError);
        }
        out.extend_from_slice(&raw[1..=count]);
    }
    Ok(out)
}

/// Standard alphabet, with `=` padding.
pub fn encode_std(data: &[u8]) -> String {
    encode(data, STD, true)
}

/// Standard alphabet, canonical padding only.
pub fn decode_std(text: &str) -> Result<Vec<u8>, DecodeError> {
    decode(text, STD, true)
}

/// URL-safe alphabet, no padding.
pub fn encode_url(data: &[u8]) -> String {
    encode(data, URL, false)
}

/// URL-safe alphabet, no padding allowed.
pub fn decode_url(text: &str) -> Result<Vec<u8>, DecodeError> {
    decode(text, URL, false)
}
