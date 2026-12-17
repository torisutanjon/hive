//! HIVE-042: schema-2 context as read-only MCP resources `hive://<project-id>/<path>`.
use rmcp::ErrorData;
use rmcp::model::Resource;

use super::State;
use crate::context::{self as icm, SHELVES};
use crate::domain::{self, DomainError, ReadResult, context};

pub(crate) const SCHEME: &str = "hive://";
const URI_MAX: usize = 4096;

fn project_id(state: &State) -> Result<String, DomainError> {
    domain::project_id(&state.project)?
        .ok_or_else(|| context("resources need a schema-2 project manifest"))
}

fn segment_ok(segment: &str) -> bool {
    !matches!(segment, "" | "." | "..")
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'-'))
}

/// `hive://<id>/<path>[?cursor=<c>]` → `<path>[?cursor=<c>]`.
pub(crate) fn parse<'a>(uri: &'a str, project_id: &str) -> Result<&'a str, DomainError> {
    let invalid = || context("invalid uri");
    let rest = uri
        .strip_prefix(SCHEME)
        .filter(|_| uri.len() <= URI_MAX)
        .ok_or_else(invalid)?;
    let (id, rel) = rest.split_once('/').ok_or_else(invalid)?;
    if id != project_id {
        return Err(context("unknown project"));
    }
    let (path, query) = match rel.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (rel, None),
    };
    if !path.split('/').all(segment_ok) {
        return Err(invalid());
    }
    let Some(query) = query else {
        return Ok(rel);
    };
    let cursor = query.strip_prefix("cursor=").ok_or_else(invalid)?;
    let hex = !cursor.is_empty()
        && cursor
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    let index = path
        .strip_suffix("/INDEX.md")
        .is_some_and(|shelf| SHELVES.contains(&shelf));
    match hex && index {
        true => Ok(rel),
        false => Err(invalid()),
    }
}

/// AGENTS.md + the eight shelf catalogs, one page, never per-record.
pub(crate) fn list(state: &State) -> Result<Vec<Resource>, DomainError> {
    let id = project_id(state)?;
    let mut paths = vec!["AGENTS.md".to_owned()];
    paths.extend(SHELVES.iter().map(|shelf| format!("{shelf}/INDEX.md")));
    Ok(paths
        .into_iter()
        .map(|path| {
            Resource::new(format!("{SCHEME}{id}/{path}"), path).with_mime_type("text/markdown")
        })
        .collect())
}

pub(crate) fn read(state: &State, uri: &str) -> Result<ReadResult, DomainError> {
    let id = project_id(state)?;
    let rel = parse(uri, &id)?;
    icm::read(&state.repo, rel)
}

/// Only DomainError's Display reaches the client.
pub(crate) fn error(e: DomainError) -> ErrorData {
    match e {
        DomainError::Internal => ErrorData::internal_error(e.to_string(), None),
        DomainError::Context(ref m) if m == "not found" => {
            ErrorData::resource_not_found(e.to_string(), None)
        }
        _ => ErrorData::invalid_params(e.to_string(), None),
    }
}

#[cfg(test)]
mod tests;
