use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::*;

const OURS: &str = "188 143 0:89 / /tmp/x/mnt ro,nosuid,nodev,relatime - fuse mcpfs ro,user_id=1000,group_id=1000,default_permissions";
const FOREIGN: &str =
    "190 143 0:90 / /tmp/y\\040z rw,relatime shared:1 - fuse.mcpfs mcpfs ro,user_id=0,group_id=0";
const SNAP: &str = "55 30 0:40 / /snap/core/1 ro,nodev,relatime shared:2 - fuse.snapfuse snapfuse ro,user_id=1000,group_id=0,allow_other";

fn rows() -> Vec<MountRow> {
    parse_mountinfo(&[OURS, FOREIGN, SNAP, "garbage"].join("\n"))
}

fn euid() -> u32 {
    rustix::process::geteuid().as_raw()
}

#[test]
fn mountinfo_fields_and_escapes() {
    let rows = rows();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].mount_id, 188);
    assert_eq!(rows[0].target, Path::new("/tmp/x/mnt"));
    assert_eq!(
        (rows[0].fstype.as_str(), rows[0].source.as_str()),
        ("fuse", "mcpfs")
    );
    assert_eq!(rows[0].user_id, Some(1000));
    assert_eq!(rows[1].target, Path::new("/tmp/y z"));
    assert_eq!(rows[1].user_id, Some(0));
}

#[test]
fn g2_mountpoint_refusals() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (dir, file, link, full) = (
        root.join("mnt"),
        root.join("file"),
        root.join("link"),
        root.join("full"),
    );
    fs::create_dir(&dir).unwrap();
    fs::create_dir(&full).unwrap();
    fs::write(full.join("a"), "").unwrap();
    fs::write(&file, "").unwrap();
    symlink(&dir, &link).unwrap();
    let check = |p: &Path, uid| check_mountpoint(p, uid, &[]);

    assert_eq!(check(&dir, euid()).unwrap(), dir);
    for link in [link.clone(), link.join("")] {
        assert!(matches!(
            check(&link, euid()),
            Err(MountError::MountpointSymlink)
        ));
    }
    for path in [&file, &root.join("absent")] {
        assert!(matches!(
            check(path, euid()),
            Err(MountError::MountpointNotDir)
        ));
    }
    assert!(matches!(
        check(&dir, euid() + 1),
        Err(MountError::MountpointForeign)
    ));
    assert!(matches!(
        check(&full, euid()),
        Err(MountError::MountpointNotEmpty)
    ));
    let mounted = parse_mountinfo(&OURS.replace("/tmp/x/mnt", dir.to_str().unwrap()));
    assert!(matches!(
        check_mountpoint(&dir, euid(), &mounted),
        Err(MountError::AlreadyMounted)
    ));
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().into()
}

/// A committed checkout; returns it with its HEAD.
fn checkout(files: &[(&str, &str)]) -> (tempfile::TempDir, String) {
    let tmp = tempfile::tempdir().unwrap();
    git(tmp.path(), &["init", "-q"]);
    for (path, text) in files {
        let path = tmp.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    git(tmp.path(), &["add", "-A"]);
    git(tmp.path(), &["commit", "-qm", "seed"]);
    let head = git(tmp.path(), &["rev-parse", "HEAD"]);
    (tmp, head)
}

const PACKAGE: [(&str, &str); 4] = [
    (
        "Cargo.toml",
        "[package]\nname = \"mcpfs-fusefs\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    ),
    (
        "Cargo.lock",
        "version = 4\n\n[[package]]\nname = \"mcpfs-fusefs\"\nversion = \"0.1.0\"\n",
    ),
    ("src/main.rs", "fn main() {}\n"),
    (".gitignore", "target/\n"),
];

#[test]
fn g1_source_refusals_name_the_pin() {
    let empty = tempfile::tempdir().unwrap();
    let missing = verify_source(empty.path(), MCPFS_REV).unwrap_err();
    assert!(matches!(missing, MountError::SourceMissing));

    let (repo, head) = checkout(&[("a", "b")]);
    let mismatch = verify_source(repo.path(), MCPFS_REV).unwrap_err();
    assert!(matches!(&mismatch, MountError::SourceRevMismatch { found } if *found == head));

    let failed = verify_source(repo.path(), &head).unwrap_err();
    assert!(matches!(failed, MountError::BuildFailed));

    fs::write(repo.path().join("stray"), "x").unwrap();
    let dirty = verify_source(repo.path(), &head).unwrap_err();
    assert!(matches!(dirty, MountError::SourceDirty));

    for error in [missing, mismatch, failed, dirty] {
        let text = error.to_string();
        assert!(text.contains(MCPFS_REV), "{text}");
        assert!(!text.contains(repo.path().to_str().unwrap()), "{text}");
    }
}

#[test]
fn g1_a_pinned_clean_checkout_is_built() {
    let (repo, head) = checkout(&PACKAGE);
    let binary = verify_source(repo.path(), &head).unwrap();
    assert!(binary.ends_with("target/release/mcpfs-fusefs"));
    assert!(binary.is_file());
}

#[test]
fn the_build_ignores_an_inherited_toolchain() {
    let command = build_command(Path::new("/src"), Path::new("/src/target"));
    let removed = command
        .get_envs()
        .any(|(name, value)| name == "RUSTUP_TOOLCHAIN" && value.is_none());
    assert!(removed);
}

/// The build runs the checkout's build scripts.
#[test]
fn the_build_never_sees_the_hive_tokens() {
    let command = build_command(Path::new("/src"), Path::new("/src/target"));
    for token in ["HIVE_TOKEN", "HIVE_TOKENS"] {
        let removed = command
            .get_envs()
            .any(|(name, value)| name == token && value.is_none());
        assert!(removed, "{token}");
    }
}

#[test]
fn g6_only_a_recorded_live_own_mount_is_unmounted() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let target = PathBuf::from("/tmp/x/mnt");
    let check = |rows: &[MountRow], uid| authorize_unmount(dir, &target, rows, uid);
    let not_hive = |r| assert!(matches!(r, Err(MountError::NotHiveMount)), "{r:?}");

    not_hive(check(&rows(), 1000)); // no record
    write_record(dir, &target, 188).unwrap();
    check(&rows(), 1000).unwrap();
    not_hive(check(&[], 1000)); // stale: gone
    not_hive(check(&parse_mountinfo(&OURS.replace("188 ", "189 ")), 1000)); // stale: replaced
    let over = parse_mountinfo(&[OURS, &SNAP.replace("/snap/core/1", "/tmp/x/mnt")].join("\n"));
    not_hive(check(&over, 1000)); // something mounted on top
    for rows in [
        rows(),
        parse_mountinfo(&OURS.replace("fuse mcpfs", "tmpfs mcpfs")),
        parse_mountinfo(&OURS.replace("fuse mcpfs", "fuse sshfs")),
    ] {
        let uid = if rows.len() > 1 { 1001 } else { 1000 };
        assert!(matches!(check(&rows, uid), Err(MountError::ForeignMount)));
    }
}
