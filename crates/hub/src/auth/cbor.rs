//! A small CBOR reader (RFC 8949), only as much as WebAuthn needs.
//!
//! It reads definite-length integers, byte strings, text strings, arrays, maps
//! and `true`, `false` and `null`. It refuses tags, floats, other simple
//! values, indefinite lengths, a map with a repeated key, nesting deeper than
//! [`MAX_DEPTH`], input over [`MAX_INPUT`] and any length larger than the bytes
//! that are left. Every length is checked before anything is allocated.

/// The most bytes read.
pub const MAX_INPUT: usize = 8 * 1024;
/// The deepest nesting.
pub const MAX_DEPTH: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// Major types 0 and 1. An `i128` holds every CBOR integer.
    Int(i128),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<Value>),
    Map(Vec<(Value, Value)>),
    Bool(bool),
    Null,
}

/// Why a read failed. The text is fixed and never holds input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CborError;

impl std::fmt::Display for CborError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("not valid CBOR for this use")
    }
}

impl std::error::Error for CborError {}

/// Reads one value from the start of `data` and says how many bytes it used.
pub fn parse(data: &[u8]) -> Result<(Value, usize), CborError> {
    if data.len() > MAX_INPUT {
        return Err(CborError);
    }
    let mut pos = 0;
    let value = read(data, &mut pos, 0)?;
    Ok((value, pos))
}

/// Reads one value that must be the whole of `data`.
pub fn parse_all(data: &[u8]) -> Result<Value, CborError> {
    let (value, used) = parse(data)?;
    if used == data.len() {
        Ok(value)
    } else {
        Err(CborError)
    }
}

fn take<'a>(data: &'a [u8], pos: &mut usize, n: usize) -> Result<&'a [u8], CborError> {
    let end = pos.checked_add(n).ok_or(CborError)?;
    let slice = data.get(*pos..end).ok_or(CborError)?;
    *pos = end;
    Ok(slice)
}

fn read(data: &[u8], pos: &mut usize, depth: usize) -> Result<Value, CborError> {
    if depth > MAX_DEPTH {
        return Err(CborError);
    }
    let initial = take(data, pos, 1)?[0];
    let (major, info) = (initial >> 5, initial & 31);
    if major == 7 {
        return match info {
            20 => Ok(Value::Bool(false)),
            21 => Ok(Value::Bool(true)),
            22 => Ok(Value::Null),
            _ => Err(CborError),
        };
    }
    let arg: u64 = match info {
        0..=23 => u64::from(info),
        24 => u64::from(take(data, pos, 1)?[0]),
        25 => u64::from(u16::from_be_bytes(
            take(data, pos, 2)?.try_into().map_err(|_| CborError)?,
        )),
        26 => u64::from(u32::from_be_bytes(
            take(data, pos, 4)?.try_into().map_err(|_| CborError)?,
        )),
        27 => u64::from_be_bytes(take(data, pos, 8)?.try_into().map_err(|_| CborError)?),
        // Reserved, and indefinite length.
        _ => return Err(CborError),
    };
    let left = data.len() - *pos;
    match major {
        0 => Ok(Value::Int(i128::from(arg))),
        1 => Ok(Value::Int(-1 - i128::from(arg))),
        2 | 3 => {
            let n = usize::try_from(arg).map_err(|_| CborError)?;
            if n > left {
                return Err(CborError);
            }
            let bytes = take(data, pos, n)?;
            if major == 2 {
                Ok(Value::Bytes(bytes.to_vec()))
            } else {
                let text = std::str::from_utf8(bytes).map_err(|_| CborError)?;
                Ok(Value::Text(text.to_string()))
            }
        }
        4 => {
            let n = usize::try_from(arg).map_err(|_| CborError)?;
            // Each element takes at least one byte.
            if n > left {
                return Err(CborError);
            }
            let mut items = Vec::with_capacity(n);
            for _ in 0..n {
                items.push(read(data, pos, depth + 1)?);
            }
            Ok(Value::Array(items))
        }
        5 => {
            let n = usize::try_from(arg).map_err(|_| CborError)?;
            // Each pair takes at least two bytes.
            if n.checked_mul(2).ok_or(CborError)? > left {
                return Err(CborError);
            }
            let mut pairs: Vec<(Value, Value)> = Vec::with_capacity(n);
            for _ in 0..n {
                let key = read(data, pos, depth + 1)?;
                if pairs.iter().any(|(k, _)| *k == key) {
                    return Err(CborError);
                }
                let value = read(data, pos, depth + 1)?;
                pairs.push((key, value));
            }
            Ok(Value::Map(pairs))
        }
        // Tags.
        _ => Err(CborError),
    }
}

