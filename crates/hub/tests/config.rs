use std::path::PathBuf;

use hub::config::{Config, Zone};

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

/// An account id put together at run time: 32 lower-case hex characters.
fn account() -> String {
    "ab12".repeat(8)
}

fn with_cloudflare(id: &str) -> Result<Config, String> {
    parse(&format!("{GOOD}[cloudflare]\naccount_id = \"{id}\"\n"))
}

#[test]
fn cloudflare_is_optional_and_takes_an_account_id() {
    assert!(parse(GOOD).unwrap().cloudflare.is_none());
    let c = with_cloudflare(&account()).unwrap();
    assert_eq!(c.cloudflare.unwrap().account_id, account());
}

#[test]
fn a_bad_account_id_is_refused_with_fixed_text_that_does_not_echo_it() {
    let good = account();
    let bad = [
        good[..31].to_string(),
        format!("{good}a"),
        good.to_uppercase(),
        format!("{}g", &good[..31]),
        String::new(),
        format!("{} ", &good[..31]),
        format!("{}é", &good[..30]),
    ];
    for id in bad {
        let err = with_cloudflare(&id).unwrap_err();
        assert_eq!(
            err,
            "cloudflare.account_id is not 32 lower-case hex characters"
        );
    }
}

#[test]
fn a_token_key_in_the_cloudflare_table_is_refused_without_its_value() {
    let err = parse(&format!(
        "{GOOD}[cloudflare]\naccount_id = \"{}\"\ntoken = \"{SECRET}\"\n",
        account()
    ))
    .unwrap_err();
    assert!(err.contains("token"), "{err}");
    assert!(!err.contains(SECRET) && !err.contains(&account()), "{err}");
    let err = parse(&format!("{GOOD}[cloudflare]\n")).unwrap_err();
    assert!(err.contains("account_id"), "{err}");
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

// ---- [auth] ----

fn auth(rp_id: &str, origin: &str, extra: &str) -> Result<Config, String> {
    parse(&format!(
        "{GOOD}[auth]\nrp_id = \"{rp_id}\"\norigin = \"{origin}\"\n{extra}"
    ))
}

#[test]
fn auth_is_optional_and_unknown_keys_are_errors() {
    assert!(parse(GOOD).unwrap().auth.is_none());
    let err = parse(&format!(
        "{GOOD}[auth]\nrp_id = \"a.example\"\norigin = \"https://a.example\"\nbogus = 1\n"
    ))
    .unwrap_err();
    assert!(err.contains("bogus"), "{err}");
    let err = parse(&format!("{GOOD}[auth]\nrp_id = \"a.example\"\n")).unwrap_err();
    assert!(err.contains("origin"), "{err}");
}

#[test]
fn good_auth_tables_parse_and_hosts_default_to_the_origin() {
    let c = auth("hub.tail1234.ts.net", "https://hub.tail1234.ts.net", "").unwrap();
    assert_eq!(c.auth.unwrap().accepted_hosts(), ["hub.tail1234.ts.net"]);
    let c = auth("hub.example", "https://hub.example:8443", "").unwrap();
    assert_eq!(c.auth.unwrap().accepted_hosts(), ["hub.example:8443"]);
    let c = auth("localhost", "http://localhost:8480", "").unwrap();
    assert_eq!(c.auth.unwrap().accepted_hosts(), ["localhost:8480"]);
    let c = auth("localhost", "https://localhost", "").unwrap();
    assert!(c.auth.is_some());
    let c = auth(
        "hub.example",
        "https://hub.example",
        "hosts = [\"hub.example\", \"127.0.0.1:8480\"]\n",
    )
    .unwrap();
    assert_eq!(
        c.auth.unwrap().accepted_hosts(),
        ["hub.example", "127.0.0.1:8480"]
    );
}

#[test]
fn bad_rp_ids_origins_and_hosts_are_refused() {
    for (rp, origin) in [
        ("Hub.Example", "https://Hub.Example"),
        ("127.0.0.1", "https://127.0.0.1"),
        ("10.0.0.1", "https://10.0.0.1"),
        ("::1", "https://::1"),
        ("hub.example.", "https://hub.example."),
        ("-a.example", "https://-a.example"),
        ("a_b.example", "https://a_b.example"),
        ("", "https://"),
        // The origin must be exactly https:// and the rp_id.
        ("hub.example", "https://sub.hub.example"),
        ("hub.example", "http://hub.example"),
        ("hub.example", "https://hub.example/"),
        ("hub.example", "https://hub.example:443"),
        ("hub.example", "https://hub.example:0"),
        ("hub.example", "https://hub.example:99999"),
        ("hub.example", "https://hub.example:08"),
        ("hub.example", "https://other.example"),
        ("hub.example", "hub.example"),
        ("hub.example", "https://user@hub.example"),
        ("localhost", "http://localhost:80"),
        ("localhost", "http://localhost/"),
        ("localhost", "http://127.0.0.1:8480"),
        ("localhost", "http://sub.localhost"),
    ] {
        assert!(auth(rp, origin, "").is_err(), "{rp} {origin}");
    }
    for hosts in [
        "hosts = []\n",
        "hosts = [\"Hub.Example\"]\n",
        "hosts = [\"a b\"]\n",
        "hosts = [\"a.example:\"]\n",
        "hosts = [\"https://a.example\"]\n",
    ] {
        assert!(
            auth("hub.example", "https://hub.example", hosts).is_err(),
            "{hosts}"
        );
    }
}

fn zone(n: usize) -> String {
    format!("{n:02x}cd").repeat(8)
}

fn with_zones(zones: &[String]) -> Result<Config, String> {
    let list: Vec<String> = zones.iter().map(|z| format!("\"{z}\"")).collect();
    parse(&format!(
        "{GOOD}[cloudflare]\naccount_id = \"{}\"\nzones = [{}]\n",
        account(),
        list.join(", ")
    ))
}

#[test]
fn zones_are_optional_and_parse() {
    let c = with_cloudflare(&account()).unwrap();
    assert!(c.cloudflare.unwrap().zones.is_empty());
    assert!(
        with_zones(&[])
            .unwrap()
            .cloudflare
            .unwrap()
            .zones
            .is_empty()
    );
    let zones: Vec<String> = (0..10).map(zone).collect();
    let c = with_zones(&zones).unwrap();
    assert_eq!(c.cloudflare.unwrap().zones, unnamed(&zones));
}

fn unnamed(ids: &[String]) -> Vec<Zone> {
    ids.iter()
        .map(|id| Zone {
            id: id.clone(),
            name: None,
        })
        .collect()
}

/// A config whose `zones` value is `zones`, as written.
fn with_zones_value(zones: &str) -> Result<Config, String> {
    parse(&format!(
        "{GOOD}[cloudflare]\naccount_id = \"{}\"\nzones = {zones}\n",
        account()
    ))
}

fn table(id: &str, name: &str) -> String {
    format!("{{ id = \"{id}\", name = \"{name}\" }}")
}

#[test]
fn a_list_of_seven_plain_ids_loads_as_before() {
    let ids: Vec<String> = (0..7).map(zone).collect();
    let c = with_zones(&ids).unwrap();
    assert_eq!(c.cloudflare.unwrap().zones, unnamed(&ids));
}

#[test]
fn zones_take_tables_and_a_mix_of_both_forms() {
    let named = |id: usize, name: &str| Zone {
        id: zone(id),
        name: Some(name.to_string()),
    };
    let longest = format!(
        "{}{}",
        format!("{}.", "a".repeat(63)).repeat(3),
        "b".repeat(61)
    );
    assert_eq!(longest.len(), 253);
    let c = with_zones_value(&format!(
        "[{}, \"{}\", {}, {{ id = \"{}\" }}]",
        table(&zone(1), "example.com"),
        zone(2),
        table(&zone(3), &longest),
        zone(4)
    ))
    .unwrap();
    let mut want = vec![named(1, "example.com")];
    want.extend(unnamed(&[zone(2)]));
    want.push(named(3, &longest));
    want.extend(unnamed(&[zone(4)]));
    assert_eq!(c.cloudflare.unwrap().zones, want);
    // The long form of a list of tables loads too.
    let c = parse(&format!(
        "{GOOD}[cloudflare]\naccount_id = \"{}\"\n[[cloudflare.zones]]\nid = \"{}\"\n\
         name = \"www.example.com\"\n",
        account(),
        zone(5)
    ))
    .unwrap();
    assert_eq!(c.cloudflare.unwrap().zones, [named(5, "www.example.com")]);
}

#[test]
fn a_bad_zone_table_is_refused_with_fixed_text_that_holds_no_value() {
    let id = zone(1);
    let planted = "planted.example.com";
    let no_value = |err: &str| {
        for value in [id.as_str(), &zone(2), "planted", "Planted", "1979", "4242"] {
            assert!(!err.contains(value), "{err}");
        }
    };
    let too_long = format!(
        "{}{}",
        format!("{}.", "a".repeat(63)).repeat(3),
        "b".repeat(62)
    );
    assert_eq!(too_long.len(), 254);
    for bad in [
        "Planted.example.com",
        "192.0.2.1",
        "planted.example.com.",
        "planted_x.example.com",
        "",
        &too_long,
    ] {
        let err = with_zones_value(&format!("[{}]", table(&id, bad))).unwrap_err();
        assert_eq!(
            err,
            "cloudflare.zones has a name that is not a lower-case DNS name"
        );
    }
    // Through `Config::parse`: the whole message, line and all.
    let expected = "expected a cloudflare.zones entry: a zone id as text, or a table with id \
                    and name";
    let unknown = "cloudflare.zones has a table with a key that is not id or name";
    let not_text = "cloudflare.zones has an id or a name that is not text";
    for (value, want) in [
        ("[4242]".to_string(), expected),
        (format!("[[\"{id}\"]]"), expected),
        (format!("[[\"{planted}\"]]"), expected),
        ("[true]".to_string(), expected),
        ("[1979-05-27]".to_string(), unknown),
        (
            format!("[{{ id = \"{id}\", \"{planted}\" = \"x\" }}]"),
            unknown,
        ),
        (
            format!("[{{ id = \"{id}\", name.x = \"{planted}\" }}]"),
            not_text,
        ),
        (format!("[{{ id = \"{id}\", name = 4242 }}]"), not_text),
        ("[{ id = 4242 }]".to_string(), not_text),
        (
            format!("[{{ name = \"{planted}\" }}]"),
            "cloudflare.zones has a table without an id",
        ),
        (
            format!("[{{ id = \"{id}\", name = \"{planted}\", name = \"{planted}\" }}]"),
            "duplicate key",
        ),
    ] {
        let err = with_zones_value(&value).unwrap_err();
        assert!(err.contains(want), "{value}: {err}");
        no_value(&err);
    }
    let err = with_zones_value(&format!("[{}]", table(&id.to_uppercase(), planted))).unwrap_err();
    assert_eq!(
        err,
        "cloudflare.zones has an entry that is not 32 lower-case hex characters"
    );
    // Repeats are found across both forms.
    let err = with_zones_value(&format!("[\"{id}\", {}]", table(&id, planted))).unwrap_err();
    assert_eq!(err, "cloudflare.zones has a duplicate entry");
    let err = with_zones_value(&format!(
        "[{}, {}]",
        table(&id, planted),
        table(&zone(2), planted)
    ))
    .unwrap_err();
    assert_eq!(err, "cloudflare.zones has a duplicate name");
    let eleven: Vec<String> = (0..11)
        .map(|n| table(&zone(n), &format!("z{n}.example.com")))
        .collect();
    assert_eq!(
        with_zones_value(&format!("[{}]", eleven.join(", "))).unwrap_err(),
        "cloudflare.zones has more than 10 entries"
    );
}

#[test]
fn a_bad_zones_list_is_refused_with_fixed_text_that_does_not_echo_a_value() {
    let eleven: Vec<String> = (0..11).map(zone).collect();
    assert_eq!(
        with_zones(&eleven).unwrap_err(),
        "cloudflare.zones has more than 10 entries"
    );
    let good = zone(1);
    let not_hex = [
        good.to_uppercase(),
        format!("{}g", &good[..31]),
        good[..31].to_string(),
        format!("{good}a"),
        String::new(),
    ];
    for bad in not_hex {
        let err = with_zones(&[zone(2), bad.clone()]).unwrap_err();
        assert_eq!(
            err,
            "cloudflare.zones has an entry that is not 32 lower-case hex characters"
        );
    }
    let err = with_zones(&[zone(3), zone(4), zone(3)]).unwrap_err();
    assert_eq!(err, "cloudflare.zones has a duplicate entry");
    // A value of the wrong type is refused without the value, too.
    let err = parse(&format!(
        "{GOOD}[cloudflare]\naccount_id = \"{}\"\nzones = [\"{SECRET}\", 5]\n",
        account()
    ))
    .unwrap_err();
    assert!(!err.contains(SECRET), "{err}");
}

#[test]
fn debug_of_the_config_prints_neither_the_account_id_nor_a_zone_id() {
    let c = with_zones_value(&format!(
        "[\"{}\", {}]",
        zone(5),
        table(&zone(6), "planted.example.com")
    ))
    .unwrap();
    for text in [format!("{c:?}"), format!("{:?}", c.cloudflare)] {
        assert!(!text.contains(&account()), "{text}");
        assert!(
            !text.contains(&zone(5)) && !text.contains(&zone(6)),
            "{text}"
        );
        assert!(text.contains("account_id: <set>"), "{text}");
        assert!(!text.contains("planted"), "{text}");
        assert!(
            text.contains(
                "zones: [Zone { id: <set>, name: <unset> }, Zone { id: <set>, name: <set> }]"
            ),
            "{text}"
        );
    }
}

fn signing(name: &str, email: &str) -> Result<Config, String> {
    parse(&format!(
        "{GOOD}[release_signing]\ntagger_name = {name:?}\ntagger_email = {email:?}\n"
    ))
}

#[test]
fn the_release_signing_table_is_optional_and_checked_without_echoing_a_value() {
    assert!(parse(GOOD).unwrap().release_signing.is_none());
    let c = signing("ninja-admin-hub", "tagger@example.com").unwrap();
    let t = c.release_signing.unwrap();
    assert_eq!(t.tagger().name, "ninja-admin-hub");
    assert_eq!(t.tagger().email, "tagger@example.com");
    for name in ["", " a", "a ", "a  b", "a,b", "a<b", "-a", "é"] {
        let err = signing(name, "tagger@example.com").unwrap_err();
        assert!(err.contains("release_signing.tagger_name"), "{err}");
        assert!(name.is_empty() || !err.contains(name), "{err}");
    }
    for email in ["", "zzq", "a@b@c", "a b@c", "a<b@c", ".a@b"] {
        let err = signing("ninja-admin-hub", email).unwrap_err();
        assert!(err.contains("release_signing.tagger_email"), "{err}");
        assert!(email.is_empty() || !err.contains(email), "{err}");
    }
    let shown = format!(
        "{:?}",
        signing("Marker Name", "marker@example.com").unwrap()
    );
    assert!(
        !shown.contains("Marker Name") && !shown.contains("marker@example.com"),
        "{shown}"
    );
}

#[test]
fn the_release_signing_table_needs_both_keys_and_refuses_unknown_ones() {
    let err = parse(&format!("{GOOD}[release_signing]\ntagger_name = \"a\"\n")).unwrap_err();
    assert!(err.contains("tagger_email"), "{err}");
    let err = parse(&format!(
        "{GOOD}[release_signing]\ntagger_email = \"a@b\"\n"
    ))
    .unwrap_err();
    assert!(err.contains("tagger_name"), "{err}");
    let err = parse(&format!(
        "{GOOD}[release_signing]\ntagger_name = \"a\"\ntagger_email = \"a@b\"\nkey = \"x\"\n"
    ))
    .unwrap_err();
    assert!(err.contains("key"), "{err}");
}
