//! owned by HIVE-025

use std::fs::{File, Metadata};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::security;

pub const SUPPORTED_SCHEMA: u32 = 2;
const MAX_BYTES: u64 = 64 * 1024;

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema_version: u32,
    pub project_id: String,
    pub project_key: String,
    pub context: Context,
    pub runtime: Runtime,
    pub workflow: Workflow,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Context {
    pub remote: String,
    pub branch: String,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Runtime {
    pub minimum_version: String,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Workflow {
    pub profile: Profile,
    pub policy_ref: String,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    Standard,
}

#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    #[error("{}: cannot read: {source}", file.display())]
    Io {
        file: PathBuf,
        source: std::io::Error,
    },
    #[error("{}: {}{message}", file.display(), field.as_deref().map(|f| format!("{f}: ")).unwrap_or_default())]
    Invalid {
        file: PathBuf,
        field: Option<String>,
        message: String,
    },
    #[error("{}: schema_version {found} is not supported (supported: 2)", file.display())]
    UnsupportedSchema { file: PathBuf, found: u32 },
    #[error("{}: runtime.minimum_version {required} is newer than this hive ({running})", file.display())]
    RuntimeTooOld {
        file: PathBuf,
        required: String,
        running: String,
    },
}

impl ManifestError {
    /// Same error with `file` relative to `root` (fallback: file name): MCP clients see it.
    pub fn strip_root(mut self, root: &Path) -> Self {
        let (Self::Io { file, .. }
        | Self::Invalid { file, .. }
        | Self::UnsupportedSchema { file, .. }
        | Self::RuntimeTooOld { file, .. }) = &mut self;
        *file = match file.strip_prefix(root) {
            Ok(rel) => rel.to_path_buf(),
            Err(_) => file.file_name().map(PathBuf::from).unwrap_or_default(),
        };
        self
    }
}

pub fn yaml_options() -> serde_saphyr::Options {
    serde_saphyr::options! { strict_booleans: true, no_schema: true }
}

fn running_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub fn parse(file: &Path, text: &str) -> Result<Manifest, ManifestError> {
    #[derive(Deserialize)]
    struct Probe {
        schema_version: Option<u32>,
    }

    let invalid = |field: &str, message: &str| ManifestError::Invalid {
        file: file.to_path_buf(),
        field: Some(field.to_owned()),
        message: message.to_owned(),
    };

    match typed::<Probe>(file, text)?.schema_version {
        None => return Err(invalid("schema_version", "missing field")),
        Some(SUPPORTED_SCHEMA) => {}
        Some(found) => {
            return Err(ManifestError::UnsupportedSchema {
                file: file.to_path_buf(),
                found,
            });
        }
    }

    let manifest: Manifest = typed(file, text)?;

    if !is_project_key(&manifest.project_key) {
        return Err(invalid("project_key", "must match ^[A-Z][A-Z0-9]*$"));
    }
    if !is_uuid(&manifest.project_id) {
        return Err(invalid("project_id", "must be a lowercase hyphenated UUID"));
    }
    if !is_ssh_remote(&manifest.context.remote) {
        return Err(invalid(
            "context.remote",
            "must be an SSH URL like git@github.com:owner/repo.git",
        ));
    }
    if !is_branch(&manifest.context.branch) {
        return Err(invalid("context.branch", "is not a safe branch name"));
    }
    if !is_policy_ref(&manifest.workflow.policy_ref) {
        return Err(invalid(
            "workflow.policy_ref",
            "must be a relative path without '.', '..' or '.git' segments",
        ));
    }

    let required = &manifest.runtime.minimum_version;
    let Some(wanted) = version(required) else {
        return Err(invalid("runtime.minimum_version", "must be N.N.N"));
    };
    // The crate version is always N.N.N; None would sort first and refuse everything.
    if Some(wanted) > version(running_version()) {
        return Err(ManifestError::RuntimeTooOld {
            file: file.to_path_buf(),
            required: required.clone(),
            running: running_version().to_owned(),
        });
    }
    Ok(manifest)
}

/// Opens `path` and refuses a handle that is not the file `checked` described.
fn open_checked(path: &Path, checked: &Metadata) -> Result<File, ManifestError> {
    let io = |source| ManifestError::Io {
        file: path.to_path_buf(),
        source,
    };
    let file = File::open(path).map_err(io)?;
    let opened = file.metadata().map_err(io)?;
    // ponytail: unix only; Windows has no stable file identity in std.
    #[cfg(unix)]
    let same = {
        use std::os::unix::fs::MetadataExt;
        (checked.dev(), checked.ino()) == (opened.dev(), opened.ino())
    };
    #[cfg(not(unix))]
    let same = checked.is_file() && opened.is_file();
    if same {
        Ok(file)
    } else {
        Err(ManifestError::Invalid {
            file: path.to_path_buf(),
            field: None,
            message: "changed while opening".to_owned(),
        })
    }
}

pub fn load(path: &Path) -> Result<Manifest, ManifestError> {
    let io = |source| ManifestError::Io {
        file: path.to_path_buf(),
        source,
    };
    let invalid = |message: &str| ManifestError::Invalid {
        file: path.to_path_buf(),
        field: None,
        message: message.to_owned(),
    };

    let meta = std::fs::symlink_metadata(path);
    // Before `meta?`, so a dangling parent is reported as the symlink it is.
    if path.parent().is_some_and(Path::is_symlink) {
        return Err(invalid("parent directory is a symlink"));
    }
    let meta = meta.map_err(io)?;
    if !meta.is_file() {
        return Err(invalid("not a regular file"));
    }
    if meta.len() > MAX_BYTES {
        return Err(invalid("larger than 64 KiB"));
    }
    // The file can grow after the check, so the read is capped too.
    let mut text = String::new();
    open_checked(path, &meta)?
        .take(MAX_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(io)?;
    if text.len() as u64 > MAX_BYTES {
        return Err(invalid("larger than 64 KiB"));
    }
    parse(path, &text)
}

/// Typed YAML parse whose error names the dotted field path.
fn typed<T: DeserializeOwned>(file: &Path, text: &str) -> Result<T, ManifestError> {
    let mut path = None;
    serde_saphyr::with_deserializer_from_str_with_options(text, yaml_options(), |de| {
        serde_path_to_error::deserialize(de).map_err(|e| {
            path = Some(e.path().to_string());
            e.into_inner()
        })
    })
    .map_err(|e| {
        let syntax = matches!(
            e.without_snippet(),
            serde_saphyr::Error::ExternalMessage { .. }
        );
        let field = path.filter(|p| !syntax && p != ".");
        let mut message = e.to_string();
        if let Some(keys) = field.as_deref().and_then(section_keys)
            && message.contains("expected mapping")
        {
            message = format!("expected a mapping with keys: {keys} ({message})");
        }
        ManifestError::Invalid {
            file: file.to_path_buf(),
            field,
            message,
        }
    })
}

fn section_keys(section: &str) -> Option<&'static str> {
    match section {
        "context" => Some("remote, branch"),
        "runtime" => Some("minimum_version"),
        "workflow" => Some("profile, policy_ref"),
        _ => None,
    }
}

fn is_project_key(key: &str) -> bool {
    key.starts_with(|c: char| c.is_ascii_uppercase())
        && key
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

pub(crate) fn is_uuid(id: &str) -> bool {
    id.split('-').map(str::len).eq([8, 4, 4, 4, 12])
        && id.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f' | '-'))
}

/// The v1 SSH rules (src/install.ts `parseSshUrl`).
fn is_ssh_remote(url: &str) -> bool {
    let host_ok = |h: &str| {
        !h.is_empty()
            && h.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    };
    let part_ok = |p: &str| {
        !matches!(p, "" | "." | "..")
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    };
    let path = if let Some(rest) = url.strip_prefix("git@") {
        rest.split_once(':')
            .filter(|(host, _)| host_ok(host))
            .map(|(_, path)| path)
    } else {
        url.strip_prefix("ssh://git@")
            .and_then(|rest| rest.split_once('/'))
            .filter(|(authority, _)| match authority.split_once(':') {
                Some((host, port)) => {
                    host_ok(host) && !port.is_empty() && port.chars().all(|c| c.is_ascii_digit())
                }
                None => host_ok(authority),
            })
            .map(|(_, path)| path)
    };
    path.and_then(|p| p.split_once('/'))
        .is_some_and(|(owner, repo)| {
            part_ok(owner) && part_ok(repo.strip_suffix(".git").unwrap_or(repo))
        })
}

/// `git check-ref-format --branch` rules, plus no bare `@` and no Unicode whitespace.
fn is_branch(branch: &str) -> bool {
    !matches!(branch, "@" | "HEAD")
        && !branch.starts_with('-')
        && !branch.ends_with('.')
        && !branch.contains("..")
        && !branch.contains("@{")
        // Empty parts also cover an empty name, a leading or trailing '/' and "//".
        && branch
            .split('/')
            .all(|p| !p.is_empty() && !p.starts_with('.') && !p.ends_with(".lock"))
        && !branch
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "~^:?*[\\".contains(c))
}

fn is_policy_ref(path: &str) -> bool {
    !path.contains('\\')
        && path
            .split('/')
            .all(|s| !matches!(s, "" | "." | "..") && !security::is_git_alias(s))
}

fn version(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.split('.').map(|p| {
        p.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| p.parse::<u64>().ok())
            .flatten()
    });
    let parsed = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Deserialize)]
    struct Settings {
        base_branch: String,
        verify: Vec<String>,
        commit_format: String,
        tracker: String,
        github_repo: String,
    }

    #[derive(Debug, Deserialize)]
    struct TicketKey {
        ticket_key: String,
    }

    fn key(yaml: &str) -> Result<TicketKey, serde_saphyr::Error> {
        serde_saphyr::from_str_with_options(yaml, yaml_options())
    }

    #[test]
    fn yaml_matches_v1() {
        // Front matter split as in v1 src/config.ts.
        let seed = include_str!("../legacy/seed/project.md").replace("\r\n", "\n");
        let front = seed
            .strip_prefix("---\n")
            .and_then(|rest| rest.split_once("\n---\n"))
            .expect("seed front matter")
            .0;
        let s: Settings = serde_saphyr::from_str_with_options(front, yaml_options()).unwrap();
        assert_eq!(s.base_branch, "main");
        assert!(s.verify.is_empty());
        assert_eq!(s.commit_format, "{KEY}-###: {desc}");
        assert_eq!(s.tracker, "hive");
        assert_eq!(s.github_repo, "");

        // SEED-QUOTEDKEY-001
        assert_eq!(key("ticket_key: \"TRUE\"").unwrap().ticket_key, "TRUE");
        for bad in ["TRUE", "NULL", "123"] {
            assert!(key(&format!("ticket_key: {bad}")).is_err(), "{bad}");
        }
    }

    // Spec example with a real UUID.
    const VALID: &str = "\
schema_version: 2
project_id: 8caa9d62-963a-4d9b-8f13-16b7f10c7b80
project_key: APP
context:
  remote: git@github.com:example/app-context.git
  branch: main
