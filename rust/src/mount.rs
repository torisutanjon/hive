//! owned by HIVE-032: experimental MCPFS mount (Linux / WSL2).

use std::fs::{self, DirBuilder, File};
use std::io::ErrorKind;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rustix::process::geteuid;
use serde::{Deserialize, Serialize};

use crate::domain::sha256;
use crate::storage::Git;

/// The only supported openai/mcpfs revision. The commit is unsigned.
pub const MCPFS_REV: &str = "48b359f59fb58b7d679594d42dadaa205fd2e62c";

/// mcpfs lists the server's catalog before it mounts.
const MOUNT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum MountError {
    #[error("mounting is experimental; pass --experimental")]
    NotExperimental,
    #[error("hive mount needs Linux or WSL2")]
    UnsupportedHost,
    #[error("cannot open /dev/fuse; FUSE is not available on this host")]
    NoFuse,
    #[error("fusermount3 is not on PATH; install FUSE 3")]
    NoFusermount,
    #[error("the mountpoint is not an existing directory")]
    MountpointNotDir,
    #[error("the mountpoint is a symlink; pass the real directory")]
    MountpointSymlink,
    #[error("the mountpoint is not empty")]
    MountpointNotEmpty,
    #[error("the mountpoint belongs to another user")]
    MountpointForeign,
    #[error("something is already mounted on the mountpoint")]
    AlreadyMounted,
    #[error(
        "no mcpfs checkout; pass --mcpfs-src with openai/mcpfs checked out at {pin}, then run `cargo fetch --locked` in it",
        pin = MCPFS_REV
    )]
    SourceMissing,
    #[error("the mcpfs checkout is at {found}; check out {pin}", pin = MCPFS_REV)]
    SourceRevMismatch { found: String },
    #[error("the mcpfs checkout has local changes; restore a clean checkout of {pin}", pin = MCPFS_REV)]
    SourceDirty,
    #[error(
        "the offline build of mcpfs {pin} failed; run `cargo fetch --locked` in the checkout (the build needs cc, pkg-config and the OpenSSL headers)",
        pin = MCPFS_REV
    )]
    BuildFailed,
    #[error("HIVE_TOKEN: required")]
    NoToken,
    #[error("pass --port or set PORT to the port `hive serve` listens on")]
    NoPort,
    #[error("XDG_RUNTIME_DIR: required, as an absolute path")]
    NoRuntimeDir,
    #[error("cannot read /proc/self/mountinfo")]
    MountTable,
    #[error("cannot store the mount record")]
    RecordFailed,
    #[error("timed out waiting for the mount; check that `hive serve` is running")]
    MountTimeout,
    #[error("mcpfs failed; check that `hive serve` is running on the port and HIVE_TOKEN is valid")]
    MountFailed,
    #[error("not a mount that `hive mount` made for you")]
    NotHiveMount,
    #[error("the mount there is not your Hive mount")]
    ForeignMount,
    #[error("fusermount3 could not unmount it; close the files open in the mount")]
    UnmountFailed,
}

pub struct MountArgs {
    pub experimental: bool,
    pub mcpfs_src: Option<PathBuf>,
    pub port: Option<u16>,
    pub mountpoint: PathBuf,
}

#[derive(Debug)]
struct MountRow {
    mount_id: u64,
    target: PathBuf,
    fstype: String,
    source: String,
    user_id: Option<u32>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    v: u32,
    target: PathBuf,
    mount_id: u64,
}

fn parse_mountinfo(text: &str) -> Vec<MountRow> {
    text.lines().filter_map(mount_row).collect()
}

fn mount_row(line: &str) -> Option<MountRow> {
    let (left, right) = line.split_once(" - ")?;
    let mut left = left.split(' ');
    let mount_id = left.next()?.parse().ok()?;
    let target = PathBuf::from(std::ffi::OsString::from_vec(unescape(left.nth(3)?)));
    let mut right = right.split(' ');
    let fstype = right.next()?.to_owned();
    let source = String::from_utf8_lossy(&unescape(right.next()?)).into_owned();
    let user_id = right
        .next()?
        .split(',')
        .find_map(|option| option.strip_prefix("user_id=")?.parse().ok());
    Some(MountRow {
        mount_id,
        target,
        fstype,
        source,
        user_id,
    })
}

/// The kernel writes space, tab, newline and backslash as `\ooo`.
fn unescape(field: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut rest = field.as_bytes();
    while let Some((&first, tail)) = rest.split_first() {
        let octal = tail
            .get(..3)
            .filter(|_| first == b'\\')
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        out.push(octal.unwrap_or(first));
        rest = match octal {
            Some(_) => &tail[3..],
            None => tail,
        };
    }
    out
}

fn read_rows() -> Result<Vec<MountRow>, MountError> {
    let bytes = fs::read("/proc/self/mountinfo").map_err(|_| MountError::MountTable)?;
    Ok(parse_mountinfo(&String::from_utf8_lossy(&bytes)))
}

