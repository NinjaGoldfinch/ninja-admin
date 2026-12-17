//! The text edits of a version bump (P3-05, part 1): pure functions that take a
//! file's bytes and a new version and give back the new bytes. There is no
//! route, no read of GitHub, no clock, no disk access and no logging here.
//!
//! Every edit changes only the text between the two double quotes of a version
//! value, and that text must be exactly the old version. All other bytes (line
//! ends, spacing, comments, order) stay as they were. After each edit the
//! original and the result are parsed again: the parsed result must equal the
//! parsed original with only the version value or values set to the new
//! version, else the edit is refused. For a version file,
//! [`read_version`](crate::version_file::read_version) must also give the new
//! version.
//!
//! # Rules
//!
//! - `cargo` (`Cargo.toml`): the rule of `scripts/bump-version.sh`. A header is
//!   a line that starts with `[`. The section is `[workspace.package]`
//!   (trailing spaces allowed), or `[package]` when the file has no
//!   `[workspace.package]` version. The first line there that starts with
//!   `version`, spaces, `=` must be `version = "<old>"` with spaces or tabs
//!   allowed before `version`, around `=` and at the end.
//! - `pyproject`: the rule of kage-api's `scripts/package.sh`. The section is
//!   on only after a line that is exactly `[project]` (trailing spaces
//!   allowed) and off at any other line that starts with `[`. The first line
//!   there that starts with `version`, spaces, `=` must be exactly
//!   `version = "<old>"` from its first column.
//! - `npm` and `openapi`: a hand-written scanner that knows strings, escapes
//!   and nesting finds the string value at a key path: `version` at the top
//!   level, or `info` then `version`. The key must be written plainly, and
//!   nested or later `version` keys elsewhere are never touched.
//! - `uv-lock`: the `[[package]]` header lines must be as many as the parsed
//!   `package` array. Exactly one parsed entry has `source = { editable = "." }`
//!   and its name must be the version file's `[project]` name (both
//!   normalised). In its lines, up to the next line that starts with `[`,
//!   exactly one line is `version = "<old>"`.
//! - `cargo-lock`: the same header rule. Every entry that has no `source` key
//!   and whose version is the old version is changed, one or more. The name of
//!   each changed entry must be the name of no other entry (other entries name
//!   it as `"name version"`, which a text edit would miss). A path package that
//!   has its own version equal to the workspace's would be changed too; the
//!   pull request's CI (`--locked`) would show it.
//!
//! A refusal holds no text of any file. No type here that holds file bytes has
//! a derived `Debug`.

use std::fmt;

use serde::{Deserialize, Deserializer};

use crate::release_rules::{Version, parse_version};
use crate::sources::github::{FILE_MAX, is_repo_path};
use crate::version_file::{VersionKind, read_version};

/// The most bytes of a bump file the edits accept: 1 MiB, the Contents API's
/// limit for inline content.
pub const BUMP_FILE_MAX: usize = 1024 * 1024;

/// The most entries `release.bump_files` may hold.
pub const BUMP_FILES_MAX: usize = 4;

/// Deepest JSON nesting the scanner follows.
const JSON_DEPTH: usize = 64;

/// How a bump file is edited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BumpKind {
    /// `Cargo.lock`: the workspace packages that inherit the version.
    CargoLock,
    /// `uv.lock`: the editable entry of the project itself.
    UvLock,
    /// `openapi.json`: `info.version`.
    Openapi,
}

impl BumpKind {
    /// The fixed name, as written in the config.
    pub fn name(self) -> &'static str {
        match self {
            BumpKind::CargoLock => "cargo-lock",
            BumpKind::UvLock => "uv-lock",
            BumpKind::Openapi => "openapi",
        }
    }
}

