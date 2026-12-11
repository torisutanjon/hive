//! owned by HIVE-038
#![allow(dead_code)] // removed in G7

pub struct TrustReceipt {
    pub project_id: String,
    pub bundle_hash: String,
}

pub struct TrustContext {
    pub project_id: String,
    pub bundle_hash: String,
}

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum TrustError {
    #[error("trust receipt required")]
    Missing,
    #[error("trust receipt is not valid")]
    Invalid,
    #[error("trust receipt belongs to another project")]
    WrongProject,
}

/// Fails closed: only a well-formed receipt matching both fields passes.
pub fn check(receipt: Option<&TrustReceipt>, expected: &TrustContext) -> Result<(), TrustError> {
    let receipt = receipt.ok_or(TrustError::Missing)?;
    let hash = receipt.bundle_hash.as_bytes();
    if hash.len() != 64 || !hash.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(TrustError::Invalid);
    }
    if receipt.project_id != expected.project_id {
        return Err(TrustError::WrongProject);
    }
    if receipt.bundle_hash != expected.bundle_hash {
        return Err(TrustError::Invalid);
    }
    Ok(())
}
