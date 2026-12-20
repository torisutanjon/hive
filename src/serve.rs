//! `hive serve` (config, startup and HTTP front) and `hive mcp` (stdio).

use std::convert::Infallible;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use http_body_util::{BodyExt, Full, combinators::BoxBody};
use hyper::body::{Bytes, Incoming};
use hyper::header::{self, HeaderName, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use regex::Regex;
use rmcp::ServiceExt;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use serde::de::{Deserializer, MapAccess, Visitor};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;

use crate::cli;
use crate::config;
use crate::domain::{DomainError, Project};
use crate::mcp::{self, Developer, Handler, State};
use crate::storage::{self, ContextRepo, Git};
use crate::workflow;

const PULL_TTL: Duration = Duration::from_secs(30);

/// Time allowed to receive the request headers.
const HEADER_TIMEOUT: Duration = Duration::from_secs(60);

const KEY_FORMAT: &str = "uppercase letters/digits starting with a letter, e.g. HIVE";

/// sha256 of the token; the raw token is dropped.
pub struct Developers(Vec<([u8; 32], Developer)>);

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
    let project = match Project::locate(Path::new(".")) {
        Ok(project) => project,
        Err(error) => return fail(&error.to_string()),
    };
    let Ok(tools) = mcp::tools() else {
        return fail("internal error");
    };
    let handler = Handler {
        state: Arc::new(State {
            repo,
            project,
            ticket_key: config.ticket_key,
            last_pull: Mutex::new(None),
            state_dir: match cli::state_dir() {
                Ok(dir) => dir,
                Err(e) => return fail(&e),
            },
        }),
        tools: Arc::new(tools),
        developer: None,
    };
    let Ok(runtime) = tokio::runtime::Runtime::new() else {
        return fail("internal error");
    };
    runtime.block_on(async {
        let port = config.port;
        let Ok(listener) = TcpListener::bind(("127.0.0.1", port)).await else {
            return fail(&format!("cannot listen on 127.0.0.1:{port}"));
        };
        println!("hive listening on http://127.0.0.1:{port}");
        let developers = Arc::new(config.developers);
        listen(listener, handler, developers, HEADER_TIMEOUT).await
    })
}

/// `hive mcp`: the MCP handler over stdio. Stdout carries only JSON-RPC; every error goes to stderr.
pub fn stdio(app: &Path, context: &Path) -> ExitCode {
    let handler = match stdio_handler(app, context) {
        Ok(handler) => handler,
        Err(message) => return fail(&message),
    };
    let Ok(runtime) = tokio::runtime::Runtime::new() else {
        return fail("internal error");
    };
    runtime.block_on(async {
        let Ok(server) = handler.serve(rmcp::transport::stdio()).await else {
            return fail("cannot start the MCP session");
        };
        match server.waiting().await {
            Ok(_) => ExitCode::SUCCESS,
            Err(_) => fail("internal error"),
        }
    })
}

fn stdio_handler(app: &Path, context: &Path) -> Result<Handler, String> {
    let domain = |error: DomainError| error.to_string();
    let app_root = storage::app_toplevel(app)
        .map_err(|e| domain(e.into()))?
        .ok_or("not inside a git repository")?;
    let manifest = config::load(&app_root.join(".hive/project.yaml"))
        .map_err(|e| e.strip_root(&app_root).to_string())?;
    let git = Git {
        program: "git".into(),
        root: cli::context_dir(Some(context.into()))?,
    };
    let repo = ContextRepo::new(git).map_err(|e| domain(e.into()))?;
    let author = cli::author_in(&app_root)?;
    let developer = (!author.name.is_empty() && !author.email.is_empty()).then_some(Developer {
        name: author.name,
        email: author.email,
    });
    let state = State {
        repo,
        project: Project::locate(&app_root).map_err(domain)?,
        ticket_key: manifest.project_key,
        last_pull: Mutex::new(None),
        state_dir: cli::state_dir()?,
    };
    Ok(Handler {
        state: Arc::new(state),
        tools: Arc::new(mcp::tools().map_err(|_| "internal error")?),
        developer,
    })
}

static BEARER: &str = r"(?i)^Bearer\s+(\S+)$";