impl<'de> Deserialize<'de> for BumpKind {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // The text of the value is not kept: the error never holds it.
        match String::deserialize(d)?.as_str() {
            "cargo-lock" => Ok(Self::CargoLock),
            "uv-lock" => Ok(Self::UvLock),
            "openapi" => Ok(Self::Openapi),
            _ => Err(serde::de::Error::custom(
                "release.bump_files kind must be cargo-lock, uv-lock or openapi",
            )),
        }
    }
}

/// A relative path in the repository that passed
/// [`is_repo_path`](crate::sources::github::is_repo_path).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BumpPath(String);

impl BumpPath {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One file the bump changes besides the version file, and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BumpFile {
    pub path: BumpPath,
    pub kind: BumpKind,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBumpFile {
    path: String,
    kind: BumpKind,
}

impl<'de> Deserialize<'de> for BumpFile {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = RawBumpFile::deserialize(d)?;
        if !is_repo_path(&raw.path) {
            return Err(serde::de::Error::custom(
                "release.bump_files path must be a relative path of up to 200 letters, \
                 digits, ., _, - and / (no leading /, no empty part, no ..)",
            ));
        }
        Ok(Self {
            path: BumpPath(raw.path),
            kind: raw.kind,
        })
    }
}

/// Why an edit was refused. It holds no text of any file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditRefusal {
    /// The version file could not be edited.
    Version,
    /// A bump file could not be edited.
    BumpFile,
}

impl EditRefusal {
    /// The fixed name.
    pub fn name(self) -> &'static str {
        match self {
            EditRefusal::Version => "version",
            EditRefusal::BumpFile => "bump_file",
        }
    }
}

/// The result of an edit: the new bytes and how many lines changed.
pub struct Edited {
    pub bytes: Vec<u8>,
    pub lines_changed: usize,
}

// Not derived: the bytes are never printed.
impl fmt::Debug for Edited {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Edited {{ bytes: <{} bytes>, lines_changed: {} }}",
            self.bytes.len(),
            self.lines_changed
        )
    }
}

/// One line without its `\n` and one `\r` before it.
struct Line<'a> {
    start: usize,
    text: &'a str,
}

fn lines_of(text: &str) -> Vec<Line<'_>> {
    let mut out = Vec::new();
    let mut start = 0;
    for raw in text.split_inclusive('\n') {
        let t = raw.strip_suffix('\n').unwrap_or(raw);
        let t = t.strip_suffix('\r').unwrap_or(t);
        out.push(Line { start, text: t });
        start += raw.len();
    }
    out
}

fn is_blank(b: u8) -> bool {
    b == b' ' || b == b'\t'
}

/// The index after `version`, blanks and `=`, when `text` starts that way.
/// `lead` allows blanks before `version`.
fn key_end(text: &str, lead: bool) -> Option<usize> {
    let b = text.as_bytes();
    let mut i = 0;
    if lead {
        while b.get(i).is_some_and(|c| is_blank(*c)) {
            i += 1;
        }
    }
    if b.get(i..i + 7)? != b"version" {
        return None;
    }
    i += 7;
    while b.get(i).is_some_and(|c| is_blank(*c)) {
        i += 1;
    }
    (b.get(i) == Some(&b'=')).then_some(i + 1)
}

/// The span of `old` inside `version = "<old>"` with blanks allowed (cargo).
fn loose_span(text: &str, old: &str) -> Option<(usize, usize)> {
    let b = text.as_bytes();
    let mut i = key_end(text, true)?;
    while b.get(i).is_some_and(|c| is_blank(*c)) {
        i += 1;
    }
    if b.get(i) != Some(&b'"') {
        return None;
    }
    let from = i + 1;
    let to = from + old.len();
    if b.get(from..to)? != old.as_bytes() || b.get(to) != Some(&b'"') {
        return None;
    }
    if !b[to + 1..].iter().all(|c| is_blank(*c)) {
        return None;
    }
    Some((from, to))
}

