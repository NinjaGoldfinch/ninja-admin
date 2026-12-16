//! The version-file check (P3-02): pure, so no fake, no database and no network.

use hub::config::Config;
use hub::release_rules::{Allowed, Candidate, check as rules_check};
use hub::sources::github::{CheckRun, FILE_MAX, FileAt, RefStatuses, Tag};
use hub::version_file::{
    FileRefusal, Matched, VersionFile, VersionKind, check, matches, read_version, version_of,
};

const BASE: &str = "[server]\nlisten = \"127.0.0.1:1\"\nadmin_listen = \"127.0.0.1:2\"\n[storage]\ndatabase = \"x.db\"\n";

fn commit() -> String {
    "ab".repeat(32)
}

/// A service with this tag pattern.
fn service(pattern: &str) -> hub::registry::Service {
    let text = format!(
        "{BASE}\n[[service]]\nname = \"svc\"\nrepo = \"O/svc\"\nrelease = {{ tag_pattern = \"{pattern}\" }}\n"
    );
    Config::parse(&text, "t.toml").unwrap().services.remove(0)
}

/// An `Allowed` made by the release rules, never by hand.
fn allowed(pattern: &str, tag: &str) -> Allowed {
    let service = service(pattern);
    let c = commit();
    let runs = vec![CheckRun {
        name: "check".into(),
        status: "completed".into(),
        conclusion: Some("success".into()),
    }];
    let statuses = RefStatuses {
        sha: c.clone(),
        statuses: vec![],
    };
    let candidate = Candidate {
        commit: &c,
        on_default_branch: true,
        check_runs: &runs,
        statuses: &statuses,
    };
    let tags: Vec<Tag> = vec![];
    rules_check(&service, &candidate, &tags, tag).unwrap()
}

fn cargo(text: &str) -> Result<String, FileRefusal> {
    read_version(VersionKind::Cargo, text.as_bytes())
}

fn npm(text: &str) -> Result<String, FileRefusal> {
    read_version(VersionKind::Npm, text.as_bytes())
}

// ---- Box 1: reading a version from a file ----

#[test]
fn cargo_reads_package_version() {
    assert_eq!(
        cargo("[package]\nname = \"a\"\nversion = \"2.14.0\"\n").as_deref(),
        Ok("2.14.0")
    );
}

#[test]
fn cargo_reads_workspace_package_version() {
    let text = "[workspace]\nmembers = []\n[workspace.package]\nversion = \"0.4.0\"\n";
    assert_eq!(cargo(text).as_deref(), Ok("0.4.0"));
}

#[test]
fn cargo_workspace_inheritance_resolves_through_workspace_package() {
    let with = "[workspace.package]\nversion = \"1.5.0\"\n[package]\nname = \"a\"\nversion.workspace = true\n";
    assert_eq!(cargo(with).as_deref(), Ok("1.5.0"));
    let without = "[package]\nname = \"a\"\nversion.workspace = true\n";
    assert_eq!(cargo(without), Err(FileRefusal::NoVersion));
}

#[test]
fn cargo_both_equal_gives_that_version_and_both_different_is_ambiguous() {
    let same = "[workspace.package]\nversion = \"1.0.0\"\n[package]\nversion = \"1.0.0\"\n";
    assert_eq!(cargo(same).as_deref(), Ok("1.0.0"));
    let differ = "[workspace.package]\nversion = \"1.0.0\"\n[package]\nversion = \"1.0.1\"\n";
    assert_eq!(cargo(differ), Err(FileRefusal::Ambiguous));
}

#[test]
fn cargo_a_workspace_version_that_is_not_a_string_does_not_fall_through() {
    let text = "[workspace.package]\nversion = 1\n[package]\nversion = \"1.0.0\"\n";
    assert_eq!(cargo(text), Err(FileRefusal::NoVersion));
    let empty = "[workspace.package]\nversion = \"\"\n[package]\nversion = \"1.0.0\"\n";
    assert_eq!(cargo(empty), Err(FileRefusal::NoVersion));
}

#[test]
fn cargo_ignores_a_version_that_is_not_the_package_version() {
    let text = "[package]\nname = \"a\"\n[dependencies.x]\nversion = \"9.9.9\"\n[dependencies]\ny = { version = \"8.8.8\" }\n";
    assert_eq!(cargo(text), Err(FileRefusal::NoVersion));
}

#[test]
fn cargo_a_number_or_empty_version_is_no_version() {
    assert_eq!(
        cargo("[package]\nversion = 2\n"),
        Err(FileRefusal::NoVersion)
    );
    assert_eq!(
        cargo("[package]\nversion = \"\"\n"),
        Err(FileRefusal::NoVersion)
    );
    assert_eq!(cargo(""), Err(FileRefusal::NoVersion));
}

