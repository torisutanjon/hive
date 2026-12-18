//! owned by HIVE-038

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use rustix::fs::OFlags;
use serde::{Deserialize, Serialize};

use crate::config;
use crate::journal;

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
    #[error("trust receipt cannot be stored")]
    Store,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub project_id: String,
    pub context_remote: String,
    pub context_branch: String,
    pub bundle_hash: String,
}

impl Receipt {
    /// Read by the trust consumers (Goal 4).
    #[allow(dead_code)]
    pub fn trust(&self) -> TrustReceipt {
        TrustReceipt {
            project_id: self.project_id.clone(),
            bundle_hash: self.bundle_hash.clone(),
        }
    }
}

const RECEIPT_MAX: u64 = 4096;

fn receipt_dir(state_dir: &Path) -> std::path::PathBuf {
    state_dir.join("trust")
}

/// Ok(None) = no receipt file. Any other problem is Invalid (fail closed).
pub fn load_receipt(state_dir: &Path, project_id: &str) -> Result<Option<Receipt>, TrustError> {
    if !config::is_uuid(project_id) {
        return Err(TrustError::Invalid);
    }
    let path = receipt_dir(state_dir).join(format!("{project_id}.json"));
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(&path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(TrustError::Invalid),
    };
    let meta = file.metadata().map_err(|_| TrustError::Invalid)?;
    if !meta.is_file() || meta.mode() & 0o077 != 0 || meta.len() > RECEIPT_MAX {
        return Err(TrustError::Invalid);
    }
    let mut buf = Vec::new();
    file.take(RECEIPT_MAX + 1)
        .read_to_end(&mut buf)
        .map_err(|_| TrustError::Invalid)?;
    if buf.len() as u64 > RECEIPT_MAX || !buf.trim_ascii_start().starts_with(b"{") {
        return Err(TrustError::Invalid);
    }
    let receipt: Receipt = serde_json::from_slice(&buf).map_err(|_| TrustError::Invalid)?;
    if receipt.project_id != project_id {
        return Err(TrustError::WrongProject);
    }
    Ok(Some(receipt))
}

pub fn save_receipt(state_dir: &Path, r: &Receipt) -> Result<(), TrustError> {
    if !config::is_uuid(&r.project_id) {
        return Err(TrustError::Invalid);
    }
    let dir = receipt_dir(state_dir);
    journal::private_dir(state_dir, &dir).map_err(|_| TrustError::Store)?;
    let target = dir.join(format!("{}.json", r.project_id));
    let tmp = dir.join(format!("{}.json.{}.tmp", r.project_id, std::process::id()));
    let bytes = serde_json::to_vec(r).map_err(|_| TrustError::Store)?;
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut file| {
            file.write_all(&bytes)?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&tmp, &target));
    written.map_err(|_| {
        let _ = fs::remove_file(&tmp);
        TrustError::Store
    })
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
    use std::collections::BTreeSet;

    fn hex(c: char) -> String {
        c.to_string().repeat(64)
    }

    fn receipt(project_id: &str, bundle_hash: &str) -> TrustReceipt {
        TrustReceipt {
            project_id: project_id.into(),
            bundle_hash: bundle_hash.into(),
        }
    }

    #[test]
    fn check_accepts_only_a_matching_well_formed_receipt() {
        let expected = TrustContext {
            project_id: "p1".into(),
            bundle_hash: hex('a'),
        };
        for (receipt, result) in [
            (None, Err(TrustError::Missing)),
            (Some(receipt("p1", "xyz")), Err(TrustError::Invalid)),
            (Some(receipt("p1", &hex('A'))), Err(TrustError::Invalid)),
            (Some(receipt("p1", &hex('g'))), Err(TrustError::Invalid)),
            (Some(receipt("p1", &hex('b'))), Err(TrustError::Invalid)),
            (
                Some(receipt("p2", &hex('a'))),
                Err(TrustError::WrongProject),
            ),
            (
                Some(receipt("p2", &hex('b'))),
                Err(TrustError::WrongProject),
            ),
            (Some(receipt("p2", "xyz")), Err(TrustError::Invalid)),
            (Some(receipt("p1", &hex('a'))), Ok(())),
        ] {
            assert_eq!(check(receipt.as_ref(), &expected), result);
        }
    }

    #[test]
    fn trust_errors_have_distinct_texts_without_paths() {
        let texts = [
            TrustError::Missing,
            TrustError::Invalid,
            TrustError::WrongProject,
            TrustError::Store,
        ]
        .map(|e| e.to_string());
        assert!(texts.iter().all(|t| !t.contains('/')), "{texts:?}");
        assert_eq!(BTreeSet::from(texts).len(), 4);
    }

    #[test]
    fn g3_receipt_round_trip_and_rejects() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let tmp = tempfile::tempdir().expect("temp dir");
        let state = tmp.path();
        let id = "8caa9d62-963a-4d9b-8f13-16b7f10c7b80";
        let receipt = Receipt {
            project_id: id.into(),
            context_remote: "git@github.com:example/app-context.git".into(),
            context_branch: "main".into(),
            bundle_hash: hex('a'),
        };
        save_receipt(state, &receipt).expect("save");
        assert_eq!(load_receipt(state, id), Ok(Some(receipt)));
        let path = state.join("trust").join(format!("{id}.json"));
        let mode = |m: u32| fs::set_permissions(&path, fs::Permissions::from_mode(m));
        mode(0o644).expect("chmod");
        assert_eq!(load_receipt(state, id), Err(TrustError::Invalid));
        mode(0o600).expect("chmod");
        fs::remove_file(&path).expect("rm");
        symlink(state.join("nowhere"), &path).expect("symlink");
        assert_eq!(load_receipt(state, id), Err(TrustError::Invalid));
        fs::remove_file(&path).expect("rm");
        let status = std::process::Command::new("/usr/bin/mkfifo")
            .arg(&path)
            .status()
            .expect("mkfifo");
        assert!(status.success());
        assert_eq!(load_receipt(state, id), Err(TrustError::Invalid));
        fs::remove_file(&path).expect("rm");
        let body = |text: &str| {
            fs::write(&path, text).expect("write");
            mode(0o600).expect("chmod");
            load_receipt(state, id)
        };
        assert_eq!(body("[]"), Err(TrustError::Invalid));
        assert_eq!(
            body(&format!(
                "{{\"project_id\":\"{id}\",\"context_remote\":\"r\",\"context_branch\":\"main\",\"bundle_hash\":\"{}\",\"extra\":1}}",
                hex('a')
            )),
            Err(TrustError::Invalid)
        );
        assert_eq!(load_receipt(state, "../escape"), Err(TrustError::Invalid));
    }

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
