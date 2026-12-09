fn banner() -> String {
    format!("ninja-admin-hub {}", env!("CARGO_PKG_VERSION"))
}

fn main() {
    println!("{}", banner());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banner_names_the_hub_and_version() {
        assert_eq!(
            banner(),
            format!("ninja-admin-hub {}", env!("CARGO_PKG_VERSION"))
        );
    }
}