/// The span of `old` in a line that is exactly `version = "<old>"`.
fn exact_span(text: &str, old: &str) -> Option<(usize, usize)> {
    const HEAD: &str = "version = \"";
    let rest = text.strip_prefix(HEAD)?;
    (rest.strip_suffix('"')? == old).then_some((HEAD.len(), HEAD.len() + old.len()))
}

fn header_is(text: &str, header: &str) -> bool {
    text.starts_with('[') && text.trim_end_matches([' ', '\t']) == header
}

/// The span (in the whole text) of the version in the first `version` line of
/// the section `header`, with the line rule of `loose` or exact.
fn section_span(
    lines: &[Line<'_>],
    header: &str,
    old: &str,
    loose: bool,
) -> Option<(usize, usize)> {
    let mut on = false;
    for line in lines {
        if line.text.starts_with('[') {
            on = header_is(line.text, header);
            continue;
        }
        if on && key_end(line.text, loose).is_some() {
            let (a, b) = if loose {
                loose_span(line.text, old)?
            } else {
                exact_span(line.text, old)?
            };
            return Some((line.start + a, line.start + b));
        }
    }
    None
}

// ---- JSON ----

struct Scan<'a> {
    b: &'a [u8],
    i: usize,
    path: Vec<Option<&'a [u8]>>,
    target: &'a [&'a str],
    hits: Vec<(usize, usize)>,
}

impl<'a> Scan<'a> {
    fn ws(&mut self) {
        while self
            .b
            .get(self.i)
            .is_some_and(|c| matches!(c, b' ' | b'\t' | b'\n' | b'\r'))
        {
            self.i += 1;
        }
    }

    /// A string at `self.i`; its inner span.
    fn string(&mut self) -> Option<(usize, usize)> {
        if self.b.get(self.i) != Some(&b'"') {
            return None;
        }
        self.i += 1;
        let from = self.i;
        loop {
            match *self.b.get(self.i)? {
                b'"' => {
                    let span = (from, self.i);
                    self.i += 1;
                    return Some(span);
                }
                b'\\' => self.i += 2,
                c if c < 0x20 => return None,
                _ => self.i += 1,
            }
        }
    }

    fn at_target(&self) -> bool {
        self.path.len() == self.target.len()
            && self
                .path
                .iter()
                .zip(self.target)
                .all(|(p, t)| *p == Some(t.as_bytes()))
    }

    fn value(&mut self, depth: usize) -> Option<()> {
        if depth > JSON_DEPTH {
            return None;
        }
        self.ws();
        match *self.b.get(self.i)? {
            b'{' => {
                self.i += 1;
                self.ws();
                if self.b.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Some(());
                }
                loop {
                    self.ws();
                    let (ks, ke) = self.string()?;
                    self.ws();
                    if self.b.get(self.i) != Some(&b':') {
                        return None;
                    }
                    self.i += 1;
                    self.path.push(Some(&self.b[ks..ke]));
                    self.value(depth + 1)?;
                    self.path.pop();
                    self.ws();
                    match *self.b.get(self.i)? {
                        b',' => self.i += 1,
                        b'}' => {
                            self.i += 1;
                            return Some(());
                        }
                        _ => return None,
                    }
                }
            }
            b'[' => {
                self.i += 1;
                self.ws();
                if self.b.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Some(());
                }
                loop {
                    self.path.push(None);
                    self.value(depth + 1)?;
                    self.path.pop();
                    self.ws();
                    match *self.b.get(self.i)? {
                        b',' => self.i += 1,
                        b']' => {
                            self.i += 1;
                            return Some(());
                        }
                        _ => return None,
                    }
                }
            }
            b'"' => {
                let span = self.string()?;
                if self.at_target() {
                    self.hits.push(span);
                }
                Some(())
            }
            _ => {
                // A number, `true`, `false` or `null`: the parse check
                // validates it. Stop at a delimiter.
                let from = self.i;
                while self.b.get(self.i).is_some_and(|c| {
                    !matches!(c, b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r')
                }) {
                    self.i += 1;
                }
                (self.i > from).then_some(())
            }
        }
    }
}