impl Value {
    /// The value of a map entry whose key is the text `key`.
    pub fn get_text(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Map(pairs) => pairs
                .iter()
                .find(|(k, _)| matches!(k, Value::Text(t) if t == key))
                .map(|(_, v)| v),
            _ => None,
        }
    }

    /// The value of a map entry whose key is the integer `key`.
    pub fn get_int(&self, key: i128) -> Option<&Value> {
        match self {
            Value::Map(pairs) => pairs
                .iter()
                .find(|(k, _)| matches!(k, Value::Int(i) if *i == key))
                .map(|(_, v)| v),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn ok(h: &str) -> Value {
        parse_all(&hex(h)).unwrap()
    }

    fn bad(h: &str) {
        assert!(parse_all(&hex(h)).is_err(), "{h}");
    }

    // RFC 8949 Appendix A.
    #[test]
    fn integers() {
        assert_eq!(ok("00"), Value::Int(0));
        assert_eq!(ok("17"), Value::Int(23));
        assert_eq!(ok("1818"), Value::Int(24));
        assert_eq!(ok("1864"), Value::Int(100));
        assert_eq!(ok("1903e8"), Value::Int(1000));
        assert_eq!(ok("1a000f4240"), Value::Int(1_000_000));
        assert_eq!(ok("1b000000e8d4a51000"), Value::Int(1_000_000_000_000));
        assert_eq!(
            ok("1bffffffffffffffff"),
            Value::Int(18_446_744_073_709_551_615)
        );
        assert_eq!(ok("20"), Value::Int(-1));
        assert_eq!(ok("29"), Value::Int(-10));
        assert_eq!(ok("3863"), Value::Int(-100));
        assert_eq!(ok("3903e7"), Value::Int(-1000));
        assert_eq!(
            ok("3bffffffffffffffff"),
            Value::Int(-18_446_744_073_709_551_616)
        );
    }

    #[test]
    fn strings_arrays_maps_and_simple_values() {
        assert_eq!(ok("40"), Value::Bytes(vec![]));
        assert_eq!(ok("4401020304"), Value::Bytes(vec![1, 2, 3, 4]));
        assert_eq!(ok("60"), Value::Text(String::new()));
        assert_eq!(ok("6161"), Value::Text("a".into()));
        assert_eq!(ok("6449455446"), Value::Text("IETF".into()));
        assert_eq!(ok("62c3bc"), Value::Text("\u{fc}".into()));
        assert_eq!(ok("80"), Value::Array(vec![]));
        assert_eq!(
            ok("83010203"),
            Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(3)])
        );
        assert_eq!(
            ok("8301820203820405"),
            Value::Array(vec![
                Value::Int(1),
                Value::Array(vec![Value::Int(2), Value::Int(3)]),
                Value::Array(vec![Value::Int(4), Value::Int(5)]),
            ])
        );
        assert_eq!(ok("a0"), Value::Map(vec![]));
        let m = ok("a26161016162820203");
        assert_eq!(m.get_text("a"), Some(&Value::Int(1)));
        assert_eq!(
            m.get_text("b"),
            Some(&Value::Array(vec![Value::Int(2), Value::Int(3)]))
        );
        assert_eq!(ok("f4"), Value::Bool(false));
        assert_eq!(ok("f5"), Value::Bool(true));
        assert_eq!(ok("f6"), Value::Null);
    }

    #[test]
    fn refusals() {
        bad("f7"); // undefined
        bad("f0"); // simple value
        bad("f93c00"); // half float
        bad("fa47c35000"); // single float
        bad("fb3ff199999999999a"); // double float
        bad("c074323031332d30332d32315432303a30343a30305a"); // tag
        bad("5f42010243030405ff"); // indefinite byte string
        bad("7f657374726561646d696e67ff"); // indefinite text string
        bad("9fff"); // indefinite array
        bad("bf61610161629f0203ffff"); // indefinite map
        bad("1c"); // reserved argument
        bad("18"); // short
        bad("1900"); // short
        bad("4401"); // string longer than the input
        bad("5bffffffffffffffff00"); // huge length
        bad("9bffffffffffffffff"); // huge array
        bad("bbffffffffffffffff"); // huge map
        bad("62c328"); // not UTF-8
        bad("a2616101616102"); // repeated key
        bad("a1"); // map with nothing in it
        bad("0000"); // trailing byte for parse_all
        assert!(parse(&[]).is_err());
    }

    #[test]
    fn parse_says_how_many_bytes_it_used() {
        let (v, used) = parse(&hex("820102ff")).unwrap();
        assert_eq!(v, Value::Array(vec![Value::Int(1), Value::Int(2)]));
        assert_eq!(used, 3);
    }

    #[test]
    fn depth_and_size_limits() {
        let ok_depth = [vec![0x81; MAX_DEPTH], vec![0x00]].concat();
        assert!(parse_all(&ok_depth).is_ok());
        let too_deep = [vec![0x81; MAX_DEPTH + 1], vec![0x00]].concat();
        assert!(parse_all(&too_deep).is_err());
        let big = vec![0u8; MAX_INPUT + 1];
        assert!(parse(&big).is_err());
        let mut at_limit = vec![0x59, 0x1f, 0xfd];
        at_limit.extend(vec![0u8; MAX_INPUT - 3]);
        assert!(parse_all(&at_limit).is_ok());
    }
}