runtime:
  minimum_version: 2.0.0
workflow:
  profile: standard
  policy_ref: policy/PROJECT.md
";
    const FILE: &str = ".hive/project.yaml";

    fn load_text(text: &str) -> Result<Manifest, ManifestError> {
        parse(Path::new(FILE), text)
    }

    fn with(from: &str, to: &str) -> Result<Manifest, ManifestError> {
        assert!(VALID.contains(from), "{from}");
        load_text(&VALID.replacen(from, to, 1))
    }

    fn message(result: Result<Manifest, ManifestError>) -> String {
        let text = result.expect_err("must fail").to_string();
        assert!(text.contains(FILE), "{text}");
        text
    }

    fn invalid_field(result: Result<Manifest, ManifestError>) -> Option<String> {
        match result.expect_err("must fail") {
            ManifestError::Invalid { field, .. } => field,
            other => panic!("not Invalid: {other}"),
        }
    }

    #[test]
    fn valid_manifest_loads_every_field() {
        let expected = Manifest {
            schema_version: 2,
            project_id: "8caa9d62-963a-4d9b-8f13-16b7f10c7b80".into(),
            project_key: "APP".into(),
            context: Context {
                remote: "git@github.com:example/app-context.git".into(),
                branch: "main".into(),
            },
            runtime: Runtime {
                minimum_version: "2.0.0".into(),
            },
            workflow: Workflow {
                profile: Profile::Standard,
                policy_ref: "policy/PROJECT.md".into(),
            },
        };
        assert_eq!(load_text(VALID).unwrap(), expected);
    }

    #[test]
    fn missing_field_names_field_and_parent() {
        for (field, parent) in [
            ("schema_version", ""),
            ("project_id", ""),
            ("project_key", ""),
            ("remote", "context"),
            ("branch", "context"),
            ("minimum_version", "runtime"),
            ("profile", "workflow"),
            ("policy_ref", "workflow"),
        ] {
            let text: String = VALID
                .lines()
                .filter(|l| !l.trim_start().starts_with(&format!("{field}:")))
                .map(|l| format!("{l}\n"))
                .collect();
            assert_ne!(text, VALID, "{field}");
            let error = message(load_text(&text));
            assert!(error.contains(field), "{field}: {error}");
            assert!(error.contains(parent), "{parent}: {error}");
        }
    }

    #[test]
    fn null_section_names_required_keys() {
        let error = message(with(
            "context:\n  remote: git@github.com:example/app-context.git\n  branch: main\n",
            "context:\n",
        ));
        assert!(
            error.contains("context: expected a mapping with keys: remote, branch"),
            "{error}"
        );
    }

    #[test]
    fn malformed_yaml_has_no_field() {
        for text in [
            VALID.replace("branch: main", "branch: [main"),
            VALID.replace("  branch: main", " branch: \"main"),
        ] {
            message(load_text(&text));
            assert_eq!(invalid_field(load_text(&text)), None);
        }
    }

    #[test]
    fn wrong_type_names_field() {
        for (from, to, field) in [
            (
                "schema_version: 2",
                "schema_version: \"two\"",
                "schema_version",
            ),
            ("project_key: APP", "project_key: TRUE", "project_key"),
            ("profile: standard", "profile: strict", "workflow.profile"),
        ] {
            message(with(from, to));
            assert_eq!(invalid_field(with(from, to)).as_deref(), Some(field));
        }
    }

    #[test]
    fn unknown_key_is_rejected() {
        for (from, to) in [
            ("project_key: APP", "project_key: APP\nextra: x"),
            ("  branch: main", "  branch: main\n  extra: x"),
        ] {
            let error = message(with(from, to));
            assert!(error.contains("extra"), "{error}");
        }
    }

    #[test]
    fn other_schema_version_is_unsupported() {
        // Wins over unknown keys from the newer schema.
        let result = with("schema_version: 2", "schema_version: 3\nfuture: x");
        assert!(matches!(
            result,
            Err(ManifestError::UnsupportedSchema { found: 3, .. })
        ));
        message(with("schema_version: 2", "schema_version: 3"));
    }

    #[test]
    fn newer_minimum_version_is_refused() {
        let result = with("minimum_version: 2.0.0", "minimum_version: 99.0.0");
        assert!(matches!(result, Err(ManifestError::RuntimeTooOld { .. })));
        let error = message(with("minimum_version: 2.0.0", "minimum_version: 99.0.0"));
        assert!(error.contains("99.0.0"), "{error}");
        assert!(with("minimum_version: 2.0.0", "minimum_version: 1.99.99").is_ok());
    }

    #[test]
    fn format_rules() {
        let id = "8caa9d62-963a-4d9b-8f13-16b7f10c7b80";
        let remote = "git@github.com:example/app-context.git";
        let cases: [(&str, &str, &[&str]); 6] = [
            ("project_key", "APP", &["app", "1APP", "AP-P", "''"]),
            (
                "project_id",
                id,
                &[
                    "8CAA9D62-963A-4D9B-8F13-16B7F10C7B80",
                    "8caa9d62963a4d9b8f1316b7f10c7b80",
                    "8caa9d62-963a-4d9b-8f13-16b7f10c7b8g",
                ],
            ),
            (
                "context.remote",
                remote,
                &[
                    "https://github.com/example/app.git",
                    "-oProxyCommand=x",
                    "git@github.com:example",
                    "git@github.com:a/b/c",
                    "git@github.com:../app",
                    "git@github.com:example/.git",
                    "git@:example/app",
                    "ssh://git@host:x/example/app",
                ],
            ),
            (
                "context.branch",
                "main",
                &[
                    "''",
                    "-x",
                    "/x",
                    "a..b",
                    "'a b'",
                    "\"a\\tb\"",
                    "\"a\\u0001b\"",
                    "a~1",
                    "a^",
                    "'a:b'",
                    "a?",
                    "a*",
                    "'a[b'",
                    "'a\\b'",
                    "main.lock",
                    "a/",
                    "a//b",
                    "'a@{1}'",
                    "'@'",
                    "a.",
                    ".a",
                    "a/.b",
                    "a.lock/b",
                    "HEAD",
                ],
            ),
            (
                "workflow.policy_ref",
                "policy/PROJECT.md",
                &[
                    "''",
                    "/etc/passwd",
                    "a//b",
                    "a/",
                    "./a",
                    "a/../b",
                    "'a\\b'",
                    ".git/config",
                    "a/.GIT/b",
                    "a/.git./b",
                    "'.GIT '",
                    "'.git . .'",
                    "git~1",
                    "a/GIT~12",
                    "a:b",
                    "'.git::$INDEX_ALLOCATION'",
                    "\"a\\0b\"",
                ],
            ),
            (
                "runtime.minimum_version",
                "2.0.0",
                &[
                    "'2.0'",
                    "2.0.0.0",
                    "2.0.0-alpha",
                    "+2.0.0",
                    "2..0",
                    "99999999999999999999.0.0",
                ],
            ),
        ];
        for (field, good, bads) in cases {
            let key = field.rsplit('.').next().unwrap();
            for bad in bads {
                let line = |value: &str| format!("{key}: {value}");
                let result = || with(&line(good), &line(bad));
                message(result());
                assert_eq!(invalid_field(result()).as_deref(), Some(field), "{bad}");
            }
        }
        assert!(with(remote, "ssh://git@host.example:22/owner/repo").is_ok());
        for good in ["main", "feature/x", "v1.0"] {
            assert!(
                with("branch: main", &format!("branch: {good}")).is_ok(),
                "{good}"
            );
        }
    }

    fn load_error(path: &Path) -> String {
        let text = load(path).expect_err("must fail").to_string();
        assert!(text.contains(path.to_str().unwrap()), "{text}");
        text
    }

    #[test]
    fn load_reads_a_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("project.yaml");
        std::fs::write(&path, VALID).unwrap();
        assert_eq!(load(&path).unwrap(), load_text(VALID).unwrap());
    }

    #[test]
    fn load_rejects_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        load_error(&dir.path().join("project.yaml"));
    }

    #[cfg(unix)]
    #[test]
    fn load_rejects_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.yaml");
        let link = dir.path().join("project.yaml");
        std::fs::write(&target, VALID).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let error = load_error(&link);
        assert!(error.contains("not a regular file"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn load_rejects_a_symlinked_parent() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("project.yaml"), VALID).unwrap();
        let hive = dir.path().join(".hive");
        std::os::unix::fs::symlink(&target, &hive).unwrap();
        let error = load_error(&hive.join("project.yaml"));
        assert!(error.contains("symlink"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_swap_between_check_and_open_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("project.yaml");
        let other = dir.path().join("other.yaml");
        std::fs::write(&path, VALID).unwrap();
        std::fs::write(&other, VALID).unwrap();
        let checked = path.symlink_metadata().unwrap();
        assert!(open_checked(&path, &checked).is_ok());
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&other, &path).unwrap();
        let error = open_checked(&path, &checked).expect_err("must fail");
        assert!(
            error.to_string().contains("changed while opening"),
            "{error}"
        );
    }

    #[test]
    fn load_rejects_over_64_kib() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("project.yaml");
        let padding = "#".repeat(64 * 1024);
        std::fs::write(&path, format!("{VALID}{padding}\n")).unwrap();
        let error = load_error(&path);
        assert!(error.contains("larger than 64 KiB"), "{error}");
    }
}