/// The span of the one string value at `target` whose text is exactly `old`.
fn json_span(text: &str, target: &[&str], old: &str) -> Option<(usize, usize)> {
    let mut scan = Scan {
        b: text.as_bytes(),
        i: 0,
        path: Vec::new(),
        target,
        hits: Vec::new(),
    };
    scan.value(0)?;
    scan.ws();
    if scan.i != scan.b.len() {
        return None;
    }
    match scan.hits.as_slice() {
        [(a, b)] if &text.as_bytes()[*a..*b] == old.as_bytes() => Some((*a, *b)),
        _ => None,
    }
}

// ---- applying ----

/// `text` with each span (sorted, not overlapping) replaced by `new`, and the
/// number of distinct lines the spans are on.
fn apply(text: &str, spans: &[(usize, usize)], new: &str) -> (String, usize) {
    let mut out = String::with_capacity(text.len() + 8);
    let mut at = 0;
    let mut line_ids: Vec<usize> = Vec::new();
    for (a, b) in spans {
        out.push_str(&text[at..*a]);
        out.push_str(new);
        at = *b;
        let id = text.as_bytes()[..*a]
            .iter()
            .filter(|c| **c == b'\n')
            .count();
        if !line_ids.contains(&id) {
            line_ids.push(id);
        }
    }
    out.push_str(&text[at..]);
    (out, line_ids.len())
}

fn set_toml(table: &mut toml::Table, path: &[&str], new: &str) -> bool {
    let Some((last, parents)) = path.split_last() else {
        return false;
    };
    let mut cur = table;
    for p in parents {
        let Some(next) = cur.get_mut(*p).and_then(toml::Value::as_table_mut) else {
            return false;
        };
        cur = next;
    }
    match cur.get_mut(*last) {
        Some(v) => {
            *v = toml::Value::String(new.to_string());
            true
        }
        None => false,
    }
}

fn get_toml<'a>(table: &'a toml::Table, path: &[&str]) -> Option<&'a toml::Value> {
    let (last, parents) = path.split_last()?;
    let mut cur = table;
    for p in parents {
        cur = cur.get(*p)?.as_table()?;
    }
    cur.get(*last)
}

fn set_json(value: &mut serde_json::Value, path: &[&str], new: &str) -> bool {
    let mut cur = value;
    for p in path {
        let Some(next) = cur.get_mut(*p) else {
            return false;
        };
        cur = next;
    }
    *cur = serde_json::Value::String(new.to_string());
    true
}

// ---- the version file ----

