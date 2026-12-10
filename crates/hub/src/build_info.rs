//! What the binary knows about itself. The commit and the build time are set
//! at compile time by the release workflow (P0-08); a development build has
//! placeholders.

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The commit the binary was built from, from `NINJA_ADMIN_HUB_COMMIT` at
/// compile time, or `unknown`.
pub const COMMIT: &str = match option_env!("NINJA_ADMIN_HUB_COMMIT") {
    Some(c) => c,
    None => "unknown",
};

/// The build time, from `NINJA_ADMIN_HUB_BUILT_AT` at compile time, or an
/// obvious placeholder.
pub const BUILT_AT: &str = match option_env!("NINJA_ADMIN_HUB_BUILT_AT") {
    Some(t) => t,
    None => "1970-01-01T00:00:00Z",
};

/// `unknown`, or 7 to 64 lowercase hexadecimal characters (64 is a full
/// SHA-256 commit id).
pub const fn is_commit(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() == 7 && b[0] == b'u' && b[1] == b'n' && b[2] == b'k' && b[3] == b'n' {
        return b[4] == b'o' && b[5] == b'w' && b[6] == b'n';
    }
    if b.len() < 7 || b.len() > 64 {
        return false;
    }
    let mut i = 0;
    while i < b.len() {
        if !matches!(b[i], b'0'..=b'9' | b'a'..=b'f') {
            return false;
        }
        i += 1;
    }
    true
}

/// `YYYY-MM-DDTHH:MM:SSZ`.
pub const fn is_built_at(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 20 {
        return false;
    }
    let mut i = 0;
    while i < 20 {
        let ok = match i {
            4 | 7 => b[i] == b'-',
            10 => b[i] == b'T',
            13 | 16 => b[i] == b':',
            19 => b[i] == b'Z',
            _ => b[i].is_ascii_digit(),
        };
        if !ok {
            return false;
        }
        i += 1;
    }
    true
}

const _: () = assert!(
    is_commit(COMMIT),
    "NINJA_ADMIN_HUB_COMMIT must be `unknown` or 7 to 64 lowercase hex characters"
);
const _: () = assert!(
    is_built_at(BUILT_AT),
    "NINJA_ADMIN_HUB_BUILT_AT must look like YYYY-MM-DDTHH:MM:SSZ"
);

pub fn version_line(version: &str, commit: &str) -> String {
    format!("ninja-admin-hub {version} ({commit})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_validator() {
        assert!(is_commit("unknown"));
        assert!(is_commit("c7d3675"));
        assert!(is_commit(&"a".repeat(40)));
        assert!(is_commit(&"a".repeat(64)));
        assert!(!is_commit(&"a".repeat(65)));
        assert!(!is_commit("abc123"));
        assert!(!is_commit("C7D3675"));
        assert!(!is_commit("c7d367g"));
        assert!(!is_commit(""));
        assert!(!is_commit("unknowx"));
    }

    #[test]
    fn built_at_validator() {
        assert!(is_built_at("2026-12-09T10:00:00Z"));
        assert!(is_built_at(BUILT_AT));
        assert!(!is_built_at("2026-12-09 10:00:00Z"));
        assert!(!is_built_at("2026-12-09T10:00:00"));
        assert!(!is_built_at("yesterday"));
    }

    #[test]
    fn version_line_has_name_version_and_commit() {
        assert_eq!(
            version_line("0.1.0", "c7d3675"),
            "ninja-admin-hub 0.1.0 (c7d3675)"
        );
    }
}
