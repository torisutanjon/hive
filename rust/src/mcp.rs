//! owned by HIVE-039
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use hyper::http::request::Parts;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    JsonObject, ListToolsResult, PaginatedRequestParams, ProtocolVersion, ServerCapabilities,
    ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde::Serialize;
use serde_json::Value;

use crate::domain::{
    self, Author, DeleteRequest, DomainError, Project, ReadRequest, RevertRequest, TicketRequest,
    WriteRequest,
};
use crate::storage::ContextRepo;

#[derive(Clone)]
pub struct Developer {
    pub name: String,
    pub email: String,
}

#[allow(dead_code)] // HIVE-041 handler
pub struct State {
    pub repo: ContextRepo,
    pub project: Project,
    pub ticket_key: String,
    pub last_pull: Mutex<Option<Instant>>,
}

#[derive(Clone)]
pub struct Handler {
    pub state: Arc<State>,
    pub tools: Arc<Vec<Tool>>,
}

impl ServerHandler for Handler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_prompts()
                .build(),
        )
        .with_server_info(Implementation::new("hive", env!("CARGO_PKG_VERSION")))
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(ProtocolVersion::known_up_to(&ProtocolVersion::V_2025_11_25))
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.tools.to_vec()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let developer = context
            .extensions
            .get::<Parts>()
            .and_then(|parts| parts.extensions.get::<Developer>())
            .cloned();
        let name = request.name;
        if !self.tools.iter().any(|tool| tool.name == name) {
            return Ok(failed(format!("MCP error -32602: Tool {name} not found")));
        }
        let args = request.arguments.unwrap_or_default();
        let (state, tool) = (self.state.clone(), name.clone());
        let done =
            tokio::task::spawn_blocking(move || dispatch(&state, &tool, &args, developer)).await;
        Ok(match done {
            Ok(Ok(text)) => CallToolResult::success(vec![ContentBlock::text(text)]).into(),
            Ok(Err(Failure::Input(detail))) => failed(input_error(&name, &detail)),
            Ok(Err(Failure::Domain(error))) => failed(error.to_string()),
            Err(_) => failed(DomainError::Internal.to_string()),
        })
    }
}

fn failed(text: String) -> CallToolResponse {
    CallToolResult::error(vec![ContentBlock::text(text)]).into()
}

enum Failure {
    Input(String),
    Domain(DomainError),
}

impl From<String> for Failure {
    fn from(detail: String) -> Self {
        Self::Input(detail)
    }
}

impl From<DomainError> for Failure {
    fn from(error: DomainError) -> Self {
        Self::Domain(error)
    }
}

/// v1 key order.
#[derive(Serialize)]
struct WhoAmI<'a> {
    name: &'a str,
    email: &'a str,
    shared: bool,
}

/// Ok = JSON of the domain result, or the workflow's raw text. Every field of a tool is
/// checked before the domain is called.
fn dispatch(
    state: &State,
    tool: &str,
    args: &JsonObject,
    dev: Option<Developer>,
) -> Result<String, Failure> {
    let (repo, project) = (&state.repo, &state.project);
    match tool {
        "hive_whoami" => match dev {
            None => Ok("null".into()),
            Some(dev) => json(&WhoAmI {
                name: &dev.name,
                email: &dev.email,
                shared: domain::shared(repo)?,
            }),
        },
        "hive_list" => {
            let dir = opt_str(args, "dir")?.unwrap_or_default();
            json(&domain::list(repo, &dir)?)
        }
        "hive_read" => {
            let path = req_str(args, "path")?;
            json(&domain::read(repo, ReadRequest { path })?)
        }
        "hive_search" => {
            let query = req_str(args, "query")?;
            json(&domain::search(repo, &query)?)
        }
        "hive_write" => {
            let path = req_str(args, "path")?;
            let content = req_str(args, "content")?;
            let message = req_str(args, "message")?;
            let base = opt_str(args, "base")?;
            let request = WriteRequest {
                path,
                content,
                message,
                base,
                author: author(dev)?,
            };
            json(&domain::write(repo, project, None, request)?)
        }
        "hive_delete" => {
            let path = req_str(args, "path")?;
            let message = req_str(args, "message")?;
            let request = DeleteRequest {
                path,
                message,
                author: author(dev)?,
            };
            json(&domain::delete(repo, project, None, request)?)
        }
        "hive_history" => {
            let path = opt_str(args, "path")?;
            let limit = limit(args)?;
            json(&domain::history(repo, path.as_deref(), limit)?)
        }
        "hive_revert" => {
            let commit = req_str(args, "commit")?;
            let request = RevertRequest {
                commit,
                author: author(dev)?,
            };
            json(&domain::revert(repo, project, None, request)?)
        }
        "hive_new_ticket" => {
            let title = req_str(args, "title")?;
            let request = TicketRequest {
                key: state.ticket_key.clone(),
                title,
                author: author(dev)?,
            };
            json(&domain::new_ticket(repo, project, None, request)?)
        }
        "hive_workflow" => {
            let name = req_str(args, "name")?;
            let args = record(args, "args")?.unwrap_or_default();
            Ok(domain::workflow(repo, &name, &args)?)
        }
        _ => Err(DomainError::Internal.into()),
    }
}