/// Sets the version of a version file (`cargo`, `npm` or `pyproject`) to
/// `new`. The old version is what
/// [`read_version`](crate::version_file::read_version) gives: it must be plain
/// `MAJOR.MINOR.PATCH`, and `new` must be higher.
pub fn edit_version_file(
    kind: VersionKind,
    bytes: &[u8],
    new: Version,
) -> Result<Edited, EditRefusal> {
    let refuse = EditRefusal::Version;
    if bytes.len() > FILE_MAX {
        return Err(refuse);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| refuse)?;
    let old_text = read_version(kind, bytes).map_err(|_| refuse)?;
    let old = parse_version(&old_text).ok_or(refuse)?;
    if new <= old {
        return Err(refuse);
    }
    let new_text = new.text();
    let lines = lines_of(text);

    let (span, same) = match kind {
        VersionKind::Cargo => {
            let mut want: toml::Table = toml::from_str(text).map_err(|_| refuse)?;
            let ws_path = ["workspace", "package", "version"];
            let (header, path): (&str, &[&str]) = if get_toml(&want, &ws_path).is_some() {
                ("[workspace.package]", &ws_path)
            } else {
                ("[package]", &["package", "version"])
            };
            let span = section_span(&lines, header, &old_text, true).ok_or(refuse)?;
            if !set_toml(&mut want, path, &new_text) {
                return Err(refuse);
            }
            (span, Parsed::Toml(want))
        }
        VersionKind::Pyproject => {
            let mut want: toml::Table = toml::from_str(text).map_err(|_| refuse)?;
            let span = section_span(&lines, "[project]", &old_text, false).ok_or(refuse)?;
            if !set_toml(&mut want, &["project", "version"], &new_text) {
                return Err(refuse);
            }
            (span, Parsed::Toml(want))
        }
        VersionKind::Npm => {
            let mut want: serde_json::Value = serde_json::from_str(text).map_err(|_| refuse)?;
            let span = json_span(text, &["version"], &old_text).ok_or(refuse)?;
            if !set_json(&mut want, &["version"], &new_text) {
                return Err(refuse);
            }
            (span, Parsed::Json(want))
        }
    };
    let (edited, changed) = apply(text, &[span], &new_text);
    if !same.equals(&edited) {
        return Err(refuse);
    }
    if read_version(kind, edited.as_bytes()).as_deref() != Ok(new_text.as_str()) {
        return Err(refuse);
    }
    Ok(Edited {
        bytes: edited.into_bytes(),
        lines_changed: changed,
    })
}

/// The parsed value an edit must give.
enum Parsed {
    Toml(toml::Table),
    Json(serde_json::Value),
}

impl Parsed {
    fn equals(&self, edited: &str) -> bool {
        match self {
            Parsed::Toml(want) => toml::from_str::<toml::Table>(edited).is_ok_and(|g| &g == want),
            Parsed::Json(want) => {
                serde_json::from_str::<serde_json::Value>(edited).is_ok_and(|g| &g == want)
            }
        }
    }
}

/// The `[project]` `name` of a pyproject.toml, for the `uv-lock` edit.
pub fn project_name(bytes: &[u8]) -> Option<String> {
    if bytes.len() > FILE_MAX {
        return None;
    }
    let table: toml::Table = toml::from_str(std::str::from_utf8(bytes).ok()?).ok()?;
    get_toml(&table, &["project", "name"])?
        .as_str()
        .map(str::to_string)
}

// ---- the bump files ----

/// Lower case, each run of `-`, `_` and `.` as one `-` (PEP 503).
fn normalise(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut dash = false;
    for c in name.chars() {
        if matches!(c, '-' | '_' | '.') {
            if !dash {
                out.push('-');
            }
            dash = true;
        } else {
            out.extend(c.to_lowercase());
            dash = false;
        }
    }
    out
}