/// The canonical mountpoint.
fn check_mountpoint(p: &Path, euid: u32, rows: &[MountRow]) -> Result<PathBuf, MountError> {
    // Drops a trailing slash, which would follow a symlink.
    let p: PathBuf = p.components().collect();
    let meta = fs::symlink_metadata(&p).map_err(|_| MountError::MountpointNotDir)?;
    if meta.is_symlink() {
        return Err(MountError::MountpointSymlink);
    }
    if !meta.is_dir() {
        return Err(MountError::MountpointNotDir);
    }
    if meta.uid() != euid {
        return Err(MountError::MountpointForeign);
    }
    let mut entries = fs::read_dir(&p).map_err(|_| MountError::MountpointNotDir)?;
    if entries.next().is_some() {
        return Err(MountError::MountpointNotEmpty);
    }
    let real = p.canonicalize().map_err(|_| MountError::MountpointNotDir)?;
    if rows.iter().any(|row| row.target == real) {
        return Err(MountError::AlreadyMounted);
    }
    Ok(real)
}

/// Checks the checkout is `pin` and clean, builds it offline, returns the binary.
fn verify_source(dir: &Path, pin: &str) -> Result<PathBuf, MountError> {
    let dir = dir.canonicalize().map_err(|_| MountError::SourceMissing)?;
    if !dir.join(".git").exists() {
        return Err(MountError::SourceMissing);
    }
    let git = Git {
        program: "git".into(),
        root: dir.clone(),
    };
    let found = git
        .output(&["rev-parse", "HEAD"])
        .map_err(|_| MountError::SourceMissing)?;
    if found != pin {
        return Err(MountError::SourceRevMismatch { found });
    }
    let status = git
        .output(&["status", "--porcelain", "--untracked-files=all"])
        .map_err(|_| MountError::SourceDirty)?;
    if !status.is_empty() {
        return Err(MountError::SourceDirty);
    }
    let target = dir.join("target");
    let built = build_command(&dir, &target)
        .status()
        .is_ok_and(|status| status.success());
    let binary = target.join("release/mcpfs-fusefs");
    match built && binary.is_file() {
        true => Ok(binary),
        false => Err(MountError::BuildFailed),
    }
}

/// mcpfs picks its own toolchain; `cargo run` or `cargo test` would force ours on it.
fn build_command(dir: &Path, target: &Path) -> Command {
    let mut command = Command::new("cargo");
    command
        .args(["build", "--locked", "--offline", "--release"])
        .args(["-p", "mcpfs-fusefs", "--manifest-path"])
        .arg(dir.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(target)
        .current_dir(dir)
        .env_remove("RUSTUP_TOOLCHAIN")
        .env_remove("HIVE_TOKEN")
        .env_remove("HIVE_TOKENS")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn runtime_dir() -> Result<PathBuf, MountError> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .ok_or(MountError::NoRuntimeDir)
}

fn records_dir(runtime: &Path) -> PathBuf {
    runtime.join("hive/mounts")
}

fn private_dir(dir: &Path) -> Result<(), MountError> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .and_then(|()| fs::set_permissions(dir, fs::Permissions::from_mode(0o700)))
        .map_err(|_| MountError::RecordFailed)
}

fn record_path(dir: &Path, target: &Path) -> PathBuf {
    let name = sha256(target.as_os_str().as_encoded_bytes());
    dir.join(format!("{name}.json"))
}

fn write_record(dir: &Path, target: &Path, mount_id: u64) -> Result<(), MountError> {
    let record = Record {
        v: 1,
        target: target.into(),
        mount_id,
    };
    let bytes = serde_json::to_vec(&record).map_err(|_| MountError::RecordFailed)?;
    fs::write(record_path(dir, target), bytes).map_err(|_| MountError::RecordFailed)
}

fn remove_record(dir: &Path, target: &Path) -> Result<(), MountError> {
    match fs::remove_file(record_path(dir, target)) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(MountError::RecordFailed),
        _ => Ok(()),
    }
}

fn is_ours(row: &MountRow, euid: u32) -> bool {
    row.source == "mcpfs" && row.fstype.starts_with("fuse") && row.user_id == Some(euid)
}

/// The topmost mount on `target`, which is the one `fusermount3 -u` removes.
fn top<'a>(rows: &'a [MountRow], target: &Path) -> Option<&'a MountRow> {
    rows.iter().rev().find(|row| row.target == target)
}

fn authorize_unmount(
    dir: &Path,
    target: &Path,
    rows: &[MountRow],
    euid: u32,
) -> Result<(), MountError> {
    let record: Record = fs::read(record_path(dir, target))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .filter(|record: &Record| record.v == 1 && record.target == target)
        .ok_or(MountError::NotHiveMount)?;
    let row = top(rows, target)
        .filter(|row| row.mount_id == record.mount_id)
        .ok_or(MountError::NotHiveMount)?;
    match is_ours(row, euid) {
        true => Ok(()),
        false => Err(MountError::ForeignMount),
    }
}

