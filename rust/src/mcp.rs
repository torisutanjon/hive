//! owned by HIVE-039
use std::borrow::Cow;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use rmcp::model::{
    Implementation, ListToolsResult, PaginatedRequestParams, ProtocolVersion, ServerCapabilities,
    ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};

use crate::domain::Project;
use crate::storage::ContextRepo;

#[derive(Clone)]
#[cfg_attr(not(test), allow(dead_code))] // HIVE-041 handler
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
}

/// v1's ten descriptors, as recorded in fixture MCP-TOOLS-002.
pub fn tools() -> Result<Vec<Tool>, serde_json::Error> {
    serde_json::from_str(include_str!("tools.json"))
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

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
}