/// For each `[[package]]` header line, the span of its version line when
/// exactly one line up to the next `[` line is `version = "<old>"`.
fn block_spans(lines: &[Line<'_>], old: &str) -> Vec<Option<(usize, usize)>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].text == "[[package]]" {
            let mut found: Vec<(usize, usize)> = Vec::new();
            let mut j = i + 1;
            while j < lines.len() && !lines[j].text.starts_with('[') {
                if let Some((a, b)) = exact_span(lines[j].text, old) {
                    found.push((lines[j].start + a, lines[j].start + b));
                }
                j += 1;
            }
            out.push(match found.as_slice() {
                [one] => Some(*one),
                _ => None,
            });
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

fn packages(table: &toml::Table) -> Option<Vec<&toml::Table>> {
    table
        .get("package")?
        .as_array()?
        .iter()
        .map(toml::Value::as_table)
        .collect()
}

fn package_version(p: &toml::Table) -> Option<&str> {
    p.get("version")?.as_str()
}

/// Sets `new` as the version of the packages at `idx` in the parsed table.
fn set_packages(table: &mut toml::Table, idx: &[usize], new: &str) -> bool {
    let Some(arr) = table.get_mut("package").and_then(toml::Value::as_array_mut) else {
        return false;
    };
    for i in idx {
        let Some(t) = arr.get_mut(*i).and_then(toml::Value::as_table_mut) else {
            return false;
        };
        t.insert("version".into(), toml::Value::String(new.to_string()));
    }
    true
}

/// Sets the version of a bump file. `old` is the version file's old version
/// (plain `MAJOR.MINOR.PATCH`) and `new` must be higher. `project_name` is the
/// `[project]` name of the version file and is needed for `uv-lock` only; see
/// [`project_name`].
pub fn edit_bump_file(
    kind: BumpKind,
    bytes: &[u8],
    old: &str,
    new: Version,
    project_name: Option<&str>,
) -> Result<Edited, EditRefusal> {
    let refuse = EditRefusal::BumpFile;
    if bytes.len() > BUMP_FILE_MAX {
        return Err(refuse);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| refuse)?;
    let old_v = parse_version(old).ok_or(refuse)?;
    if new <= old_v {
        return Err(refuse);
    }
    let new_text = new.text();
    let lines = lines_of(text);

    let (spans, want) = match kind {
        BumpKind::Openapi => {
            let mut want: serde_json::Value = serde_json::from_str(text).map_err(|_| refuse)?;
            let span = json_span(text, &["info", "version"], old).ok_or(refuse)?;
            if !set_json(&mut want, &["info", "version"], &new_text) {
                return Err(refuse);
            }
            (vec![span], Parsed::Json(want))
        }
        BumpKind::UvLock | BumpKind::CargoLock => {
            let mut want: toml::Table = toml::from_str(text).map_err(|_| refuse)?;
            let pkgs = packages(&want).ok_or(refuse)?;
            let blocks = block_spans(&lines, old);
            let headers = lines.iter().filter(|l| l.text == "[[package]]").count();
            if headers != pkgs.len() || blocks.len() != pkgs.len() {
                return Err(refuse);
            }
            let idx: Vec<usize> = if kind == BumpKind::UvLock {
                let wanted = normalise(project_name.ok_or(refuse)?);
                let editable: Vec<usize> = pkgs
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| {
                        p.get("source")
                            .and_then(toml::Value::as_table)
                            .is_some_and(|s| {
                                s.len() == 1
                                    && s.get("editable").and_then(toml::Value::as_str) == Some(".")
                            })
                    })
                    .map(|(i, _)| i)
                    .collect();
                match editable.as_slice() {
                    [i] => {
                        let name = pkgs[*i].get("name").and_then(toml::Value::as_str);
                        if name.map(normalise).as_deref() != Some(wanted.as_str())
                            || package_version(pkgs[*i]) != Some(old)
                        {
                            return Err(refuse);
                        }
                        vec![*i]
                    }
                    _ => return Err(refuse),
                }
            } else {
                let picked: Vec<usize> = pkgs
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| !p.contains_key("source") && package_version(p) == Some(old))
                    .map(|(i, _)| i)
                    .collect();
                if picked.is_empty() {
                    return Err(refuse);
                }
                for i in &picked {
                    let name = pkgs[*i].get("name").and_then(toml::Value::as_str);
                    let name = name.ok_or(refuse)?;
                    let same = pkgs
                        .iter()
                        .filter(|p| p.get("name").and_then(toml::Value::as_str) == Some(name))
                        .count();
                    if same != 1 {
                        return Err(refuse);
                    }
                }
                picked
            };
            let mut spans = Vec::new();
            for i in &idx {
                spans.push(blocks[*i].ok_or(refuse)?);
            }
            spans.sort_unstable();
            if !set_packages(&mut want, &idx, &new_text) {
                return Err(refuse);
            }
            (spans, Parsed::Toml(want))
        }
    };
    let (edited, changed) = apply(text, &spans, &new_text);
    if !want.equals(&edited) {
        return Err(refuse);
    }
    Ok(Edited {
        bytes: edited.into_bytes(),
        lines_changed: changed,
    })
}
