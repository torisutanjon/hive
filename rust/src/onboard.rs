//! `hive init`, `hive setup`, `hive doctor` (HIVE-030).

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::config;
use crate::domain::{DomainError, context};
use crate::storage::Git;

const SEED: [(&str, &[u8]); 10] = [
    ("AGENTS.md", include_bytes!("../seed/AGENTS.md")),
    (
        "policy/PROJECT.md",
        include_bytes!("../seed/policy/PROJECT.md"),
    ),
    (
        "workflows/standard/workflow.yaml",
        include_bytes!("../seed/workflows/standard/workflow.yaml"),
    ),
    (
        "workflows/standard/01-intake/STAGE.md",
        include_bytes!("../seed/workflows/standard/01-intake/STAGE.md"),
    ),
    (
        "workflows/standard/02-plan/STAGE.md",
        include_bytes!("../seed/workflows/standard/02-plan/STAGE.md"),
    ),
    (
        "workflows/standard/03-test/STAGE.md",
        include_bytes!("../seed/workflows/standard/03-test/STAGE.md"),
    ),
    (
        "workflows/standard/04-implement/STAGE.md",
        include_bytes!("../seed/workflows/standard/04-implement/STAGE.md"),
    ),
    (
        "workflows/standard/05-verify/STAGE.md",
        include_bytes!("../seed/workflows/standard/05-verify/STAGE.md"),
    ),
    (
        "workflows/standard/06-review/STAGE.md",
        include_bytes!("../seed/workflows/standard/06-review/STAGE.md"),
    ),
    (
        "workflows/standard/07-handoff/STAGE.md",
        include_bytes!("../seed/workflows/standard/07-handoff/STAGE.md"),
    ),
];

pub struct InitArgs {
    pub project_key: String,
    pub context_remote: String,
    pub branch: String,
}

pub fn default_ctx(home: &Path, project_id: &str) -> PathBuf {
    home.join(".hive/contexts").join(project_id)
}

/// Random v4 UUID from /dev/urandom.
pub(crate) fn new_uuid() -> Result<String, DomainError> {
    let mut b = [0u8; 16];
    fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut b))
        .map_err(|_| DomainError::Internal)?;
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let hex: String = b.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

fn manifest_text(id: &str, a: &InitArgs) -> String {
    let quote = |s: &str| serde_json::Value::from(s).to_string();
    format!(
        "schema_version: 2\nproject_id: {}\nproject_key: {}\ncontext:\n  remote: {}\n  branch: {}\nruntime:\n  minimum_version: {}\nworkflow:\n  profile: {}\n  policy_ref: {}\n",
        quote(id),
        quote(&a.project_key),
        quote(&a.context_remote),
        quote(&a.branch),
        quote(env!("CARGO_PKG_VERSION")),
        quote("standard"),
        quote("policy/PROJECT.md"),
    )
}

/// Lines to print. The manifest is written last, so a failed clone or push leaves none.
pub fn init(
    app_root: &Path,
    ctx_override: Option<&Path>,
    home: &Path,
    a: &InitArgs,
) -> Result<Vec<String>, DomainError> {
    let hive = app_root.join(".hive");
    if hive.symlink_metadata().is_ok() {
        return Err(context(".hive already exists"));
    }
    let id = new_uuid()?;
    let text = manifest_text(&id, a);
    config::parse(Path::new(".hive/project.yaml"), &text)
        .map_err(|e| DomainError::Context(e.to_string()))?;

    let ctx = ctx_override.map_or_else(|| default_ctx(home, &id), Path::to_path_buf);
    let ctx = std::path::absolute(ctx).map_err(|_| DomainError::Internal)?;
    if ctx.symlink_metadata().is_ok() {
        return Err(context("context path already exists"));
    }
    let parent = ctx.parent().ok_or(DomainError::Internal)?;
    fs::create_dir_all(parent).map_err(|_| DomainError::Internal)?;
    let ctx_str = ctx
        .to_str()
        .ok_or_else(|| context("context path is not valid UTF-8"))?;
    let git = |root: &Path| Git {
        program: "git".into(),
        root: root.into(),
    };
    git(parent).output(&["clone", "-q", "--", &a.context_remote, ctx_str])?;

    let mut lines = Vec::new();
    let repo = git(&ctx);
    if repo
        .call(&["rev-parse", "-q", "--verify", "HEAD"])?
        .status
        .success()
    {
        lines.push("context repo is not empty; seed skipped".into());
    } else {
        let head = format!("refs/heads/{}", a.branch);
        repo.output(&["symbolic-ref", "HEAD", &head])?;
        for (path, bytes) in SEED {
            let target = ctx.join(path);
            let dir = target.parent().ok_or(DomainError::Internal)?;
            fs::create_dir_all(dir)
                .and_then(|()| fs::write(&target, bytes))
                .map_err(|_| DomainError::Internal)?;
        }
        repo.output(&["add", "-A"])?;
        repo.output(&["commit", "-q", "-m", "hive init: seed context bundle"])?;
        repo.output(&["push", "-q", "origin", &format!("HEAD:{head}")])?;
        lines.push("seeded the context repo".into());
    }

    fs::create_dir(&hive)
        .and_then(|()| fs::write(hive.join("project.yaml"), text))
        .map_err(|_| DomainError::Internal)?;
    lines.push("wrote .hive/project.yaml".into());
    lines.push("next: git add .hive/project.yaml && git commit".into());
    Ok(lines)
}

#[cfg(test)]
mod tests;
