use std::path::PathBuf;

use hub::config::Config;

const SECRET: &str = "config-secret-placeholder";

const GOOD: &str = "[server]\nlisten = \"127.0.0.1:1\"\nadmin_listen = \"127.0.0.1:2\"\n[storage]\ndatabase = \"x.db\"\n";

fn parse(text: &str) -> Result<Config, String> {
    Config::parse(text, "test.toml")
}

#[test]
fn good_config_parses() {
    parse(GOOD).unwrap();
}

#[test]
fn unknown_top_level_key_is_named() {
    let err = parse(&format!("bogus_top = 1\n{GOOD}")).unwrap_err();
    assert!(err.contains("bogus_top"), "{err}");
}

#[test]
fn unknown_table_is_named() {
    let err = parse(&format!("{GOOD}[bogus_table]\na = 1\n")).unwrap_err();
    assert!(err.contains("bogus_table"), "{err}");
}

#[test]
fn unknown_nested_key_is_named() {
    let err = parse(&GOOD.replace("[storage]", "[storage]\nbogus_nested = 1")).unwrap_err();
    assert!(err.contains("bogus_nested"), "{err}");
}

#[test]
fn secret_key_is_refused_and_its_value_never_printed() {
    let text = GOOD.replace(
        "[storage]",
        &format!("[storage]\nread_token = \"{SECRET}\""),
    );
    let err = parse(&text).unwrap_err();
    assert!(err.contains("read_token"), "{err}");
    assert!(err.contains("line 5"), "{err}");
    assert!(!err.contains(SECRET), "{err}");
    assert!(!format!("{err:?}").contains(SECRET));
}

#[test]
fn syntax_error_does_not_print_the_line() {
    let err = parse(&format!("{GOOD}x = \"{SECRET}\" oops\n")).unwrap_err();
    assert!(!err.contains(SECRET), "{err}");
}

#[test]
fn equal_addresses_are_refused() {
    let err = parse(&GOOD.replace(":2", ":1")).unwrap_err();
    assert!(err.contains("admin_listen"), "{err}");
}

#[test]
fn unspecified_addresses_are_refused_on_both_listeners() {
    for addr in ["0.0.0.0:9", "[::]:9"] {
        let a = parse(&GOOD.replace("127.0.0.1:2", addr)).unwrap_err();
        assert!(a.contains("server.admin_listen"), "{a}");
        let l = parse(&GOOD.replace("127.0.0.1:1", addr)).unwrap_err();
        assert!(l.contains("server.listen"), "{l}");
    }
}

#[test]
fn loopback_and_specific_addresses_are_accepted() {
    parse(&GOOD.replace("127.0.0.1:2", "100.64.0.1:2")).unwrap();
}

#[test]
fn example_and_dev_configs_parse_and_validate() {
    for name in ["config/hub.example.toml", "config/hub.dev.toml"] {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(name);
        Config::load(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}

#[test]
fn missing_file_is_an_error_naming_the_path() {
    let err = Config::load(std::path::Path::new("/nonexistent/hub.toml")).unwrap_err();
    assert!(err.contains("/nonexistent/hub.toml"), "{err}");
}

#[test]
fn wrong_type_error_does_not_echo_the_value() {
    let text = "[server]\nlisten = \"127.0.0.1:1\"\nadmin_listen = \"127.0.0.1:2\"\n";
    let err = parse(&format!("storage = \"{SECRET}\"\n{text}")).unwrap_err();
    assert!(!err.contains(SECRET), "{err}");
    assert!(
        err.contains("invalid type") && err.contains("expected"),
        "{err}"
    );
    assert!(err.contains("line 1"), "{err}");
    let err = parse(&format!("storage = \"a, expected {SECRET}\"\n{text}")).unwrap_err();
    assert!(!err.contains(SECRET), "{err}");
    assert!(err.contains("expected"), "{err}");
    let err = parse(&GOOD.replace("\"x.db\"", "12345678")).unwrap_err();
    assert!(!err.contains("12345678"), "{err}");
}
