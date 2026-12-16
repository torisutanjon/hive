//! ICM context bundle (schema 2): catalogs, bounded reads, the standard workflow, validation, digest.
#![cfg_attr(not(test), allow(dead_code))] // wired by HIVE-042
#![allow(unused_variables)] // skeleton only; removed in Task 7.1

use crate::domain::{DomainError, ReadResult};
use crate::storage::ContextRepo;

pub const RECORD_LIMIT: u64 = 256 * 1024;
pub const PAGE_MAX: usize = 50;
pub const SHELVES: [&str; 8] = ["policy", "workflows", "commands", "skills", "context", "specs", "decisions", "tickets"];

#[derive(Debug, Clone, PartialEq)]
pub struct CatalogEntry { pub id: String, pub title: String, pub summary: String, pub status: String, pub r#ref: String }
#[derive(Debug, PartialEq)]
pub struct Page { pub entries: Vec<CatalogEntry>, pub next: Option<String> }
#[derive(Debug, PartialEq)]
pub struct Stage { pub id: String, pub contract: String, pub next: Vec<String> }
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Diagnostic {
    Unresolved { from: String, field: String, to: String },
    SelfLoop { path: String },
    Cycle { paths: Vec<String> },
    ShadowedIndex { path: String },
    Invalid { path: String, message: String },
}

pub fn read_record(repo: &ContextRepo, rel: &str) -> Result<ReadResult, DomainError> { todo!("HIVE-026") }
pub fn catalog(repo: &ContextRepo, shelf: &str, cursor: Option<&str>, limit: Option<usize>) -> Result<Page, DomainError> { todo!("HIVE-026") }
pub fn render_index(shelf: &str, page: &Page) -> String { todo!("HIVE-026") }
pub fn read(repo: &ContextRepo, rel: &str) -> Result<ReadResult, DomainError> { todo!("HIVE-026") }
pub fn stages(repo: &ContextRepo, workflow: &str) -> Result<Vec<Stage>, DomainError> { todo!("HIVE-026") }
pub fn validate(repo: &ContextRepo) -> Result<(), Vec<Diagnostic>> { todo!("HIVE-026") }
pub fn bundle_snapshot(repo: &ContextRepo) -> Result<Vec<(String, Vec<u8>)>, DomainError> { todo!("HIVE-026") }
pub fn bundle_digest(snapshot: &[(String, Vec<u8>)]) -> String { todo!("HIVE-026") }
pub fn approx_tokens(bytes: &[u8]) -> usize { todo!("HIVE-026") }

#[cfg(test)]
mod tests;
