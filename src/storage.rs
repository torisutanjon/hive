//! owned by HIVE-038

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Permissions};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("cannot run git")]
    Spawn(#[source] std::io::Error),
    #[error("path outside the context repo")]
    Outside,
    #[error("path inside .git is not allowed")]
    InsideGit,
    #[error("path must name a file")]
    NotAFile,
    #[error("cannot access path")]
    Io(#[source] std::io::Error),
    #[error("not found")]
    NotFound,
    #[error("context repo has uncommitted changes; commit or remove them first")]
    Dirty,
    #[error("context repo has an unfinished rebase; finish or abort it first")]
    Rebasing,
    #[error("context repo is not on a branch; check one out first")]
    Detached,
    #[error("context repo diverged from origin; resolve it by hand in the context repo")]
    Diverged,
    #[error("can't reach origin; nothing written")]
    Unreachable,
    #[error(
        "push failed and the context repo changed meanwhile; \
         the edit and the local commit were kept; resolve it by hand in the context repo"
    )]
    Kept,
    #[error("could not restore the file after a failed change; check the context repo by hand")]
    Restore,
    #[error("origin is busy; try again")]
    Busy,
    #[error("context repo is not on the context branch; check it out first")]
    WrongBranch,
    #[error(
        "context repo has local commits that are not on origin; push or remove them by hand first"
    )]
    Unpublished,
    #[error(
        "origin did not take the push (no push access, a protected branch or a dropped \
         connection); nothing written"
    )]
    PushRefused,
    #[error("git failed")]
    Git,
}

pub(crate) const PUSH_ATTEMPTS: usize = 3;

/// Whether `push --porcelain` found our ref already there: someone else published
/// the identical commit, so ours landed nothing.
fn up_to_date(porcelain: &[u8]) -> bool {
    porcelain
        .split(|&b| b == b'\n')
        .any(|line| line.starts_with(b"="))
}

/// Whether a `transact` commit is known to be on origin.
#[derive(Debug)]
pub enum Landed {
    Confirmed,
    Pending,
    Unknown,
}

/// Lexical checks only. Resolves `.` and `..` before any symlink, as v1 does.
fn lexical(root: &Path, rel: &Path) -> Result<PathBuf, StorageError> {
    if rel.as_os_str().as_encoded_bytes().contains(&0) || rel.is_absolute() {
        return Err(StorageError::Outside);
    }
    let mut abs = PathBuf::new();
    for part in root.join(rel).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                abs.pop();
            }
            part => abs.push(part),
        }
    }
    check_real(root, &abs)?;
    Ok(abs)
}

/// `path` is under `root` and has no `.git` segment. NTFS ignores case, so `.GIT` is `.git`.
fn check_real(root: &Path, path: &Path) -> Result<(), StorageError> {
    let rel = path.strip_prefix(root).map_err(|_| StorageError::Outside)?;
    if rel.iter().any(|s| s.eq_ignore_ascii_case(".git")) {
        return Err(StorageError::InsideGit);
    }
    Ok(())
}

/// The target may not exist yet, so the nearest existing ancestor is resolved and re-checked.
/// Returns the real target and its path relative to the real root.
pub(crate) fn resolve_for_write(
    root: &Path,
    rel: &Path,
) -> Result<(PathBuf, PathBuf), StorageError> {
    let abs = lexical(root, rel)?;
    if abs == root {
        return Err(StorageError::NotAFile);
    }
    let real_root = root.canonicalize().map_err(StorageError::Io)?;
    let mut probe = abs.as_path();
    let mut rest = Vec::new();
    let mut target = loop {
        match probe.canonicalize() {
            Ok(real) => break real,
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(StorageError::Io(e)),
            Err(e) => {
                // A dangling symlink: writing would follow it to an unchecked place.
                if probe.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
                    return Err(StorageError::Outside);
                }
                let (Some(parent), Some(name)) = (probe.parent(), probe.file_name()) else {
                    return Err(StorageError::Io(e));
                };
                rest.push(name);
                probe = parent;
            }
        }
    };
    target.extend(rest.iter().rev());
    check_real(&real_root, &target)?;
    let rel = target
        .strip_prefix(&real_root)
        .map_err(|_| StorageError::Outside)?
        .to_path_buf();
    Ok((target, rel))
}

