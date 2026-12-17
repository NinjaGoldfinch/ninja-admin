//! The version-file check (P3-02): a pure answer to "does the version file at
//! this commit say the version that is about to be tagged?". It has no route,
//! no read of GitHub, no clock, no disk access and no logging, and it makes, moves
//! and deletes no tag. P3-03 reads the file at the commit of the [`Allowed`],
//! at the moment of the release, and calls [`check`] before it signs a tag.
//!
//! Each service names one file in its `release` table:
//! `version_file = { path = "Cargo.toml", kind = "cargo" }`. The default, when
//! the key is absent, is `Cargo.toml` and `cargo`. There is no "none": a wrong
//! default refuses the release (`version_file_missing`) instead of skipping the
//! check.
//!
//! # How a version is read
//!
//! - `cargo`: the file is TOML. Let W be `version` under `[workspace.package]`
//!   and P be `version` under `[package]`. If W is there it must be a
//!   non-empty string (else `version_file_no_version`, with no fall-through to
//!   P). If W and P are both strings and differ, the answer is
//!   `version_file_ambiguous`: the services' workflows do not all read the same
//!   line. Otherwise the version is W, else P. `version.workspace = true` is a
//!   table, so it resolves only through W.
//! - `npm`: the file is JSON, an object, and the top-level `version` must be a
//!   non-empty string.
//! - `pyproject`: the file is TOML. The top-level `[project]` table must be a
//!   table. If it has `dynamic`, that must be an array of strings without
//!   `version`, else `version_file_no_version`. Then its `version` must be a
//!   non-empty string. No other table is read.
//!
//! The version is returned exactly as written, never trimmed. No refusal holds
//! text from the file or from the parser.
//!
//! # How it is compared
//!
//! The tag must be the pattern's prefix followed by the file's version, byte
//! for byte, as the services' workflows compare (`v` and the version of
//! `Cargo.toml`, or the tag after `refs/tags/v` against package.json's
//! `version`, or the `[project]` `version` of `pyproject.toml`). [`check`] takes
//! the [`Allowed`], whose tag is the prefix and `MAJOR.MINOR.PATCH` in plain
//! decimal, so it compares the file's version with that text and needs no
//! pattern. [`matches`] takes a pattern and a tag for a
//! preview where there is no [`Allowed`] yet.
//!
//! # Refusals
//!
//! In order: `version_file_missing`, `version_file_too_large`,
//! `version_file_not_utf8`, `version_file_unparseable`,
//! `version_file_no_version`, `version_file_ambiguous`, `version_mismatch`.

use serde::{Deserialize, Deserializer, Serialize};

use crate::release_rules::{Allowed, TagPattern};
use crate::sources::github::{FILE_MAX, FileAt, is_repo_path};

/// The file named when a service gives none.
pub const DEFAULT_PATH: &str = "Cargo.toml";

/// How a version file is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionKind {
    /// TOML, `[workspace.package]` or `[package]`.
    Cargo,
    /// JSON, the top-level `version`.
    Npm,
    /// TOML, the `version` of the top-level `[project]` table.
    Pyproject,
}

impl<'de> Deserialize<'de> for VersionKind {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // The text of the value is not kept: the error never holds it.
        match String::deserialize(d)?.as_str() {
            "cargo" => Ok(Self::Cargo),
            "npm" => Ok(Self::Npm),
            "pyproject" => Ok(Self::Pyproject),
            _ => Err(serde::de::Error::custom(
                "release.version_file.kind must be cargo, npm or pyproject",
            )),
        }
    }
}

/// A relative path in the repository that passed
/// [`is_repo_path`](crate::sources::github::is_repo_path).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionFilePath(String);

impl VersionFilePath {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for VersionFilePath {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        if is_repo_path(&text) {
            Ok(Self(text))
        } else {
            Err(serde::de::Error::custom(
                "release.version_file.path must be a relative path of up to 200 letters, \
                 digits, ., _, - and / (no leading /, no empty part, no ..)",
            ))
        }
    }
}

/// The one file that holds a service's version, and how to read it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionFile {
    pub path: VersionFilePath,
    pub kind: VersionKind,
}

impl Default for VersionFile {
    fn default() -> Self {
        Self {
            path: VersionFilePath(DEFAULT_PATH.into()),
            kind: VersionKind::Cargo,
        }
    }
}

/// Why the version-file check refused. It holds no data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum FileRefusal {
    #[serde(rename = "version_file_missing")]
    Missing,
    #[serde(rename = "version_file_too_large")]
    TooLarge,
    #[serde(rename = "version_file_not_utf8")]
    NotUtf8,
    #[serde(rename = "version_file_unparseable")]
    Unparseable,
    #[serde(rename = "version_file_no_version")]
    NoVersion,
    #[serde(rename = "version_file_ambiguous")]
    Ambiguous,
    #[serde(rename = "version_mismatch")]
    Mismatch,
}

impl FileRefusal {
    pub const ALL: [FileRefusal; 7] = [
        FileRefusal::Missing,
        FileRefusal::TooLarge,
        FileRefusal::NotUtf8,
        FileRefusal::Unparseable,
        FileRefusal::NoVersion,
        FileRefusal::Ambiguous,
        FileRefusal::Mismatch,
    ];

