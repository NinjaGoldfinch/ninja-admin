//! The admin contract types. They arrive in P0-04.

/// The path prefix of every admin route (see `docs/CONTRACT.md`).
pub const ADMIN_PREFIX: &str = "/admin/v1";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admin_prefix_is_versioned() {
        assert_eq!(ADMIN_PREFIX, "/admin/v1");
    }
}
