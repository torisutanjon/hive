//! HIVE-042: schema-2 context as read-only MCP resources `hive://<project-id>/<path>`.
use rmcp::ErrorData;
use rmcp::model::Resource;

use super::State;
use crate::domain::{DomainError, ReadResult};

pub(crate) const SCHEME: &str = "hive://";
const URI_MAX: usize = 4096;

fn project_id(state: &State) -> Result<String, DomainError> {
    todo!("HIVE-042")
}

/// `hive://<id>/<path>[?cursor=<c>]` → `<path>[?cursor=<c>]`.
pub(crate) fn parse<'a>(uri: &'a str, project_id: &str) -> Result<&'a str, DomainError> {
    todo!("HIVE-042")
}

/// AGENTS.md + the eight shelf catalogs, one page, never per-record.
pub(crate) fn list(state: &State) -> Result<Vec<Resource>, DomainError> {
    todo!("HIVE-042")
}

pub(crate) fn read(state: &State, uri: &str) -> Result<ReadResult, DomainError> {
    todo!("HIVE-042")
}

/// Only DomainError's Display reaches the client.
pub(crate) fn error(e: DomainError) -> ErrorData {
    todo!("HIVE-042")
}

#[cfg(test)]
mod tests;