    /// The fixed name, equal to the text `Serialize` gives.
    pub fn name(self) -> &'static str {
        match self {
            FileRefusal::Missing => "version_file_missing",
            FileRefusal::TooLarge => "version_file_too_large",
            FileRefusal::NotUtf8 => "version_file_not_utf8",
            FileRefusal::Unparseable => "version_file_unparseable",
            FileRefusal::NoVersion => "version_file_no_version",
            FileRefusal::Ambiguous => "version_file_ambiguous",
            FileRefusal::Mismatch => "version_mismatch",
        }
    }

    /// Fixed text. It holds no version, tag or path.
    pub fn meaning(self) -> &'static str {
        match self {
            FileRefusal::Missing => "the version file, the commit or the repository was not found",
            FileRefusal::TooLarge => "the version file is too large to read",
            FileRefusal::NotUtf8 => "the version file is not UTF-8 text",
            FileRefusal::Unparseable => "the version file could not be parsed",
            FileRefusal::NoVersion => "the version file has no usable version",
            FileRefusal::Ambiguous => {
                "the version file holds two different versions, so it is not clear which one counts"
            }
            FileRefusal::Mismatch => "the tag does not match the version in the version file",
        }
    }
}

fn text_of(value: Option<&toml::Value>) -> Option<&str> {
    value
        .and_then(toml::Value::as_str)
        .filter(|v| !v.is_empty())
}

fn section<'a>(table: &'a toml::Table, names: &[&str]) -> Option<&'a toml::Table> {
    let mut current = table;
    for name in names {
        current = current.get(*name)?.as_table()?;
    }
    Some(current)
}

/// The version a file's bytes hold, read as `kind` says. Over [`FILE_MAX`]
/// bytes is `TooLarge`, so the function is total.
pub fn read_version(kind: VersionKind, bytes: &[u8]) -> Result<String, FileRefusal> {
    if bytes.len() > FILE_MAX {
        return Err(FileRefusal::TooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| FileRefusal::NotUtf8)?;
    match kind {
        VersionKind::Cargo => {
            let table: toml::Table = toml::from_str(text).map_err(|_| FileRefusal::Unparseable)?;
            let workspace =
                section(&table, &["workspace", "package"]).and_then(|t| t.get("version"));
            let package = section(&table, &["package"]).and_then(|t| t.get("version"));
            if workspace.is_some() {
                let w = text_of(workspace).ok_or(FileRefusal::NoVersion)?;
                if let Some(p) = package.and_then(toml::Value::as_str)
                    && p != w
                {
                    return Err(FileRefusal::Ambiguous);
                }
                return Ok(w.to_string());
            }
            text_of(package)
                .map(str::to_string)
                .ok_or(FileRefusal::NoVersion)
        }
        VersionKind::Npm => {
            let value: serde_json::Value =
                serde_json::from_str(text).map_err(|_| FileRefusal::Unparseable)?;
            let object = value.as_object().ok_or(FileRefusal::Unparseable)?;
            object
                .get("version")
                .and_then(serde_json::Value::as_str)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
                .ok_or(FileRefusal::NoVersion)
        }
        VersionKind::Pyproject => {
            let table: toml::Table = toml::from_str(text).map_err(|_| FileRefusal::Unparseable)?;
            let project = section(&table, &["project"]).ok_or(FileRefusal::NoVersion)?;
            if let Some(dynamic) = project.get("dynamic") {
                let names = dynamic.as_array().ok_or(FileRefusal::NoVersion)?;
                for name in names {
                    match name.as_str() {
                        Some("version") | None => return Err(FileRefusal::NoVersion),
                        Some(_) => {}
                    }
                }
            }
            text_of(project.get("version"))
                .map(str::to_string)
                .ok_or(FileRefusal::NoVersion)
        }
    }
}

/// The version of a read: a missing file or one too large to read is a
/// refusal, and a found file goes to [`read_version`].
pub fn version_of(kind: VersionKind, file: &FileAt) -> Result<String, FileRefusal> {
    match file {
        FileAt::Missing => Err(FileRefusal::Missing),
        FileAt::TooLarge => Err(FileRefusal::TooLarge),
        FileAt::Found(bytes) => read_version(kind, bytes),
    }
}

/// Whether `tag` is exactly the pattern's prefix followed by `file_version`,
/// byte for byte. It is for a preview, where there may be no [`Allowed`] yet.
pub fn matches(pattern: &TagPattern, tag: &str, file_version: &str) -> bool {
    tag.strip_prefix(pattern.prefix()) == Some(file_version)
}

/// Proof that the release rules and the version-file check both passed.
///
/// It can be made only by [`check`]: no public constructor, no `Default`, no
/// `Deserialize` and no `From`. P3-03's signing code takes a `&Matched`. It
/// does not prove where the file was read: the caller must read the file at
/// [`commit()`](Self::commit), the commit of the [`Allowed`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Matched {
    tag: String,
    commit: String,
    file_version: String,
}

impl Matched {
    /// The tag name to create, copied from the [`Allowed`].
    pub fn tag(&self) -> &str {
        &self.tag
    }

    /// The commit to tag, copied from the [`Allowed`].
    pub fn commit(&self) -> &str {
        &self.commit
    }

    /// The version the file held.
    pub fn file_version(&self) -> &str {
        &self.file_version
    }
}

/// `Ok` only when `file_version` is `MAJOR.MINOR.PATCH` of the [`Allowed`]
/// written in plain decimal. The [`Allowed`]'s tag is the pattern's prefix and
/// that text, so this is the workflows' comparison. Anything else is
/// [`FileRefusal::Mismatch`].
pub fn check(allowed: &Allowed, file_version: &str) -> Result<Matched, FileRefusal> {
    let v = allowed.version();
    if file_version != format!("{}.{}.{}", v.major, v.minor, v.patch) {
        return Err(FileRefusal::Mismatch);
    }
    Ok(Matched {
        tag: allowed.tag().to_string(),
        commit: allowed.commit().to_string(),
        file_version: file_version.to_string(),
    })
}