#[test]
fn cargo_returns_the_version_exactly_as_written() {
    assert_eq!(
        cargo("[package]\nversion = \" 1.0.0 \"\n").as_deref(),
        Ok(" 1.0.0 ")
    );
    assert_eq!(
        cargo("[package]\nversion = \"1.0.0-rc.1\"\n").as_deref(),
        Ok("1.0.0-rc.1")
    );
}

#[test]
fn cargo_bad_toml_is_unparseable_and_a_duplicate_key_too() {
    assert_eq!(cargo("[package\nversion"), Err(FileRefusal::Unparseable));
    assert_eq!(
        cargo("[package]\nversion = \"1.0.0\"\nversion = \"1.0.1\"\n"),
        Err(FileRefusal::Unparseable)
    );
}

#[test]
fn invalid_utf8_is_not_utf8_and_a_big_file_is_too_large_for_both_kinds() {
    for kind in [VersionKind::Cargo, VersionKind::Npm] {
        assert_eq!(
            read_version(kind, &[0xff, 0xfe, b'a']),
            Err(FileRefusal::NotUtf8)
        );
        assert_eq!(
            read_version(kind, &vec![b' '; FILE_MAX + 1]),
            Err(FileRefusal::TooLarge)
        );
    }
    // The cap itself is read, not refused for its size.
    let mut text = String::from("[package]\nversion = \"1.0.0\"\n");
    text.push_str(&" ".repeat(FILE_MAX - text.len()));
    assert_eq!(text.len(), FILE_MAX);
    assert_eq!(cargo(&text).as_deref(), Ok("1.0.0"));
}