/// Every entry is compared, so timing does not say which token matched.
fn authenticate(header: Option<&HeaderValue>, developers: &Developers) -> Option<Developer> {
    let header = header?.to_str().ok()?;
    let token = Regex::new(BEARER).ok()?.captures(header)?.get(1)?;
    let hash: [u8; 32] = Sha256::digest(token.as_str()).into();
    let mut found = None;
    for (known, developer) in &developers.0 {
        if same(known, &hash) && found.is_none() {
            found = Some(developer.clone());
        }
    }
    found
}

fn same(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0, |diff, (a, b)| diff | (a ^ b)) == 0
}

type Mcp = StreamableHttpService<Handler, LocalSessionManager>;
type Reply = Response<BoxBody<Bytes, Infallible>>;

async fn listen(
    listener: TcpListener,
    handler: Handler,
    developers: Arc<Developers>,
    header_timeout: Duration,
) -> ExitCode {
    let state = handler.state.clone();
    let mcp = StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true),
    );
    loop {
        // ponytail: failed accepts (out of fds) retry after a 100 ms back-off; connections are still not capped
        let Ok((stream, _)) = listener.accept().await else {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            continue;
        };
        let (mcp, developers, state) = (mcp.clone(), developers.clone(), state.clone());
        tokio::spawn(async move {
            let service =
                service_fn(move |req| front(req, mcp.clone(), developers.clone(), state.clone()));
            // A broken connection is the client's problem.
            let _ = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(header_timeout)
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}

/// Check order: Origin, auth, route, method.
async fn front(
    mut req: Request<Incoming>,
    mcp: Mcp,
    developers: Arc<Developers>,
    state: Arc<State>,
) -> Result<Reply, Infallible> {
    if req.headers().contains_key(header::ORIGIN) {
        return Ok(reply(
            StatusCode::FORBIDDEN,
            None,
            r#"{"error":"forbidden"}"#,
        ));
    }
    let Some(developer) = authenticate(req.headers().get(header::AUTHORIZATION), &developers)
    else {
        return Ok(reply(
            StatusCode::UNAUTHORIZED,
            Some((header::WWW_AUTHENTICATE, "Bearer")),
            r#"{"error":"unauthorized"}"#,
        ));
    };
    if req.uri().path() != "/mcp" {
        return Ok(reply(
            StatusCode::NOT_FOUND,
            None,
            r#"{"error":"not found"}"#,
        ));
    }
    if req.method() != Method::POST {
        return Ok(reply(
            StatusCode::METHOD_NOT_ALLOWED,
            Some((header::ALLOW, "POST")),
            r#"{"error":"method not allowed"}"#,
        ));
    }
    // A failed refresh serves what is on disk.
    let _ = tokio::task::spawn_blocking(move || refresh(&state)).await;
    req.extensions_mut().insert(developer);
    Ok(mcp.handle(req).await)
}

fn due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|last| now.duration_since(last) >= PULL_TTL)
}

/// Pulls at most once per TTL. Concurrent requests wait for the pull in progress.
pub(crate) fn refresh(state: &State) {
    let mut last = state
        .last_pull
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let now = Instant::now();
    if !due(*last, now) {
        return;
    }
    *last = Some(now); // also on failure
    if let Err(error) = state.repo.refresh() {
        eprintln!("hive: pull failed: {error}");
    }
}