fn json(value: &impl Serialize) -> Result<String, Failure> {
    serde_json::to_string(value).map_err(|_| DomainError::Internal.into())
}

fn input_error(tool: &str, detail: &str) -> String {
    format!("MCP error -32602: Input validation error: Invalid arguments for tool {tool}: {detail}")
}

fn opt_str(args: &JsonObject, key: &str) -> Result<Option<String>, String> {
    match args.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!("{key}: expected string")),
    }
}

fn req_str(args: &JsonObject, key: &str) -> Result<String, String> {
    opt_str(args, key)?.ok_or_else(|| format!("{key}: required"))
}

/// zod `number().int().min(1).max(200)`: `5.0` is an integer, `"5"` is not a number.
fn limit(args: &JsonObject) -> Result<Option<u32>, String> {
    let Some(value) = args.get("limit") else {
        return Ok(None);
    };
    value
        .as_f64()
        .filter(|n| n.fract() == 0.0 && (1.0..=200.0).contains(n))
        .map(|n| Some(n as u32))
        .ok_or_else(|| "limit: expected an integer 1-200".into())
}

fn record(args: &JsonObject, key: &str) -> Result<Option<BTreeMap<String, String>>, String> {
    let Some(value) = args.get(key) else {
        return Ok(None);
    };
    value
        .as_object()
        .and_then(|object| {
            object
                .iter()
                .map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
                .collect()
        })
        .map(Some)
        .ok_or_else(|| format!("{key}: expected an object of strings"))
}

/// The author comes only from the token.
fn author(dev: Option<Developer>) -> Result<Author, DomainError> {
    let dev = dev.ok_or_else(|| domain::context("unauthenticated"))?;
    Ok(Author {
        name: dev.name,
        email: dev.email,
    })
}

/// v1's ten descriptors, as recorded in fixture MCP-TOOLS-002.
pub fn tools() -> Result<Vec<Tool>, serde_json::Error> {
    serde_json::from_str(include_str!("tools.json"))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn tools_json_is_the_v1_record() {
        let recorded: Value = serde_json::from_str(include_str!("tools.json")).unwrap();
        let fixture: Value = serde_json::from_str(include_str!(
            "../../migration/fixtures/mcp/MCP-TOOLS-002.json"
        ))
        .unwrap();
        assert_eq!(recorded, fixture["expect"]["result"]);
        assert_eq!(tools().unwrap().len(), 10);
    }

    fn object(value: Value) -> JsonObject {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn limit_matches_zod() {
        for bad in [json!(0), json!(201), json!(1.5), json!("5"), json!(null)] {
            assert!(limit(&object(json!({ "limit": bad }))).is_err(), "{bad}");
        }
        for (good, n) in [(json!(1), 1), (json!(200), 200), (json!(5.0), 5)] {
            assert_eq!(limit(&object(json!({ "limit": good }))), Ok(Some(n)));
        }
        assert_eq!(limit(&JsonObject::new()), Ok(None));
    }

    #[test]
    fn strings_reject_null_and_numbers() {
        for bad in [json!(null), json!(1)] {
            let args = object(json!({ "path": bad }));
            assert_eq!(opt_str(&args, "path"), Err("path: expected string".into()));
            assert_eq!(req_str(&args, "path"), Err("path: expected string".into()));
        }
        let none = JsonObject::new();
        assert_eq!(opt_str(&none, "path"), Ok(None));
        assert_eq!(req_str(&none, "path"), Err("path: required".into()));
        let args = object(json!({ "path": "a" }));
        assert_eq!(req_str(&args, "path"), Ok("a".into()));
    }

    #[test]
    fn record_rejects_non_string_values() {
        for bad in [
            json!(null),
            json!("a"),
            json!(["a"]),
            json!({"a": 1}),
            json!({"a": null}),
        ] {
            assert!(
                record(&object(json!({ "args": bad })), "args").is_err(),
                "{bad}"
            );
        }
        assert_eq!(record(&JsonObject::new(), "args"), Ok(None));
        assert_eq!(
            record(&object(json!({"args": {"a": "b"}})), "args"),
            Ok(Some(BTreeMap::from([("a".into(), "b".into())])))
        );
    }

    #[test]
    fn input_error_text() {
        assert_eq!(
            input_error("hive_read", "path: required"),
            "MCP error -32602: Input validation error: Invalid arguments for tool hive_read: path: required"
        );
    }
}