/// For reads: the target must exist. Returns its real path.
pub(crate) fn resolve_safe(root: &Path, rel: &Path) -> Result<PathBuf, StorageError> {
    let abs = lexical(root, rel)?;
    let real = abs.canonicalize().map_err(|e| match e.kind() {
        ErrorKind::NotFound => StorageError::NotFound,
        _ => StorageError::Io(e),
    })?;
    check_real(&root.canonicalize().map_err(StorageError::Io)?, &real)?;
    Ok(real)
}

/// Writes `bytes` and `mode` back; a file that already holds them is not rewritten.
fn put_back(path: &Path, bytes: &[u8], mode: Permissions) -> std::io::Result<()> {
    if fs::read(path).is_ok_and(|now| now == bytes) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?; // `git rm` removes emptied directories
    }
    fs::write(path, bytes)?;
    fs::set_permissions(path, mode)
}

/// System git, run in one repo. `program` is injected so tests can instrument it.
pub struct Git {
    pub program: OsString,
    pub root: PathBuf,
}

impl Git {
    /// Any exit status is `Ok`; callers decide what a failure means.
    fn run(&self, args: &[&OsStr]) -> Result<Output, StorageError> {
        let mut command = Command::new(&self.program);
        command
            .args(["-c", "user.name=Hive", "-c", "user.email=hive@localhost"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .env("GIT_LITERAL_PATHSPECS", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C");
        if std::env::var_os("GIT_SSH_COMMAND").is_none() {
            command.env(
                "GIT_SSH_COMMAND",
                "ssh -o BatchMode=yes -o ConnectTimeout=10",
            );
        }
        command.output().map_err(StorageError::Spawn)
    }

    pub(crate) fn call(&self, args: &[&str]) -> Result<Output, StorageError> {
        self.run(&args.iter().map(OsStr::new).collect::<Vec<_>>())
    }

    /// Raw stdout; a non-zero exit is an error.
    pub(crate) fn output_bytes(&self, args: &[&str]) -> Result<Vec<u8>, StorageError> {
        let output = self.call(args)?;
        if !output.status.success() {
            return Err(StorageError::Git);
        }
        Ok(output.stdout)
    }

    /// Stdout without the trailing newline; a non-zero exit is an error.
    pub(crate) fn output(&self, args: &[&str]) -> Result<String, StorageError> {
        let output = self.call(args)?;
        if !output.status.success() {
            return Err(StorageError::Git);
        }
        let text = String::from_utf8(output.stdout).map_err(|_| StorageError::Git)?;
        Ok(text.trim_end_matches('\n').into())
    }
}

/// The git toplevel containing `dir`, or `None` outside a repository.
pub fn app_toplevel(dir: &Path) -> Result<Option<PathBuf>, StorageError> {
    let git = Git {
        program: "git".into(),
        root: dir.into(),
    };
    let output = git.call(&["rev-parse", "--show-toplevel"])?;
    if !output.status.success() {
        return Ok(None);
    }
    let mut text = String::from_utf8(output.stdout).map_err(|_| StorageError::Git)?;
    if text.ends_with('\n') {
        text.pop();
    }
    Ok(Some(text.into()))
}

pub struct ContextRepo {
    git: Git,
    /// Canonical.
    root: PathBuf,
}

impl ContextRepo {
    pub fn new(git: Git) -> Result<Self, StorageError> {
        let root = git.root.canonicalize().map_err(StorageError::Io)?;
        Ok(Self { git, root })
    }

    /// The real target and its path relative to the root, guarded.
    pub fn resolve_for_write(&self, rel: &Path) -> Result<(PathBuf, PathBuf), StorageError> {
        resolve_for_write(&self.root, rel)
    }

    /// The real path of an existing file or directory, guarded.
    pub fn resolve_safe(&self, rel: &Path) -> Result<PathBuf, StorageError> {
        resolve_safe(&self.root, rel)
    }

    /// Lexical guard only (the path may be gone). '/'-joined, "" for the root.
    pub fn check_path(&self, rel: &Path) -> Result<String, StorageError> {
        let abs = lexical(&self.root, rel)?;
        let rel = abs
            .strip_prefix(&self.root)
            .map_err(|_| StorageError::Outside)?;
        Ok(rel.to_string_lossy().into_owned())
    }

    /// The last `limit` commits touching `rel` ("" = any): fields end `\x1f`, records `\x1e`.
    pub fn log(&self, limit: u32, rel: &str) -> Result<String, StorageError> {
        let count = format!("-n{limit}");
        let mut args = vec!["log", &count, "--format=%H%x1f%an%x1f%ae%x1f%aI%x1f%s%x1e"];
        if !rel.is_empty() {
            args.extend(["--", rel]);
        }
        self.git.output(&args)
    }

    /// The full id of the checked-out commit.
    pub fn head(&self) -> Result<String, StorageError> {
        self.git.output(&["rev-parse", "--verify", "HEAD"])
    }

    pub fn shared(&self) -> Result<bool, StorageError> {
        let origin = self.git.call(&["config", "--get", "remote.origin.url"])?;
        Ok(origin.status.success())
    }

    /// true without origin; else `ls-remote --heads origin` succeeded.
    pub fn origin_reachable(&self) -> Result<bool, StorageError> {
        Ok(!self.shared()?
            || self
                .git
                .call(&["ls-remote", "--heads", "origin"])?
                .status
                .success())
    }

    pub fn add(&self, rel: &Path) -> Result<(), StorageError> {
        self.on_path(&["add"], rel)
    }

    pub fn remove(&self, rel: &Path) -> Result<(), StorageError> {
        self.on_path(&["rm", "-q"], rel)
    }

    fn on_path(&self, command: &[&str], rel: &Path) -> Result<(), StorageError> {
        let mut args: Vec<&OsStr> = command.iter().map(OsStr::new).collect();
        args.extend([OsStr::new("--"), rel.as_os_str()]);
        if self.git.run(&args)?.status.success() {
            Ok(())
        } else {
            Err(StorageError::Git)
        }
    }

    /// Runs `change` on the clean file `rel`; if it fails, puts that one path back,
    /// on disk and in the index, as it was.
    pub fn restoring<T, E: From<StorageError>>(
        &self,
        abs: &Path,
        rel: &Path,
        change: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let before = match fs::read(abs) {
            Ok(bytes) => {
                let mode = fs::metadata(abs).map_err(StorageError::Io)?.permissions();
                Some((bytes, mode))
            }
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(StorageError::Io(e).into()),
        };
        let new_dirs: Vec<&Path> = abs
            .ancestors()
            .skip(1)
            .take_while(|dir| !dir.exists())
            .collect();
        change().map_err(|error| {
            // The tree was clean, so the index entry to go back to is the one in HEAD.
            let index = self.on_path(&["reset", "-q"], rel);
            let file = match before {
                Some((bytes, mode)) => put_back(abs, &bytes, mode),
                None => match fs::remove_file(abs) {
                    Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
                    _ => {
                        for dir in new_dirs {
                            // Fails, rightly, if something else is in it by now.
                            let _ = fs::remove_dir(dir);
                        }
                        Ok(())
                    }
                },
            };
            if index.is_ok() && file.is_ok() {
                error
            } else {
                StorageError::Restore.into()
            }
        })
    }

    /// Commits what is staged. `None` if nothing is.
    pub fn commit(&self, message: &str, author: &str) -> Result<Option<String>, StorageError> {
        match self
            .git
            .call(&["diff", "--cached", "--quiet"])?
            .status
            .code()
        {
            Some(0) => return Ok(None),
            Some(1) => {}
            _ => return Err(StorageError::Git),
        }
        self.git
            .output(&["commit", "-q", "-m", message, "--author", author])?;
        self.git
            .output(&["rev-parse", "--verify", "HEAD"])
            .map(Some)
    }

    /// The full id of the commit `hex` names, if it names one.
    pub fn commit_id(&self, hex: &str) -> Result<Option<String>, StorageError> {
        if !(7..=40).contains(&hex.len())
            || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Ok(None);
        }
        let spec = format!("{hex}^{{commit}}");
        let output = self
            .git
            .call(&["rev-parse", "--verify", "--quiet", &spec])?;
        if !output.status.success() {
            return Ok(None);
        }
        let sha = String::from_utf8(output.stdout).map_err(|_| StorageError::Git)?;
        let sha = sha.trim_end_matches('\n');
        Ok((!sha.is_empty()).then(|| sha.into()))
    }

    /// `sha` must come from `commit_id`.
    pub fn subject(&self, sha: &str) -> Result<String, StorageError> {
        self.git.output(&["log", "-1", "--format=%s", sha])
    }

    /// Every path `sha` changed. `sha` must come from `commit_id`.
    pub fn changed_paths(&self, sha: &str) -> Result<Vec<String>, StorageError> {
        let paths = self.git.output(&[
            "diff-tree",
            "-r",
            "--root",
            "--no-commit-id",
            "--name-only",
            "--no-renames",
            "-z",
            sha,
        ])?;
        Ok(paths.split_terminator('\0').map(String::from).collect())
    }

    /// `revert --no-commit`; on failure runs `undo_revert` and returns false.
    /// `sha` must come from `commit_id`.
    pub fn revert_staged(&self, sha: &str) -> Result<bool, StorageError> {
        let revert = self.git.call(&["revert", "--no-commit", sha])?;
        if revert.status.success() {
            return Ok(true);
        }
        self.undo_revert()?;
        Ok(false)
    }

    /// Back to the clean tree; `Restore` if it is not clean afterwards.
    pub fn undo_revert(&self) -> Result<(), StorageError> {
        // Fails when git recorded nothing to abort; the status check decides.
        let _ = self.git.call(&["revert", "--abort"]);
        self.check_clean().map_err(|_| StorageError::Restore)
    }

    pub fn quit_revert(&self) {
        let _ = self.git.call(&["revert", "--quit"]);
    }

    /// Names in `tickets/` now (missing = none, non-UTF-8 skipped) and of every file
    /// ever added there.
    pub fn ticket_names(&self) -> Result<Vec<String>, StorageError> {
        let mut names = Vec::new();
        match fs::read_dir(self.root.join("tickets")) {
            Ok(items) => {
                for item in items {
                    let name = item.map_err(StorageError::Io)?.file_name();
                    names.extend(name.into_string());
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(StorageError::Io(e)),
        }
        let log = [
            "log",
            "--format=",
            "--name-only",
            "--diff-filter=A",
            "--",
            "tickets/",
        ];
        let added = self.git.output(&log)?;
        names.extend(
            added
                .lines()
                .filter_map(|line| line.rsplit('/').next())
                .map(String::from),
        );
        Ok(names)
    }

    /// Every path under `dir` that history ever added, deleted ones included.
    pub fn added_paths(&self, dir: &str) -> Result<Vec<String>, StorageError> {
        let dir = format!("{dir}/");
        let log = [
            "log",
            "--format=",
            "--name-only",
            "--no-renames",
            "--diff-filter=A",
            "--",
            &dir,
        ];
        let added = self.git.output(&log)?;
        Ok(added
            .lines()
            .filter(|line| !line.is_empty())
            .map(String::from)
            .collect())
    }

    /// Pulls origin into a clean tree under the lock; no origin = no-op. Never commits.
    pub fn refresh(&self) -> Result<(), StorageError> {
        let _lock = self.lock()?;
        if !self.shared()? {
            return Ok(());
        }
        self.check_clean()?;
        self.pull(&self.branch_ref()?)
    }

    /// Runs `op` on a clean, locked, up to date repo and pushes what it committed.
    /// `op` also returns the commit it made, if any.
    pub fn sync<T, E: From<StorageError>>(
        &self,
        mut op: impl FnMut() -> Result<(T, Option<String>), E>,
    ) -> Result<T, E> {
        let _lock = self.lock()?; // released on drop
        self.check_clean()?;
        if !self.shared()? {
            return op().map(|(result, _)| result);
        }
        let head = self.branch_ref()?;
        let head = head.as_str();
        let branch = head.strip_prefix("refs/heads/").ok_or(StorageError::Git)?;
        let refspec = format!("HEAD:{head}");
        let range = format!("refs/remotes/origin/{branch}..HEAD");
        self.pull(head)?;
        for _ in 0..PUSH_ATTEMPTS {
            let tip = self.git.output(&["rev-parse", "--verify", "HEAD"])?;
            let (result, made) = op()?;
            let ahead = self.git.output(&["rev-list", "--count", &range]);
            // No `-q`: it hides the `=` line of a push that published nothing.
            let push = ahead.and_then(|ahead| match ahead.as_str() {
                "0" => Ok(None),
                _ => self
                    .git
                    .call(&["push", "--porcelain", "origin", &refspec])
                    .map(Some),
            });
            let push = match push {
                Ok(Some(push))
                    if !push.status.success() || (made.is_some() && up_to_date(&push.stdout)) =>
                {
                    Ok(push)
                }
                Err(error) => Err(error),
                Ok(_) => return Ok(result),
            };
            if let Some(made) = made {
                self.roll_back(&made, &tip)?;
            }
            let push = push?;
            let rejected = up_to_date(&push.stdout)
                || String::from_utf8_lossy(&push.stdout).lines().any(|line| {
                    line.starts_with('!')
                        && (line.contains("[rejected]") || line.contains("[remote rejected]"))
                });
            if !rejected {
                return Err(StorageError::Unreachable.into());
            }
            // An edit that survived the reset would make `pull` fail as if origin were down.
            self.check_clean()?;
            self.pull(head)?;
        }
        Err(StorageError::Busy.into())
    }

    /// Like `sync`, but only on `branch` with nothing unpublished, and says whether the
    /// commit is known to have reached origin.
    pub fn transact<T, E: From<StorageError>>(
        &self,
        branch: &str,
        mut op: impl FnMut() -> Result<(T, Option<String>), E>,
    ) -> Result<(T, Landed), E> {
        let _lock = self.lock()?; // released on drop
        self.check_clean()?;
        if !self.shared()? {
            return op().map(|(result, _)| (result, Landed::Confirmed));
        }
        let head = self.branch_ref()?;
        let head = head.as_str();
        if head.strip_prefix("refs/heads/") != Some(branch) {
            return Err(StorageError::WrongBranch.into());
        }
        let refspec = format!("HEAD:{head}");
        let tracking = format!("refs/remotes/origin/{branch}");
        let range = format!("{tracking}..HEAD");
        self.pull(head)?;
        if self.git.output(&["rev-list", "--count", &range])? != "0" {
            return Err(StorageError::Unpublished.into());
        }
        for _ in 0..PUSH_ATTEMPTS {
            let tip = self.git.output(&["rev-parse", "--verify", "HEAD"])?;
            let (result, made) = op()?;
            let Some(made) = made else {
                return Ok((result, Landed::Confirmed));
            };
            let push = self
                .git
                .call(&["push", "--porcelain", "-q", "origin", &refspec]);
            // From here on the commit exists: nothing returns early without `roll_back`.
            let push = match push {
                Ok(push) => push,
                Err(error) => {
                    self.roll_back(&made, &tip)?;
                    return Err(error.into());
                }
            };
            if push.status.success() {
                let landed = self.confirm(&made, head, &tracking);
                if matches!(landed, Landed::Unknown) {
                    // A failed rollback must not hide the outcome.
                    let _ = self.roll_back(&made, &tip);
                }
                return Ok((result, landed));
            }
            if !self.succeeds(&["fetch", "-q", "origin", head]) {
                self.roll_back(&made, &tip)?;
                return Ok((result, Landed::Unknown));
            }
            // Only the response was lost: the commit is on origin.
            if self.succeeds(&["merge-base", "--is-ancestor", &made, &tracking]) {
                return Ok((result, Landed::Confirmed));
            }
            self.roll_back(&made, &tip)?;
            if self.git.output(&["rev-parse", "--verify", &tracking])? == tip {
                return Err(StorageError::PushRefused.into());
            }
            // Origin moved: run `op` again on the new tip.
            self.check_clean()?;
            self.pull(head)?;
        }
        Err(StorageError::Busy.into())
    }

    /// Whether the pushed commit `made` can be seen on origin.
    fn confirm(&self, made: &str, head: &str, tracking: &str) -> Landed {
        if !self.succeeds(&["fetch", "-q", "origin", head]) {
            return Landed::Pending;
        }
        if self.succeeds(&["merge-base", "--is-ancestor", made, tracking]) {
            Landed::Confirmed
        } else {
            Landed::Unknown
        }
    }

    fn succeeds(&self, args: &[&str]) -> bool {
        self.git.call(args).is_ok_and(|out| out.status.success())
    }

    /// The full ref HEAD is on.
    fn branch_ref(&self) -> Result<String, StorageError> {
        let head = self.git.call(&["symbolic-ref", "-q", "HEAD"])?;
        if !head.status.success() {
            return Err(StorageError::Detached);
        }
        // Full ref names: a branch may be called `+x`, which is a forced refspec when bare.
        let head = String::from_utf8(head.stdout).map_err(|_| StorageError::Git)?;
        Ok(head.trim_end_matches('\n').into())
    }

    /// Resets only our own commit: HEAD is still `made`, and it sits directly on `tip`.
    /// `Kept` if it does not, or if git cannot say or do so.
    fn roll_back(&self, made: &str, tip: &str) -> Result<(), StorageError> {
        let reset = || -> Result<bool, StorageError> {
            let head = self.git.output(&["rev-parse", "--verify", "HEAD"])?;
            let parent = self
                .git
                .output(&["rev-parse", "--verify", &format!("{made}^")])?;
            // `--keep` refuses, rather than overwrites, an edit made since the commit.
            Ok(head == made
                && parent == tip
                && self
                    .git
                    .call(&["reset", "-q", "--keep", tip])?
                    .status
                    .success())
        };
        match reset() {
            Ok(true) => Ok(()),
            _ => Err(StorageError::Kept),
        }
    }

    /// Excludes other `hive` processes (and threads) from this repo.
    pub(crate) fn lock(&self) -> Result<File, StorageError> {
        let path = self.git.output(&["rev-parse", "--git-path", "hive.lock"])?;
        let file = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.root.join(path))
            .map_err(StorageError::Io)?;
        file.lock().map_err(StorageError::Io)?;
        Ok(file)
    }

    pub(crate) fn check_clean(&self) -> Result<(), StorageError> {
        // First, so `pull` below never runs `rebase --abort` on someone else's rebase.
        for state in ["rebase-merge", "rebase-apply"] {
            let path = self.git.output(&["rev-parse", "--git-path", state])?;
            if fs::exists(self.root.join(path)).map_err(StorageError::Io)? {
                return Err(StorageError::Rebasing);
            }
        }
        let status = ["status", "--porcelain", "-z", "--untracked-files=all"];
        if self.git.output(&status)?.is_empty() {
            Ok(())
        } else {
            Err(StorageError::Dirty)
        }
    }

    fn pull(&self, head: &str) -> Result<(), StorageError> {
        let pull = ["pull", "-q", "--rebase", "origin", head];
        if self.git.call(&pull)?.status.success() {
            return Ok(());
        }
        // As v1: there is a rebase to abort only if the pull conflicted.
        if self.git.call(&["rebase", "--abort"])?.status.success() {
            Err(StorageError::Diverged)
        } else {
            Err(StorageError::Unreachable)
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