fn reply(
    status: StatusCode,
    header: Option<(HeaderName, &'static str)>,
    body: &'static str,
) -> Reply {
    let mut response = Response::new(Full::new(Bytes::from(body)).boxed());
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if let Some((name, value)) = header {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

fn fail(message: &str) -> ExitCode {
    eprintln!("{message}");
    ExitCode::FAILURE
}

/// Every problem at once, in a fixed order. None of them echoes a token or the parse error.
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

/// `ticket_key` from `project.md`. A symlinked `project.md` is refused.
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
    use std::io::{Read, Write};
    use std::os::unix::fs::symlink;

    use sha2::{Digest, Sha256};

    use super::*;

    const TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const KEY_LINE: &str = "project.md: ticket_key must be uppercase letters/digits \
                            starting with a letter, e.g. HIVE";
    const FILE_LINE: &str = "project.md: missing or not a regular file; it must set ticket_key \
                             (uppercase letters/digits starting with a letter, e.g. HIVE)";
    const PORT_LINE: &str = "PORT: must be an integer 1-65535";
    const AGENTS: &str = "# Agents entry\n";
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

    #[test]
    fn authenticate_rules() {
        let developer = |name: &str| Developer {
            name: name.into(),
            email: format!("{name}@example.com"),
        };
        let other = "b".repeat(32);
        let developers = Developers(vec![
            (Sha256::digest(TOKEN).into(), developer("ada")),
            (Sha256::digest(&other).into(), developer("bob")),
        ]);
        let name = |header: &[u8]| {
            let header = HeaderValue::from_bytes(header).unwrap();
            authenticate(Some(&header), &developers).map(|d| d.name)
        };
        for header in [
            format!("Bearer {TOKEN}"),
            format!("bearer {TOKEN}"),
            format!("BEARER    {TOKEN}"),
        ] {
            assert_eq!(name(header.as_bytes()).as_deref(), Some("ada"), "{header}");
        }
        assert_eq!(
            name(format!("Bearer {other}").as_bytes()).as_deref(),
            Some("bob")
        );
        for header in [
            "Bearer a b".into(),
            format!("Bearer {TOKEN} x"),
            format!("Basic {TOKEN}"),
            format!("Bearer{TOKEN}"),
            String::new(),
            format!("Bearer {}", "c".repeat(32)),
            "Bearer \u{e9}".into(),
        ] {
            assert!(name(header.as_bytes()).is_none(), "{header}");
        }
        assert!(authenticate(None, &developers).is_none());
    }

    #[test]
    fn same_compares_all_bytes() {
        let a = [7; 32];
        assert!(same(&a, &a));
        for i in [0, 31] {
            let mut b = a;
            b[i] ^= 1;
            assert!(!same(&a, &b), "{i}");
        }
    }

    #[test]
    fn pull_is_due_after_ttl() {
        let last = Instant::now();
        let at = |secs| due(Some(last), last + Duration::from_secs(secs));
        assert!(due(None, last));
        assert!(!at(0));
        assert!(!at(29));
        assert!(at(30));
    }

    /// What `listen` needs over an empty context. The listener stays bound: a port probed and
    /// released can still be held by a child another test is spawning.
    fn server() -> (
        tempfile::TempDir,
        tempfile::TempDir,
        Handler,
        Developers,
        std::net::TcpListener,
    ) {
        let dir = context(GOOD);
        let app = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(app.path())
                .output()
                .unwrap()
        };
        assert!(git(&["init", "-q"]).status.success());
        fs::create_dir(app.path().join(".hive")).unwrap();
        fs::write(
            app.path().join(".hive/project.yaml"),
            include_str!("../tests/fixtures/icm/walk.project.yaml"),
        )
        .unwrap();
        fs::write(dir.path().join("AGENTS.md"), AGENTS).unwrap();
        let state = State {
            repo: ContextRepo::new(Git {
                program: "git".into(),
                root: dir.path().into(),
            })
            .unwrap(),
            project: Project::locate(app.path()).unwrap(),
            ticket_key: "HIVE".into(),
            last_pull: Mutex::new(None),
            state_dir: app.path().join("state"),
        };
        let handler = Handler {
            state: Arc::new(state),
            tools: Arc::new(mcp::tools().unwrap()),
            developer: None,
        };
        let developers = Developers(vec![(
            Sha256::digest(TOKEN).into(),
            Developer {
                name: "Ada".into(),
                email: "ada@example.com".into(),
            },
        )]);
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        (dir, app, handler, developers, listener)
    }

    /// The fixture's `.git` is an empty dir; a write needs a real, committed repo. Its own
    /// identity differs from every developer's.
    fn seed(dir: &Path) {
        for args in [
            &["init", "-q"][..],
            &["config", "user.name", "Bob"],
            &["config", "user.email", "bob@example.com"],
            &["config", "commit.gpgsign", "false"],
            &["add", "-A"],
            &["commit", "-qm", "seed"],
        ] {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
        }
    }

    fn trust(state: &State) {
        let receipt = crate::security::Receipt {
            project_id: "8caa9d62-963a-4d9b-8f13-16b7f10c7b80".into(),
            context_remote: "git@github.com:example/app-context.git".into(),
            context_branch: "main".into(),
            bundle_hash: crate::context::bundle_digest(
                &crate::context::bundle_snapshot(&state.repo).unwrap(),
            ),
        };
        crate::security::save_receipt(&state.state_dir, &receipt).unwrap();
    }

    #[test]
    fn g4_serve_write_needs_receipt() {
        let (_dir, _app, handler, _developers, _listener) = server();
        seed(_dir.path());
        let state = &handler.state;
        let args = serde_json::json!({"path": "notes/b.md", "content": "x", "message": "m"});
        let args = args.as_object().unwrap();
        let dev = || {
            Some(Developer {
                name: "Ada".into(),
                email: "ada@example.com".into(),
            })
        };
        let refused = mcp::dispatch(state, "hive_write", args, dev());
        assert!(matches!(
            refused,
            Err(mcp::Failure::Domain(DomainError::Trust(
                crate::security::TrustError::Missing
            )))
        ));
        trust(state);
        assert!(mcp::dispatch(state, "hive_write", args, dev()).is_ok());
    }

    /// Production passes Node's 60 s; a short one shows it is applied. No paused clock: it
    /// jumps past this test's guard before the close has crossed the real socket.
    #[test]
    fn unfinished_headers_are_dropped_after_nodes_timeout() {
        assert_eq!(HEADER_TIMEOUT, Duration::from_secs(60));
        let (_dir, _app, handler, developers, listener) = server();
        let address = listener.local_addr().unwrap();
        let timeout = Duration::from_millis(200);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let listener = TcpListener::from_std(listener).unwrap();
        runtime.spawn(listen(listener, handler, Arc::new(developers), timeout));

        let start = Instant::now();
        let mut stream = std::net::TcpStream::connect(address).unwrap();
        // Under hyper's own 30 s default, so an ignored `header_timeout` fails here.
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream.write_all(b"POST /mcp HTTP/1.1\r\n").unwrap();
        if let Err(error) = stream.read_to_end(&mut Vec::new()) {
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::ConnectionReset,
                "the connection was never closed"
            );
        }
        assert!(start.elapsed() >= timeout, "{:?}", start.elapsed());
    }

    /// Over a real socket: protocol negotiation, auth and rmcp's `Host` allow list.
    #[test]
    fn protocol_2026_07_28_is_served() {
        let (dir, _app, handler, developers, listener) = server();
        seed(dir.path());
        trust(&handler.state);
        let port = listener.local_addr().unwrap().port();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let listener = TcpListener::from_std(listener).unwrap();
        let developers = Arc::new(developers);
        runtime.spawn(listen(listener, handler, developers, HEADER_TIMEOUT));

        let post = |host: &str, headers: &str, body: &str| {
            let mut stream = (0..200)
                .find_map(|_| {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    std::net::TcpStream::connect(("127.0.0.1", port)).ok()
                })
                .unwrap();
            write!(
                stream,
                "POST /mcp HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\n\
                 Accept: application/json, text/event-stream\r\n{headers}\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            let mut reply = String::new();
            stream.read_to_string(&mut reply).unwrap();
            reply
        };
        let local = format!("127.0.0.1:{port}");
        let auth = format!("Authorization: Bearer {TOKEN}\r\n");

        let initialize = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2026-07-28","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#;
        // `initialize` cannot name 2026-07-28; that revision is offered by `server/discover`.
        let reply = post(&local, &auth, initialize);
        assert!(
            reply.contains(r#""protocolVersion":"2025-11-25""#),
            "{reply}"
        );
        for version in ["2025-11-25", "2025-06-18"] {
            let reply = post(&local, &auth, &initialize.replace("2026-07-28", version));
            assert!(
                reply.contains(&format!(r#""protocolVersion":"{version}""#)),
                "{reply}"
            );
        }

        let discover = r#"{"jsonrpc":"2.0","id":4,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"t","version":"0"},"io.modelcontextprotocol/clientCapabilities":{}}}}"#;
        let reply = post(
            &local,
            &format!("{auth}MCP-Protocol-Version: 2026-07-28\r\nMcp-Method: server/discover\r\n"),
            discover,
        );
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        assert!(reply.contains(r#""supportedVersions""#), "{reply}");
        assert!(reply.contains(r#""2026-07-28""#), "{reply}");

        let per_request = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"t","version":"0"},"io.modelcontextprotocol/clientCapabilities":{}}}}"#;
        let listing = "MCP-Protocol-Version: 2026-07-28\r\nMcp-Method: tools/list\r\n";
        let reply = post(&local, &format!("{auth}{listing}"), per_request);
        assert!(reply.contains("hive_read"), "{reply}");

        let reply = post(&local, listing, per_request);
        assert!(reply.starts_with("HTTP/1.1 401"), "{reply}");

        let write = r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"hive_write","arguments":{"path":"notes/b.md","content":"x","message":"m"},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"t","version":"0"},"io.modelcontextprotocol/clientCapabilities":{}}}}"#;
        let calling = "MCP-Protocol-Version: 2026-07-28\r\nMcp-Method: tools/call\r\nMcp-Name: hive_write\r\n";
        let reply = post(&local, &format!("{auth}{calling}"), write);
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        let log = std::process::Command::new("git")
            .args(["log", "-1", "--format=%s|%an|%ae"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&log.stdout).trim(),
            "m|Ada|ada@example.com",
            "{reply}"
        );

        // The header alone, without the per-request `_meta`.
        let reply = post(
            &local,
            &format!("{auth}{listing}"),
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
        );
        assert!(!reply.contains("hive_read"), "{reply}");

        let reply = post("evil.example", &auth, initialize);
        assert!(reply.starts_with("HTTP/1.1 403"), "{reply}");
    }

    /// rmcp's default `max_request_body_bytes`.
    #[test]
    fn body_over_4_mib_gets_a_plain_text_413() {
        let (_dir, _app, handler, developers, listener) = server();
        let address = listener.local_addr().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let listener = TcpListener::from_std(listener).unwrap();
        let developers = Arc::new(developers);
        runtime.spawn(listen(listener, handler, developers, HEADER_TIMEOUT));

        let body = vec![b'a'; 4 * 1024 * 1024 + 1];
        let mut stream = std::net::TcpStream::connect(address).unwrap();
        write!(
            stream,
            "POST /mcp HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {TOKEN}\r\n\
             Content-Type: application/json\r\n\
             Accept: application/json, text/event-stream\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .unwrap();
        stream.write_all(&body).unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 413"), "{reply}");
        let (headers, body) = reply.split_once("\r\n\r\n").unwrap();
        assert!(!headers.contains("application/json"), "{reply}");
        assert!(serde_json::from_str::<Value>(body).is_err(), "{reply}");
    }

    /// resources/list and resources/read over a real socket, no session (stateless).
    #[test]
    fn resources_over_http() {
        const URI: &str = "hive://8caa9d62-963a-4d9b-8f13-16b7f10c7b80/AGENTS.md";
        let (_dir, _app, handler, developers, listener) = server();
        let port = listener.local_addr().unwrap().port();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let listener = TcpListener::from_std(listener).unwrap();
        runtime.spawn(listen(
            listener,
            handler,
            Arc::new(developers),
            HEADER_TIMEOUT,
        ));

        let post = |body: &str| {
            let mut stream = (0..200)
                .find_map(|_| {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    std::net::TcpStream::connect(("127.0.0.1", port)).ok()
                })
                .unwrap();
            write!(
                stream,
                "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {TOKEN}\r\n\
                 Content-Type: application/json\r\n\
                 Accept: application/json, text/event-stream\r\n\
                 MCP-Protocol-Version: 2025-11-25\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            let mut reply = String::new();
            stream.read_to_string(&mut reply).unwrap();
            reply
        };

        let initialize = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#;
        let reply = post(initialize);
        assert!(reply.contains(r#""resources""#), "{reply}");

        let reply = post(r#"{"jsonrpc":"2.0","id":2,"method":"resources/list"}"#);
        assert!(reply.contains(URI), "{reply}");

        let read = format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"resources/read","params":{{"uri":"{URI}"}}}}"#
        );
        let reply = post(&read);
        assert!(reply.contains("# Agents entry"), "{reply}");
    }
}
