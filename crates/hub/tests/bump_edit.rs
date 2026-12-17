//! The text edits of a version bump (P3-05, part 1): pure, so no fake, no
//! database and no network.

use std::path::{Path, PathBuf};

use hub::bump_edit::{
    BUMP_FILE_MAX, BumpKind, EditRefusal, edit_bump_file, edit_version_file, project_name,
};
use hub::release_rules::Version;
use hub::sources::github::FILE_MAX;
use hub::version_file::{VersionKind, read_version};

fn v(major: u64, minor: u64, patch: u64) -> Version {
    Version {
        major,
        minor,
        patch,
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(root().join("fixtures/bump").join(name)).unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// The numbers (from 0) of the lines that differ. The files must have the same
/// number of lines.
fn changed_lines(before: &[u8], after: &[u8]) -> Vec<usize> {
    let (a, b) = (text(before), text(after));
    let a: Vec<&str> = a.split_inclusive('\n').collect();
    let b: Vec<&str> = b.split_inclusive('\n').collect();
    assert_eq!(a.len(), b.len(), "the line count changed");
    (0..a.len()).filter(|i| a[*i] != b[*i]).collect()
}

fn lines(bytes: &[u8]) -> Vec<String> {
    text(bytes)
        .split_inclusive('\n')
        .map(str::to_string)
        .collect()
}

fn crlf(bytes: &[u8]) -> Vec<u8> {
    text(bytes).replace('\n', "\r\n").into_bytes()
}

// ---- ninja-admin's own files ----

#[test]
fn ninja_admins_own_cargo_files_change_the_three_version_lines_and_nothing_else() {
    let toml = std::fs::read(root().join("Cargo.toml")).unwrap();
    let lock = std::fs::read(root().join("Cargo.lock")).unwrap();
    let old = read_version(VersionKind::Cargo, &toml).unwrap();
    let parts: Vec<u64> = old.split('.').map(|p| p.parse().unwrap()).collect();
    let new = v(parts[0], parts[1], parts[2] + 1);

    let t = edit_version_file(VersionKind::Cargo, &toml, new).unwrap();
    assert_eq!(t.lines_changed, 1);
    let changed = changed_lines(&toml, &t.bytes);
    assert_eq!(changed.len(), 1);
    assert_eq!(
        lines(&toml)[changed[0]].trim_end(),
        format!("version = \"{old}\"")
    );
    assert_eq!(
        lines(&t.bytes)[changed[0]].trim_end(),
        format!("version = \"{}\"", new.text())
    );

    let l = edit_bump_file(BumpKind::CargoLock, &lock, &old, new, None).unwrap();
    assert_eq!(l.lines_changed, 2);
    let changed = changed_lines(&lock, &l.bytes);
    assert_eq!(changed.len(), 2);
    let before = lines(&lock);
    let after = lines(&l.bytes);
    for i in changed {
        assert_eq!(before[i].trim_end(), format!("version = \"{old}\""));
        assert_eq!(after[i].trim_end(), format!("version = \"{}\"", new.text()));
        // The name line above it is one of the two workspace packages.
        let name = before[i - 1].trim_end();
        assert!(
            name == "name = \"ninja-admin-contract\"" || name == "name = \"ninja-admin-hub\"",
            "{name}"
        );
    }
    // The result still parses with the new version in the version file.
    assert_eq!(
        read_version(VersionKind::Cargo, &t.bytes).unwrap(),
        new.text()
    );
}

// ---- kage-api's shaped files ----

/// The rule of kage-api's `scripts/package.sh`: the text between the first two
/// double quotes of the first `version` line under exactly `[project]`.
fn awk_version(bytes: &[u8]) -> Option<String> {
    let mut on = false;
    for line in text(bytes).lines() {
        if line.starts_with('[') {
            on = line.trim_end() == "[project]";
            continue;
        }
        let rest = line.strip_prefix("version");
        if on && rest.is_some_and(|r| r.trim_start_matches([' ', '\t']).starts_with('=')) {
            return line.split('"').nth(1).map(str::to_string);
        }
    }
    None
}

#[test]
fn pyproject_changes_one_line_and_the_awk_rule_reads_the_new_version() {
    let f = fixture("kage-api/pyproject.toml");
    let e = edit_version_file(VersionKind::Pyproject, &f, v(0, 6, 1)).unwrap();
    assert_eq!(e.lines_changed, 1);
    assert_eq!(changed_lines(&f, &e.bytes), vec![2]);
    assert_eq!(lines(&e.bytes)[2], "version = \"0.6.1\"\n");
    assert_eq!(awk_version(&f).as_deref(), Some("0.6.0"));
    assert_eq!(awk_version(&e.bytes).as_deref(), Some("0.6.1"));
    // The later table's own `version` is not touched.
    assert!(text(&e.bytes).contains("[tool.example]\nversion = \"9.9.9\"\n"));
}

#[test]
fn uv_lock_changes_only_the_editable_entry() {
    let py = fixture("kage-api/pyproject.toml");
    let name = project_name(&py).unwrap();
    assert_eq!(name, "kage-api");
    let f = fixture("kage-api/uv.lock");
    let e = edit_bump_file(BumpKind::UvLock, &f, "0.6.0", v(0, 6, 1), Some(&name)).unwrap();
    assert_eq!(e.lines_changed, 1);
    let changed = changed_lines(&f, &e.bytes);
    assert_eq!(changed.len(), 1);
    assert_eq!(lines(&f)[changed[0] - 1], "name = \"kage-api\"\n");
    assert_eq!(lines(&e.bytes)[changed[0]], "version = \"0.6.1\"\n");
    // The registry package that also has 0.6.0 is untouched.
    assert!(text(&e.bytes).contains("name = \"alpha-lib\"\nversion = \"0.6.0\"\n"));
}

#[test]
fn the_pyproject_and_the_uv_lock_change_two_lines_in_total() {
    let py = fixture("kage-api/pyproject.toml");
    let lock = fixture("kage-api/uv.lock");
    let a = edit_version_file(VersionKind::Pyproject, &py, v(1, 0, 0)).unwrap();
    let b = edit_bump_file(
        BumpKind::UvLock,
        &lock,
        "0.6.0",
        v(1, 0, 0),
        Some("Kage_API"),
    )
    .unwrap();
    assert_eq!(
        changed_lines(&py, &a.bytes).len() + changed_lines(&lock, &b.bytes).len(),
        2
    );
}

#[test]
fn openapi_changes_info_version_only() {
    let f = fixture("kage-api/openapi.json");
    let e = edit_bump_file(BumpKind::Openapi, &f, "0.6.0", v(0, 7, 0), None).unwrap();
    assert_eq!(e.lines_changed, 1);
    let changed = changed_lines(&f, &e.bytes);
    assert_eq!(changed, vec![5]);
    assert_eq!(lines(&e.bytes)[5], "    \"version\": \"0.7.0\"\n");
    // The schema's property and required list keep their `version`.
    let after = text(&e.bytes);
    assert!(after.contains("\"version\": {\n            \"type\": \"string\""));
    assert!(after.contains("\"name\",\n          \"version\"\n"));
}

// ---- kage-recorder's shaped package.json ----

#[test]
fn package_json_changes_the_top_level_version_only() {
    let f = fixture("kage-recorder/package.json");
    let e = edit_version_file(VersionKind::Npm, &f, v(0, 2, 0)).unwrap();
    assert_eq!(e.lines_changed, 1);
    assert_eq!(changed_lines(&f, &e.bytes), vec![3]);
    assert_eq!(lines(&e.bytes)[3], "  \"version\": \"0.2.0\",\n");
    // The same text a package manager writes: the spacing stays.
    let after = text(&e.bytes);
    assert!(after.contains("\"example-lib\": \"0.1.0\""));
    assert!(after.contains("\"meta\": {\n    \"version\": \"0.1.0\""));
}

// ---- line ends ----

#[test]
fn crlf_copies_keep_their_line_ends() {
    let py = crlf(&fixture("kage-api/pyproject.toml"));
    let e = edit_version_file(VersionKind::Pyproject, &py, v(0, 6, 1)).unwrap();
    assert_eq!(changed_lines(&py, &e.bytes), vec![2]);
    assert_eq!(lines(&e.bytes)[2], "version = \"0.6.1\"\r\n");

    let lock = crlf(&fixture("kage-api/uv.lock"));
    let e = edit_bump_file(
        BumpKind::UvLock,
        &lock,
        "0.6.0",
        v(0, 6, 1),
        Some("kage-api"),
    )
    .unwrap();
    assert_eq!(e.lines_changed, 1);
    assert_eq!(
        text(&e.bytes).matches("\r\n").count(),
        text(&lock).matches("\r\n").count()
    );
    assert_eq!(
        text(&e.bytes).matches('\n').count(),
        text(&e.bytes).matches("\r\n").count()
    );

    let toml = b"[workspace.package]\r\nversion = \"1.2.3\"\r\nedition = \"2024\"\r\n";
    let e = edit_version_file(VersionKind::Cargo, toml, v(1, 2, 4)).unwrap();
    assert_eq!(
        e.bytes,
        b"[workspace.package]\r\nversion = \"1.2.4\"\r\nedition = \"2024\"\r\n"
    );

    let cl = b"version = 4\r\n\r\n[[package]]\r\nname = \"a\"\r\nversion = \"1.2.3\"\r\n";
    let e = edit_bump_file(BumpKind::CargoLock, cl, "1.2.3", v(1, 3, 0), None).unwrap();
    assert_eq!(
        e.bytes,
        b"version = 4\r\n\r\n[[package]]\r\nname = \"a\"\r\nversion = \"1.3.0\"\r\n"
    );

    let js = crlf(&fixture("kage-recorder/package.json"));
    let e = edit_version_file(VersionKind::Npm, &js, v(0, 1, 1)).unwrap();
    assert_eq!(changed_lines(&js, &e.bytes), vec![3]);
}

// ---- the lock entries ----

const CARGO_LOCK: &str = "version = 4\n\n[[package]]\nname = \"a\"\nversion = \"1.2.3\"\ndependencies = [\n \"b\",\n]\n\n[[package]]\nname = \"b\"\nversion = \"1.2.3\"\n\n[[package]]\nname = \"c\"\nversion = \"1.2.3\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";

#[test]
fn cargo_lock_changes_every_source_less_entry_with_the_old_version() {
    let e = edit_bump_file(
        BumpKind::CargoLock,
        CARGO_LOCK.as_bytes(),
        "1.2.3",
        v(1, 2, 4),
        None,
    )
    .unwrap();
    assert_eq!(e.lines_changed, 2);
    let after = text(&e.bytes);
    assert!(after.contains("name = \"a\"\nversion = \"1.2.4\"\n"));
    assert!(after.contains("name = \"b\"\nversion = \"1.2.4\"\n"));
    assert!(after.contains("name = \"c\"\nversion = \"1.2.3\"\nsource"));
}

#[test]
fn uv_lock_with_two_editable_entries_is_refused() {
    let mut f = text(&fixture("kage-api/uv.lock"));
    f.push_str(
        "\n[[package]]\nname = \"other\"\nversion = \"0.6.0\"\nsource = { editable = \".\" }\n",
    );
    let r = edit_bump_file(
        BumpKind::UvLock,
        f.as_bytes(),
        "0.6.0",
        v(0, 6, 1),
        Some("kage-api"),
    );
    assert_eq!(r.unwrap_err(), EditRefusal::BumpFile);
}

#[test]
fn uv_lock_with_no_editable_entry_or_another_name_is_refused() {
    let f = fixture("kage-api/uv.lock");
    let none = text(&f).replace(
        "source = { editable = \".\" }",
        "source = { virtual = \".\" }",
    );
    for (bytes, name) in [
        (none.into_bytes(), Some("kage-api")),
        (f.clone(), Some("someone-else")),
        (f.clone(), None),
    ] {
        let r = edit_bump_file(BumpKind::UvLock, &bytes, "0.6.0", v(0, 6, 1), name);
        assert_eq!(r.unwrap_err(), EditRefusal::BumpFile);
    }
}

#[test]
fn a_header_count_that_differs_from_the_parsed_array_is_refused() {
    // A `[[package]]` line inside a multi-line string is not a header.
    let f = "version = 1\n\n[[package]]\nname = \"kage-api\"\nversion = \"0.6.0\"\nsource = { editable = \".\" }\nnote = \"\"\"\n[[package]]\n\"\"\"\n";
    let r = edit_bump_file(
        BumpKind::UvLock,
        f.as_bytes(),
        "0.6.0",
        v(0, 6, 1),
        Some("kage-api"),
    );
    assert_eq!(r.unwrap_err(), EditRefusal::BumpFile);
}

#[test]
fn a_changed_cargo_name_that_is_not_unique_is_refused() {
    let f = "[[package]]\nname = \"a\"\nversion = \"1.2.3\"\n\n[[package]]\nname = \"a\"\nversion = \"9.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
    let r = edit_bump_file(BumpKind::CargoLock, f.as_bytes(), "1.2.3", v(1, 2, 4), None);
    assert_eq!(r.unwrap_err(), EditRefusal::BumpFile);
}

#[test]
fn a_cargo_lock_with_no_entry_at_the_old_version_is_refused() {
    let r = edit_bump_file(
        BumpKind::CargoLock,
        CARGO_LOCK.as_bytes(),
        "1.2.2",
        v(1, 2, 4),
        None,
    );
    assert_eq!(r.unwrap_err(), EditRefusal::BumpFile);
    // Only registry entries at that version.
    let only = "[[package]]\nname = \"c\"\nversion = \"1.2.3\"\nsource = \"registry+x\"\n";
    let r = edit_bump_file(
        BumpKind::CargoLock,
        only.as_bytes(),
        "1.2.3",
        v(1, 2, 4),
        None,
    );
    assert_eq!(r.unwrap_err(), EditRefusal::BumpFile);
}

#[test]
fn a_bump_file_that_does_not_hold_the_old_version_is_refused() {
    let lock = fixture("kage-api/uv.lock");
    let r = edit_bump_file(
        BumpKind::UvLock,
        &lock,
        "0.5.0",
        v(0, 6, 1),
        Some("kage-api"),
    );
    assert_eq!(r.unwrap_err(), EditRefusal::BumpFile);
    let api = fixture("kage-api/openapi.json");
    let r = edit_bump_file(BumpKind::Openapi, &api, "0.5.0", v(0, 6, 1), None);
    assert_eq!(r.unwrap_err(), EditRefusal::BumpFile);
}

// ---- lines that are not plain ----

#[test]
fn a_version_line_that_is_not_plain_is_refused_in_each_toml_kind() {
    let cargo = [
        "[workspace.package]\nversion = \"1.2.3\" # now\n",
        "[workspace.package]\nversion = '1.2.3'\n",
        "[workspace.package]\nversion = { x = \"1.2.3\" }\n",
        "[workspace.package]\nversion = \"1.2.3\" \"\n",
    ];
    for c in cargo {
        let r = edit_version_file(VersionKind::Cargo, c.as_bytes(), v(1, 2, 4));
        assert_eq!(r.map(|_| ()), Err(EditRefusal::Version), "{c}");
    }
    let py = [
        "[project]\nname = \"x\"\nversion = \"1.2.3\" # now\n",
        "[project]\nname = \"x\"\nversion = '1.2.3'\n",
        "[project]\nname = \"x\"\n  version = \"1.2.3\"\n",
        "[project]\nname = \"x\"\nversion  = \"1.2.3\"\n",
        "[project]\nname = \"x\"\nversion = \"1.2.3\" \n",
        "[project] # x\nname = \"x\"\nversion = \"1.2.3\"\n",
    ];
    for p in py {
        let r = edit_version_file(VersionKind::Pyproject, p.as_bytes(), v(1, 2, 4));
        assert_eq!(r.map(|_| ()), Err(EditRefusal::Version), "{p}");
    }
}

#[test]
fn a_lock_version_line_that_is_not_plain_is_refused() {
    let uv = text(&fixture("kage-api/uv.lock"));
    let plain = "name = \"kage-api\"\nversion = \"0.6.0\"\n";
    assert!(uv.contains(plain));
    for line in [
        "version = \"0.6.0\" # x",
        "version = '0.6.0'",
        "  version = \"0.6.0\"",
    ] {
        let f = uv.replace(plain, &format!("name = \"kage-api\"\n{line}\n"));
        assert_ne!(f, uv, "{line}");
        let r = edit_bump_file(
            BumpKind::UvLock,
            f.as_bytes(),
            "0.6.0",
            v(0, 6, 1),
            Some("kage-api"),
        );
        assert_eq!(r.map(|_| ()), Err(EditRefusal::BumpFile), "uv-lock: {line}");
    }
    let lock = |line: &str| format!("version = 4\n\n[[package]]\nname = \"a\"\n{line}\n");
    let ok = lock("version = \"1.2.3\"");
    let r = edit_bump_file(
        BumpKind::CargoLock,
        ok.as_bytes(),
        "1.2.3",
        v(1, 2, 4),
        None,
    );
    assert!(r.is_ok(), "the plain line in the template is edited");
    for line in [
        "version = \"1.2.3\" # x",
        "version = '1.2.3'",
        "  version = \"1.2.3\"",
    ] {
        let f = lock(line);
        let r = edit_bump_file(BumpKind::CargoLock, f.as_bytes(), "1.2.3", v(1, 2, 4), None);
        assert_eq!(
            r.map(|_| ()),
            Err(EditRefusal::BumpFile),
            "cargo-lock: {line}"
        );
    }
}

#[test]
fn cargo_allows_blanks_around_the_version_line() {
    let c = "[workspace.package]  \n\tversion\t=  \"1.2.3\"  \n";
    let e = edit_version_file(VersionKind::Cargo, c.as_bytes(), v(1, 2, 4)).unwrap();
    assert_eq!(
        text(&e.bytes),
        "[workspace.package]  \n\tversion\t=  \"1.2.4\"  \n"
    );
}

#[test]
fn cargo_package_version_is_used_when_there_is_no_workspace_version() {
    let c = "[package]\nname = \"x\"\nversion = \"1.2.3\"\n\n[dependencies]\nversion = \"1.2.3\"\n";
    let e = edit_version_file(VersionKind::Cargo, c.as_bytes(), v(1, 2, 4)).unwrap();
    assert_eq!(
        text(&e.bytes),
        "[package]\nname = \"x\"\nversion = \"1.2.4\"\n\n[dependencies]\nversion = \"1.2.3\"\n"
    );
}

#[test]
fn a_workspace_member_inheriting_the_version_leaves_package_alone() {
    let c = "[workspace.package]\nversion = \"1.2.3\"\n\n[package]\nname = \"x\"\nversion.workspace = true\n";
    let e = edit_version_file(VersionKind::Cargo, c.as_bytes(), v(1, 3, 0)).unwrap();
    assert_eq!(
        text(&e.bytes),
        "[workspace.package]\nversion = \"1.3.0\"\n\n[package]\nname = \"x\"\nversion.workspace = true\n"
    );
}

#[test]
fn both_cargo_tables_holding_the_version_as_text_are_refused() {
    let c = "[workspace.package]\nversion = \"1.2.3\"\n\n[package]\nname = \"x\"\nversion = \"1.2.3\"\n";
    let r = edit_version_file(VersionKind::Cargo, c.as_bytes(), v(1, 2, 4));
    assert_eq!(r.map(|_| ()), Err(EditRefusal::Version));
}

// ---- JSON key paths ----

#[test]
fn a_json_key_that_is_missing_not_a_string_or_written_twice_is_refused() {
    let cases = [
        "{\"name\": \"x\"}",
        "{\"version\": 1}",
        "{\"version\": [\"1.2.3\"]}",
        "{\"version\": \"1.2.3\", \"version\": \"1.2.3\"}",
        "{\"vers\\u0069on\": \"1.2.3\"}",
        "{\"version\": \"1.2.\\u0033\"}",
        "{\"a\": {\"version\": \"1.2.3\"}}",
        "[{\"version\": \"1.2.3\"}]",
        "{\"version\": \"1.2.3\"} x",
    ];
    for c in cases {
        let r = edit_version_file(VersionKind::Npm, c.as_bytes(), v(1, 2, 4));
        assert_eq!(r.map(|_| ()), Err(EditRefusal::Version), "{c}");
    }
    let cases = [
        "{\"info\": {}}",
        "{\"info\": {\"version\": 1}}",
        "{\"info\": {\"version\": \"1.2.3\", \"version\": \"1.2.3\"}}",
        "{\"version\": \"1.2.3\"}",
    ];
    for c in cases {
        let r = edit_bump_file(BumpKind::Openapi, c.as_bytes(), "1.2.3", v(1, 2, 4), None);
        assert_eq!(r.map(|_| ()), Err(EditRefusal::BumpFile), "{c}");
    }
}

#[test]
fn json_strings_with_escapes_and_nesting_do_not_confuse_the_scanner() {
    let c = "{\"a\": \"x\\\"version\\\": \\\"1.2.3\\\"\", \"b\": {\"version\": \"1.2.3\"}, \"version\": \"1.2.3\", \"c\": [{\"version\": \"1.2.3\"}]}";
    let e = edit_version_file(VersionKind::Npm, c.as_bytes(), v(1, 2, 4)).unwrap();
    assert_eq!(
        text(&e.bytes),
        c.replace(
            "\"version\": \"1.2.3\", \"c\"",
            "\"version\": \"1.2.4\", \"c\""
        )
    );
}

#[test]
fn the_parse_again_check_refuses_a_key_written_with_an_escape() {
    // The scanner finds only the plainly written key. serde_json keeps the
    // last of two equal keys, so the parsed values differ from the edit and
    // only the parse-again check refuses this.
    let c = r#"{"info": {"version": "1.2.3", "vers\u0069on": "1.2.3"}}"#;
    assert!(c.contains('\\'), "the escape must really be in the input");
    assert!(!c.contains(r#""version": "1.2.3", "version""#));
    let r = edit_bump_file(BumpKind::Openapi, c.as_bytes(), "1.2.3", v(1, 2, 4), None);
    assert_eq!(r.map(|_| ()), Err(EditRefusal::BumpFile));
}

// ---- the versions ----

#[test]
fn a_new_version_that_is_not_higher_is_refused() {
    let py = fixture("kage-api/pyproject.toml");
    for new in [v(0, 6, 0), v(0, 5, 9), v(0, 0, 1)] {
        let r = edit_version_file(VersionKind::Pyproject, &py, new);
        assert_eq!(r.map(|_| ()), Err(EditRefusal::Version));
        let lock = fixture("kage-api/uv.lock");
        let r = edit_bump_file(BumpKind::UvLock, &lock, "0.6.0", new, Some("kage-api"));
        assert_eq!(r.map(|_| ()), Err(EditRefusal::BumpFile));
    }
}

#[test]
fn an_old_version_that_is_not_plain_is_refused() {
    for old in ["1.2.3-alpha.1", "1.2", "01.2.3", "1.2.3+b"] {
        let c = format!("[project]\nname = \"x\"\nversion = \"{old}\"\n");
        let r = edit_version_file(VersionKind::Pyproject, c.as_bytes(), v(9, 0, 0));
        assert_eq!(r.map(|_| ()), Err(EditRefusal::Version), "{old}");
        let r = edit_bump_file(BumpKind::CargoLock, b"", old, v(9, 0, 0), None);
        assert_eq!(r.map(|_| ()), Err(EditRefusal::BumpFile), "{old}");
    }
}

// ---- sizes, encodings, totality ----

#[test]
fn files_that_are_not_utf8_or_over_the_cap_are_refused() {
    let r = edit_version_file(VersionKind::Npm, &[0xff, 0xfe, b'{'], v(1, 0, 0));
    assert_eq!(r.map(|_| ()), Err(EditRefusal::Version));
    let r = edit_bump_file(BumpKind::Openapi, &[0xff, 0xfe], "0.1.0", v(1, 0, 0), None);
    assert_eq!(r.map(|_| ()), Err(EditRefusal::BumpFile));

    let mut big = b"{\"version\": \"0.1.0\", \"pad\": \"".to_vec();
    big.resize(FILE_MAX + 1, b'x');
    big.extend_from_slice(b"\"}");
    let r = edit_version_file(VersionKind::Npm, &big, v(1, 0, 0));
    assert_eq!(r.map(|_| ()), Err(EditRefusal::Version));

    // A bump file may be bigger than a version file, up to its own cap.
    let mut ok = b"{\"info\": {\"version\": \"0.1.0\"}, \"pad\": \"".to_vec();
    ok.resize(FILE_MAX + 10, b'x');
    ok.extend_from_slice(b"\"}");
    assert!(edit_bump_file(BumpKind::Openapi, &ok, "0.1.0", v(1, 0, 0), None).is_ok());
    ok.resize(BUMP_FILE_MAX, b'x');
    ok.extend_from_slice(b"\"}");
    let r = edit_bump_file(BumpKind::Openapi, &ok, "0.1.0", v(1, 0, 0), None);
    assert_eq!(r.map(|_| ()), Err(EditRefusal::BumpFile));
}

#[test]
fn no_cut_of_any_fixture_makes_an_edit_panic() {
    let cargo = std::fs::read(root().join("Cargo.toml")).unwrap();
    let cargo_old = read_version(VersionKind::Cargo, &cargo).unwrap();
    let cargo_lock = std::fs::read(root().join("Cargo.lock")).unwrap();
    let files: Vec<(&str, Vec<u8>)> = vec![
        ("cargo", cargo),
        ("cargo-lock", cargo_lock),
        ("py", fixture("kage-api/pyproject.toml")),
        ("uv", fixture("kage-api/uv.lock")),
        ("api", fixture("kage-api/openapi.json")),
        ("npm", fixture("kage-recorder/package.json")),
    ];
    for (kind, bytes) in files {
        let step = (bytes.len() / 250).max(1);
        let mut cuts = 0;
        for at in (0..=bytes.len()).step_by(step) {
            let cut = &bytes[..at];
            let new = v(99, 0, 0);
            let _ = match kind {
                "cargo" => edit_version_file(VersionKind::Cargo, cut, new).map(|_| ()),
                "py" => edit_version_file(VersionKind::Pyproject, cut, new).map(|_| ()),
                "npm" => edit_version_file(VersionKind::Npm, cut, new).map(|_| ()),
                "cargo-lock" => {
                    edit_bump_file(BumpKind::CargoLock, cut, &cargo_old, new, None).map(|_| ())
                }
                "uv" => edit_bump_file(BumpKind::UvLock, cut, "0.6.0", new, Some("kage-api"))
                    .map(|_| ()),
                _ => edit_bump_file(BumpKind::Openapi, cut, "0.6.0", new, None).map(|_| ()),
            };
            cuts += 1;
        }
        // Every byte of a file shorter than 200 bytes is a cut.
        assert!(cuts >= 200.min(bytes.len() + 1), "{kind}: {cuts} cuts");
    }
    // Deep nesting does not overflow the stack.
    let deep = format!("{}1{}", "[".repeat(100_000), "]".repeat(100_000));
    assert!(edit_version_file(VersionKind::Npm, deep.as_bytes(), v(9, 0, 0)).is_err());
}

#[test]
fn debug_of_an_edit_and_of_a_refusal_holds_no_file_text() {
    let f = fixture("kage-api/pyproject.toml");
    let e = edit_version_file(VersionKind::Pyproject, &f, v(0, 6, 1)).unwrap();
    let shown = format!("{e:?}");
    assert!(
        !shown.contains("kage-api") && !shown.contains("0.6.1"),
        "{shown}"
    );
    assert_eq!(EditRefusal::Version.name(), "version");
    assert_eq!(EditRefusal::BumpFile.name(), "bump_file");
}
