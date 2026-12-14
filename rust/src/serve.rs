//! owned by HIVE-041: `hive serve`, v1's config and startup port.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use regex::Regex;
use serde::de::{Deserializer, MapAccess, Visitor};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::cli;
use crate::config;
use crate::domain::{DomainError, Project};
use crate::storage::{ContextRepo, Git};
use crate::workflow;

const KEY_FORMAT: &str = "uppercase letters/digits starting with a letter, e.g. HIVE";

#[cfg_attr(not(test), allow(dead_code))] // HIVE-041 handler
pub struct Developer {
    pub name: String,
    pub email: String,
}

/// sha256 of the token; the raw token is dropped.
#[cfg_attr(not(test), allow(dead_code))] // HIVE-041 handler
pub struct Developers(Vec<([u8; 32], Developer)>);

#[cfg_attr(not(test), allow(dead_code))] // HIVE-041 handler
pub struct Config {
    pub context_dir: PathBuf,
    pub developers: Developers,
    pub ticket_key: String,
    pub port: u16,
}

pub fn run() -> ExitCode {
    let env = std::env::var_os;
    let config = match load_config(env("HIVE_CONTEXT_DIR"), env("HIVE_TOKENS"), env("PORT")) {
        Ok(config) => config,
        Err(problems) => {
            let lines: Vec<String> = problems.iter().map(|line| format!("- {line}")).collect();
            return fail(&format!("Invalid Hive config:\n{}", lines.join("\n")));
        }
    };
    let git = Git {
        program: "git".into(),
        root: config.context_dir,
    };
    let repo = match ContextRepo::new(git) {
        Ok(repo) => repo,
        Err(error) => return fail(&DomainError::from(error).to_string()),
    };
    match repo.origin_reachable() {
        Ok(true) => {}
        Ok(false) => {
            return fail(
                "cannot reach the context repo's origin; check the remote URL and your SSH key",
            );
        }
        Err(error) => return fail(&DomainError::from(error).to_string()),
    }
    if let Err(error) = Project::locate(Path::new(".")) {
        return fail(&error.to_string());
    }
    fail("serve: not listening yet") // HIVE-041 Goal 3
}

fn fail(message: &str) -> ExitCode {
    eprintln!("{message}");
    ExitCode::FAILURE
}

/// Every problem at once, in v1's order. None of them echoes a token or the parse error.
fn load_config(
    dir: Option<OsString>,
    tokens: Option<OsString>,
    port: Option<OsString>,
) -> Result<Config, Vec<String>> {
    let mut problems = Vec::new();

    let mut key = None;
    let context_dir = match cli::context_dir(dir) {
        Ok(dir) => {
            key = ticket_key(&dir, &mut problems);
            Some(dir)
        }
        Err(problem) => {
            problems.push(problem.into());
            None
        }
    };

    let mut developers = Vec::new();
    match tokens.filter(|tokens| !tokens.is_empty()) {
        None => problems.push("HIVE_TOKENS: required".into()),
        Some(tokens) => match tokens.to_str().and_then(entries) {
            None => problems.push("HIVE_TOKENS: not valid JSON".into()),
            Some(entries) if entries.is_empty() => {
                problems.push("HIVE_TOKENS: must be a JSON object with at least one token".into())
            }
            Some(entries) => {
                for (i, (token, value)) in (1..).zip(entries) {
                    if token.encode_utf16().count() < 32 {
                        problems.push(format!(
                            "HIVE_TOKENS: token #{i} is shorter than 32 characters"
                        ));
                    }
                    let field = |name| value.get(name).and_then(Value::as_str);
                    match (field("name"), field("email")) {
                        (Some(name), Some(email)) if !name.is_empty() && email.contains('@') => {
                            let developer = Developer {
                                name: name.into(),
                                email: email.into(),
                            };
                            developers.push((Sha256::digest(token).into(), developer));
                        }
                        _ => problems
                            .push(format!("HIVE_TOKENS: entry #{i} needs a name and an email")),
                    }
                }
            }
        },
    }

    let port = port
        .as_deref()
        .and_then(|port| port.to_str())
        .filter(|port| port.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|port| port.parse::<u16>().ok())
        .filter(|port| *port > 0);
    if port.is_none() {
        problems.push("PORT: must be an integer 1-65535".into());
    }

    match (context_dir, key, port) {
        (Some(context_dir), Some(ticket_key), Some(port)) if problems.is_empty() => Ok(Config {
            context_dir,
            developers: Developers(developers),
            ticket_key,
            port,
        }),
        _ => Err(problems),
    }
}

