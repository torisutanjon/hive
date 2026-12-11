//! owned by HIVE-038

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

/// A path segment that NTFS could resolve to `.git`, or that no file name should hold.
pub fn is_git_alias(segment: &str) -> bool {
    let name = segment.to_lowercase();
    let name = name.trim_end_matches(['.', ' ']);
    name == ".git"
        || name
            .strip_prefix("git~")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        || segment.contains([':', '\0'])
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_alias_segments() {
        for bad in [
            ".git", ".GiT", ".git.", ".git ", ".git . .", "git~1", "GIT~42", "git~1.", "a:b",
            "a\0b",
        ] {
            assert!(is_git_alias(bad), "{bad:?}");
        }
        for good in [
            "git",
            ".gitignore",
            ".github",
            "git~",
            "git~a",
            "git~1a",
            "a.git",
            " .git",
        ] {
            assert!(!is_git_alias(good), "{good:?}");
        }
    }
}