#[test]
fn npm_reads_the_top_level_version_only() {
    assert_eq!(
        npm(r#"{"name":"a","version":"0.2.0"}"#).as_deref(),
        Ok("0.2.0")
    );
    assert_eq!(
        npm(r#"{"name":"a","config":{"version":"9.9.9"}}"#),
        Err(FileRefusal::NoVersion)
    );
    assert_eq!(
        npm(r#"{"config":{"version":"9.9.9"},"version":"0.2.0"}"#).as_deref(),
        Ok("0.2.0")
    );
    assert_eq!(npm(r#"{"version":" 1.0.0"}"#).as_deref(), Ok(" 1.0.0"));
}

#[test]
fn npm_a_missing_number_or_empty_version_is_no_version() {
    for text in [
        r#"{"name":"a"}"#,
        r#"{"version":2}"#,
        r#"{"version":null}"#,
        r#"{"version":""}"#,
        "{}",
    ] {
        assert_eq!(npm(text), Err(FileRefusal::NoVersion), "{text}");
    }
}

#[test]
fn npm_an_array_broken_json_and_a_byte_order_mark_are_unparseable() {
    for text in [
        r#"["9.9.9"]"#,
        r#""1.0.0""#,
        "12",
        r#"{"version":"1.0.0""#,
        "",
        "\u{feff}{\"version\":\"1.0.0\"}",
    ] {
        assert_eq!(npm(text), Err(FileRefusal::Unparseable), "{text:?}");
    }
}

#[test]
fn version_of_maps_each_read() {
    let kind = VersionKind::Npm;
    assert_eq!(
        version_of(kind, &FileAt::Missing),
        Err(FileRefusal::Missing)
    );
    assert_eq!(
        version_of(kind, &FileAt::TooLarge),
        Err(FileRefusal::TooLarge)
    );
    assert_eq!(
        version_of(kind, &FileAt::Found(br#"{"version":"1.2.3"}"#.to_vec())).as_deref(),
        Ok("1.2.3")
    );
    assert_eq!(
        version_of(kind, &FileAt::Found(b"nope".to_vec())),
        Err(FileRefusal::Unparseable)
    );
}

#[test]
fn a_refusal_never_holds_text_from_the_file_or_the_parser() {
    let planted = "marker-value-zq7";
    for result in [
        cargo(&format!("[package\nversion = \"{planted}\"")),
        cargo(&format!(
            "[package]\nversion = 1\nname = \"{planted}\"\nversion = 2"
        )),
        npm(&format!("{{\"version\": \"{planted}\"")),
        npm(&format!("[\"{planted}\"]")),
    ] {
        let text = format!("{:?}", result.unwrap_err());
        assert!(!text.contains(planted), "{text}");
    }
}

#[test]
fn the_default_version_file_is_cargo_toml_read_as_cargo() {
    let v = VersionFile::default();
    assert_eq!(v.path.as_str(), "Cargo.toml");
    assert_eq!(v.kind, VersionKind::Cargo);
}

// ---- Box 2: the check, before any tag exists ----

const PATTERNS: [(&str, &str); 3] = [
    ("v<semver>", "v"),
    ("rel-<semver>", "rel-"),
    ("<semver>", ""),
];

#[test]
fn a_file_version_equal_to_the_allowed_version_gives_a_matched() {
    let a = allowed("v<semver>", "v2.14.0");
    let m: Matched = check(&a, "2.14.0").unwrap();
    assert_eq!(m.tag(), "v2.14.0");
    assert_eq!(m.commit(), commit());
    assert_eq!(m.file_version(), "2.14.0");
}

#[test]
fn every_other_file_text_is_a_mismatch_for_each_prefix() {
    for (pattern, prefix) in PATTERNS {
        let tag = format!("{prefix}2.14.0");
        let a = allowed(pattern, &tag);
        let p = hub::release_rules::TagPattern::parse(pattern).unwrap();
        for text in [
            "2.14.0",
            "2.13.0",
            "2.14.0 ",
            " 2.14.0",
            "v2.14.0",
            "rel-2.14.0",
            "2.14.0-rc.1",
            "02.14.0",
            "2.14",
            "",
        ] {
            let got = check(&a, text);
            if text == "2.14.0" {
                assert!(got.is_ok(), "{pattern}");
            } else {
                assert_eq!(
                    got.clone().unwrap_err(),
                    FileRefusal::Mismatch,
                    "{pattern} {text:?}"
                );
            }
            assert_eq!(
                matches(&p, a.tag(), text),
                got.is_ok(),
                "{pattern} {text:?}"
            );
        }
    }
}

#[test]
fn matches_takes_a_requested_tag_with_no_allowed() {
    let p = hub::release_rules::TagPattern::parse("v<semver>").unwrap();
    assert!(matches(&p, "v1.2.3", "1.2.3"));
    assert!(!matches(&p, "v1.2.3", "1.2.4"));
    assert!(!matches(&p, "1.2.3", "1.2.3"));
    assert!(!matches(&p, "v1.2.3", "v1.2.3"));
    assert!(!matches(&p, "v1.2.3", ""));
    let bare = hub::release_rules::TagPattern::parse("<semver>").unwrap();
    assert!(matches(&bare, "1.2.3", "1.2.3"));
    // With no prefix a file version of `v1.2.3` is the tag `v1.2.3`; `check`
    // takes no pattern, so it cannot be fooled this way.
    assert!(matches(&bare, "v1.2.3", "v1.2.3"));
    let a = allowed("<semver>", "1.2.3");
    assert_eq!(check(&a, "v1.2.3").unwrap_err(), FileRefusal::Mismatch);
}

#[test]
fn a_file_read_through_version_of_feeds_the_check() {
    let a = allowed("v<semver>", "v0.2.0");
    let file = FileAt::Found(br#"{"name":"a","version":"0.2.0"}"#.to_vec());
    let version = version_of(VersionKind::Npm, &file).unwrap();
    assert!(check(&a, &version).is_ok());
    let old = FileAt::Found(br#"{"version":"0.1.9"}"#.to_vec());
    let version = version_of(VersionKind::Npm, &old).unwrap();
    assert_eq!(check(&a, &version).unwrap_err(), FileRefusal::Mismatch);
}

// ---- the names ----

#[test]
fn the_seven_names_are_fixed_in_order_unique_and_equal_to_their_json() {
    let names: Vec<&str> = FileRefusal::ALL.iter().map(|r| r.name()).collect();
    assert_eq!(
        names,
        [
            "version_file_missing",
            "version_file_too_large",
            "version_file_not_utf8",
            "version_file_unparseable",
            "version_file_no_version",
            "version_file_ambiguous",
            "version_mismatch",
        ]
    );
    for r in FileRefusal::ALL {
        assert_eq!(
            serde_json::to_string(&r).unwrap(),
            format!("\"{}\"", r.name())
        );
    }
    for (i, n) in names.iter().enumerate() {
        assert!(!names[..i].contains(n), "{n}");
    }
}

#[test]
fn no_meaning_holds_a_tag_a_version_or_a_path() {
    for r in FileRefusal::ALL {
        let m = r.meaning();
        assert!(!m.is_empty());
        for word in ["2.14.0", "v2.14", "Cargo.toml", "package.json", "rel-", "/"] {
            assert!(!m.contains(word), "{m}");
        }
    }
}

#[test]
fn the_module_is_pure() {
    let text = include_str!("../src/version_file.rs");
    for word in [
        "async fn",
        ".await",
        "tracing",
        "println",
        "eprintln",
        "dbg!",
        "SystemTime",
        "Instant",
        "std::fs",
        "github_rest",
        "https",
        "fake",
    ] {
        assert!(!text.contains(word), "version_file.rs mentions {word:?}");
    }
}

#[test]
fn matched_has_no_way_in_but_check() {
    let text = include_str!("../src/version_file.rs");
    let before = &text[..text.find("pub struct Matched").unwrap()];
    let derive = before.lines().rev().find(|l| l.contains("derive")).unwrap();
    assert_eq!(derive.trim(), "#[derive(Debug, Clone, PartialEq, Eq)]");
    for word in [
        "impl Default for Matched",
        "impl From",
        "Deserialize for Matched",
    ] {
        assert!(!text.contains(word), "{word}");
    }
}