/// JSON object entries in source order; a repeated key keeps its first position and its last
/// value (JS `JSON.parse`). `None` = not JSON; empty = not an object.
fn entries(json: &str) -> Option<Vec<(String, Value)>> {
    struct Ordered;
    impl<'de> Visitor<'de> for Ordered {
        type Value = Vec<(String, Value)>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut entries: Self::Value = Vec::new();
            while let Some((key, value)) = map.next_entry::<String, Value>()? {
                match entries.iter_mut().find(|(seen, _)| *seen == key) {
                    Some(entry) => entry.1 = value,
                    None => entries.push((key, value)),
                }
            }
            Ok(entries)
        }
    }

    // All of it first: this also refuses trailing text.
    if !serde_json::from_str::<Value>(json).ok()?.is_object() {
        return Some(Vec::new());
    }
    serde_json::Deserializer::from_str(json)
        .deserialize_map(Ordered)
        .ok()
}

/// v1 `readTicketKey` (src/config.ts). A symlinked `project.md` is refused.
fn ticket_key(dir: &Path, problems: &mut Vec<String>) -> Option<String> {
    let file = dir.join("project.md");
    let bytes = fs::symlink_metadata(&file)
        .ok()
        .filter(fs::Metadata::is_file)
        .and_then(|_| fs::read(&file).ok());
    let Some(bytes) = bytes else {
        problems.push(format!(
            "project.md: missing or not a regular file; it must set ticket_key ({KEY_FORMAT})"
        ));
        return None;
    };
    let text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
    let key = Regex::new(workflow::FRONT)
        .ok()
        .and_then(|front| front.captures(&text))
        .and_then(|front| {
            serde_saphyr::from_str_with_options::<Value>(&front[1], config::yaml_options()).ok()
        })
        .and_then(|yaml| yaml.get("ticket_key")?.as_str().map(String::from))
        .filter(|key| Regex::new(r"^[A-Z][A-Z0-9]*$").is_ok_and(|re| re.is_match(key)));
    if key.is_none() {
        problems.push(format!("project.md: ticket_key must be {KEY_FORMAT}"));
    }
    key
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;

    use sha2::{Digest, Sha256};

    use super::*;

    const TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const KEY_LINE: &str = "project.md: ticket_key must be uppercase letters/digits \
                            starting with a letter, e.g. HIVE";
    const FILE_LINE: &str = "project.md: missing or not a regular file; it must set ticket_key \
                             (uppercase letters/digits starting with a letter, e.g. HIVE)";
    const PORT_LINE: &str = "PORT: must be an integer 1-65535";
    const GOOD: &str = "---\nticket_key: \"HIVE\"\n---\n";

    fn context(project: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(".git")).unwrap();
        fs::write(dir.path().join("project.md"), project).unwrap();
        dir
    }

    fn good_tokens() -> String {
        format!(r#"{{"{TOKEN}":{{"name":"Ada","email":"ada@example.com"}}}}"#)
    }

    fn problems(dir: &Path, tokens: &str, port: &str) -> Vec<String> {
        load_config(Some(dir.into()), Some(tokens.into()), Some(port.into()))
            .err()
            .unwrap_or_default()
    }

    #[test]
    fn config_problems_match_v1() {
        let all = load_config(None, None, None).err().unwrap();
        assert_eq!(
            all,
            [
                "HIVE_CONTEXT_DIR: required",
                "HIVE_TOKENS: required",
                PORT_LINE
            ]
        );
    }

    #[test]
    fn token_rules() {
        let dir = context(GOOD);
        let check = |tokens: &str| problems(dir.path(), tokens, "4000");
        assert_eq!(
            check(r#"{"short":{"name":"Ada"}}"#),
            [
                "HIVE_TOKENS: token #1 is shorter than 32 characters",
                "HIVE_TOKENS: entry #1 needs a name and an email"
            ]
        );
        for tokens in ["[]", "{}", r#""x""#, "null", "7"] {
            assert_eq!(
                check(tokens),
                ["HIVE_TOKENS: must be a JSON object with at least one token"],
                "{tokens}"
            );
        }
        assert_eq!(check("{bad"), ["HIVE_TOKENS: not valid JSON"]);
        assert_eq!(check(""), ["HIVE_TOKENS: required"]);

        let config = load_config(
            Some(dir.path().into()),
            Some(good_tokens().into()),
            Some("4000".into()),
        )
        .ok()
        .unwrap();
        assert_eq!(config.developers.0.len(), 1);
        let (hash, developer) = &config.developers.0[0];
        assert_eq!(hash[..], Sha256::digest(TOKEN)[..]);
        assert_eq!(developer.name, "Ada");
        assert_eq!(developer.email, "ada@example.com");
        assert_eq!((config.port, config.ticket_key.as_str()), (4000, "HIVE"));
        assert_eq!(config.context_dir, dir.path().canonicalize().unwrap());
    }

    #[test]
    fn port_rules() {
        let dir = context(GOOD);
        let tokens = good_tokens();
        for port in ["0", "65536", "1a", " 80", "", "+80", "99999999999"] {
            assert_eq!(problems(dir.path(), &tokens, port), [PORT_LINE], "{port:?}");
        }
        for port in ["0123", "1", "65535"] {
            assert!(problems(dir.path(), &tokens, port).is_empty(), "{port}");
        }
    }

    #[test]
    fn ticket_key_rules() {
        let check = |dir: &Path| problems(dir, &good_tokens(), "4000");
        for text in [
            "---\nticket_key: TRUE\n---\n",
            "---\nverify: []\n---\n",
            "---\nticket_key: \"hive\"\n---\n",
            "---\nticket_key: [\n---\n",
            "no front matter\n",
        ] {
            assert_eq!(check(context(text).path()), [KEY_LINE], "{text:?}");
        }
        for text in [
            GOOD,
            "---\r\nticket_key: HIVE\r\n---\r\nbody\r\n",
            "---\nticket_key: HIVE\n---",
        ] {
            assert!(check(context(text).path()).is_empty(), "{text:?}");
        }

        let dir = context("");
        let file = dir.path().join("project.md");
        fs::remove_file(&file).unwrap();
        assert_eq!(check(dir.path()), [FILE_LINE]);
        fs::write(dir.path().join("real.md"), GOOD).unwrap();
        symlink("real.md", &file).unwrap();
        assert_eq!(check(dir.path()), [FILE_LINE]);
    }

    #[test]
    fn token_order_is_source_order() {
        let dir = context(GOOD);
        let tokens = format!(r#"{{"zz":1,"{TOKEN}":2}}"#);
        assert_eq!(
            problems(dir.path(), &tokens, "4000"),
            [
                "HIVE_TOKENS: token #1 is shorter than 32 characters",
                "HIVE_TOKENS: entry #1 needs a name and an email",
                "HIVE_TOKENS: entry #2 needs a name and an email"
            ]
        );
        assert_eq!(
            entries(r#"{"z":1,"a":2,"z":3}"#).unwrap(),
            [("z".into(), Value::from(3)), ("a".into(), Value::from(2))]
        );
    }
}