fn check_host() -> Result<(), MountError> {
    if !cfg!(target_os = "linux") {
        return Err(MountError::UnsupportedHost);
    }
    File::options()
        .read(true)
        .write(true)
        .open("/dev/fuse")
        .map_err(|_| MountError::NoFuse)?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let found = std::env::split_paths(&path).any(|dir| {
        fs::metadata(dir.join("fusermount3"))
            .is_ok_and(|meta| meta.is_file() && meta.mode() & 0o111 != 0)
    });
    match found {
        true => Ok(()),
        false => Err(MountError::NoFusermount),
    }
}

/// Runs in the foreground until the filesystem is unmounted.
pub fn mount(args: &MountArgs) -> Result<(), MountError> {
    if !args.experimental {
        return Err(MountError::NotExperimental);
    }
    check_host()?;
    let euid = geteuid().as_raw();
    let target = check_mountpoint(&args.mountpoint, euid, &read_rows()?)?;
    let source = args.mcpfs_src.as_deref().ok_or(MountError::SourceMissing)?;
    let binary = verify_source(source, MCPFS_REV)?;
    let token = std::env::var_os("HIVE_TOKEN")
        .filter(|token| !token.is_empty())
        .ok_or(MountError::NoToken)?;
    let port = args
        .port
        .or_else(|| std::env::var("PORT").ok()?.parse().ok())
        .filter(|port| *port > 0)
        .ok_or(MountError::NoPort)?;
    let records = records_dir(&runtime_dir()?);
    private_dir(&records)?;
    // The build can take minutes.
    let target = check_mountpoint(&target, euid, &read_rows()?)?;

    let mut command = Command::new(binary);
    command
        .arg("mount")
        .arg(format!("http://127.0.0.1:{port}/mcp"))
        .arg(&target)
        .env_remove("HIVE_TOKEN")
        .env_remove("HIVE_TOKENS")
        .env("MCPFS_BEARER_TOKEN", token)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // A proxy would be sent the token in the clear.
    for name in ["http_proxy", "HTTP_PROXY", "all_proxy", "ALL_PROXY"] {
        command.env_remove(name);
    }
    let mut child = command.spawn().map_err(|_| MountError::MountFailed)?;

    let recorded = wait_mounted(&mut child, &target, euid)
        .and_then(|id| write_record(&records, &target, id).map(|()| id));
    let mount_id = match recorded {
        Ok(id) => id,
        Err(error) => {
            stop(&mut child, &target, euid);
            return Err(error);
        }
    };
    println!("mounted; stop with `hive unmount`");

    let status = child.wait().map_err(|_| MountError::MountFailed)?;
    // A mount that outlived mcpfs keeps its record, so `hive unmount` can still remove it.
    if !read_rows()?.iter().any(|row| row.mount_id == mount_id) {
        remove_record(&records, &target)?;
    }
    match status.success() {
        true => Ok(()),
        false => Err(MountError::MountFailed),
    }
}

/// The new mount's id.
fn wait_mounted(child: &mut Child, target: &Path, euid: u32) -> Result<u64, MountError> {
    let started = Instant::now();
    while started.elapsed() < MOUNT_TIMEOUT {
        let rows = read_rows()?;
        if let Some(row) = top(&rows, target).filter(|row| is_ours(row, euid)) {
            return Ok(row.mount_id);
        }
        if !matches!(child.try_wait(), Ok(None)) {
            return Err(MountError::MountFailed);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(MountError::MountTimeout)
}

/// Best effort: kills mcpfs and removes a mount it may have left.
fn stop(child: &mut Child, target: &Path, euid: u32) {
    let _ = child.kill();
    let _ = child.wait();
    let ours = read_rows().is_ok_and(|rows| top(&rows, target).is_some_and(|r| is_ours(r, euid)));
    if ours {
        let _ = fusermount_unmount(target);
    }
}

fn fusermount_unmount(target: &Path) -> Result<(), MountError> {
    Command::new("fusermount3")
        .args(["-u", "--"])
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()
        .filter(|status| status.success())
        .map(|_| ())
        .ok_or(MountError::UnmountFailed)
}

/// Resolves the parent only: a mount whose server died cannot be stat'ed.
fn resolve_target(target: &Path) -> Result<PathBuf, MountError> {
    let Some(name) = target.file_name() else {
        return target.canonicalize().map_err(|_| MountError::NotHiveMount);
    };
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = parent
        .canonicalize()
        .map_err(|_| MountError::NotHiveMount)?;
    Ok(parent.join(name))
}

pub fn unmount(target: &Path) -> Result<(), MountError> {
    let records = records_dir(&runtime_dir()?);
    let target = resolve_target(target)?;
    authorize_unmount(&records, &target, &read_rows()?, geteuid().as_raw())?;
    fusermount_unmount(&target)?;
    remove_record(&records, &target)
}

#[cfg(test)]
mod tests;
