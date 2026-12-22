//! `install.sh` against a `file://` fake release.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use sha2::{Digest, Sha256};

const ASSET: &str = "hive-x86_64-unknown-linux-musl";

fn sha256(path: &Path) -> String {
    let digest = Sha256::digest(fs::read(path).expect("read"));
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The binary is written by a child shell, so this process never holds it open (ETXTBSY).
fn release(dir: &Path, tag: &str, body: &str, sums_ok: bool) {
    let tag_dir = dir.join(tag);
    fs::create_dir_all(&tag_dir).expect("mkdir");
    let asset = tag_dir.join(ASSET);
    let wrote = Command::new("/bin/sh")
        .args(["-c", r#"printf '%s' "$2" > "$1""#, "sh"])
        .arg(&asset)
        .arg(body)
        .status()
        .expect("sh");
    assert!(wrote.success());
    let hash = if sums_ok {
        sha256(&asset)
    } else {
        "0".repeat(64)
    };
    fs::write(tag_dir.join("SHA256SUMS"), format!("{hash}  {ASSET}\n")).expect("sums");
}

fn fake(tag: &str) -> String {
    format!("#!/bin/sh\necho \"hive {tag}\"\n")
}

fn install(home: &Path, args: &[&str], stdin: Option<&str>) -> Output {
    let mut child = Command::new("/usr/bin/timeout")
        .args(["30", "/bin/sh"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("install.sh"))
        .args(args)
        .env("HOME", home)
        .env("HIVE_BIN_DIR", home.join("bin"))
        .env(
            "HIVE_RELEASE_BASE",
            format!("file://{}", home.join("releases").display()),
        )
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    if let Some(text) = stdin {
        // The installer may exit before the write lands; a broken pipe is fine.
        let _ = child
            .stdin
            .take()
            .expect("stdin")
            .write_all(text.as_bytes());
    }
    child.wait_with_output().expect("wait")
}

fn ok(out: Output) {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn g7_install_update_reject_rollback() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let releases = home.join("releases");
    let hive = home.join("bin/hive");
    let prev = home.join("bin/hive.prev");
    let read = |path: &Path| fs::read_to_string(path).expect("read");
    release(&releases, "v1.0.0", &fake("v1.0.0"), true);
    release(&releases, "v1.1.0", &fake("v1.1.0"), true);
    release(&releases, "v3.0.0", &fake("v3.0.0"), false);

    ok(install(home, &["--version", "v1.0.0"], None));
    assert_eq!(read(&hive), fake("v1.0.0"));

    ok(install(home, &["--version", "v1.1.0"], Some("junk\n")));
    assert_eq!(read(&hive), fake("v1.1.0"));
    assert_eq!(read(&prev), fake("v1.0.0"));

    let bad = install(home, &["--version", "v3.0.0"], None);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("checksum mismatch"));
    assert_eq!(read(&hive), fake("v1.1.0"));
    assert_eq!(read(&prev), fake("v1.0.0"));
    let leftover = fs::read_dir(home.join("bin"))
        .expect("bin")
        .map(|entry| entry.expect("entry").file_name())
        .any(|name| name.to_string_lossy().starts_with(".hive-install."));
    assert!(!leftover);

    ok(install(home, &["--rollback"], None));
    assert_eq!(read(&hive), fake("v1.0.0"));

    // The real binary never replaces itself, even with a newer release on offer.
    let copied = Command::new("/bin/cp")
        .arg(env!("CARGO_BIN_EXE_hive"))
        .arg(&hive)
        .status()
        .expect("cp");
    assert!(copied.success());
    release(&releases, "v9.0.0", &fake("v9.0.0"), true);
    let before = sha256(&hive);
    let help = Command::new(&hive)
        .arg("--help")
        .env("HOME", home)
        .env(
            "HIVE_RELEASE_BASE",
            format!("file://{}", releases.display()),
        )
        .stdin(Stdio::null())
        .output()
        .expect("help");
    ok(help);
    assert_eq!(sha256(&hive), before);
}

#[test]
fn npm_manifest_ships_the_bundled_binary() {
    let text = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("npm/package.json"))
        .expect("read npm/package.json");
    let manifest: serde_json::Value = serde_json::from_str(&text).expect("parse");
    assert_eq!(manifest["name"], "hive-shared-context");
    assert_eq!(manifest["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(manifest["bin"], serde_json::json!({"hive": "hive"}));
    assert_eq!(manifest["files"], serde_json::json!(["hive"]));
    assert_eq!(manifest["os"], serde_json::json!(["linux"]));
    assert_eq!(manifest["cpu"], serde_json::json!(["x64"]));
    assert!(manifest.get("scripts").is_none());
}

#[test]
fn npm_package_page_has_a_readme_and_the_license() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let readme = fs::read_to_string(root.join("npm/README.md")).expect("read npm/README.md");
    assert!(readme.contains("npm install -g hive-shared-context"));
    let license = |path| fs::read(root.join(path)).expect("read license");
    assert_eq!(license("npm/LICENSE"), license("LICENSE"));
}

#[test]
fn readme_documents_the_npm_and_script_installs() {
    let readme = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("README.md"))
        .expect("read README.md");
    assert!(readme.contains("npm install -g hive-shared-context"));
    assert!(readme.contains("releases/latest/download/install.sh"));
    assert!(readme.contains("sh install.sh --version vX.Y.Z"));
    assert!(readme.contains("docs/releasing.md"));
}

#[test]
fn set_version_stamps_all_three_files() {
    const FILES: [&str; 3] = ["Cargo.toml", "Cargo.lock", "npm/package.json"];
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let tmp = tempfile::tempdir().expect("tempdir");
    fs::create_dir(tmp.path().join("npm")).expect("mkdir");
    for file in FILES {
        fs::copy(root.join(file), tmp.path().join(file)).expect("copy");
    }
    let read =
        || FILES.map(|file| fs::read_to_string(tmp.path().join(file)).expect("read staged file"));
    let stamp = |version: &str| {
        Command::new("/bin/sh")
            .arg(root.join(".github/scripts/set-version.sh"))
            .arg(version)
            .current_dir(tmp.path())
            .output()
            .expect("sh")
    };
    let before = read();

    for bad in ["1.2", "1.2.3-x", "1.2.3\nx"] {
        assert!(!stamp(bad).status.success(), "{bad:?}");
        assert_eq!(read(), before, "{bad:?}");
    }

    ok(stamp("9.8.7"));
    for (old, new) in before.iter().zip(read()) {
        assert_eq!(old.lines().count(), new.lines().count());
        let changed: Vec<&str> = old
            .lines()
            .zip(new.lines())
            .filter(|(a, b)| a != b)
            .map(|(_, b)| b)
            .collect();
        assert_eq!(changed.len(), 1, "{changed:?}");
        assert!(changed[0].contains("9.8.7"), "{changed:?}");
    }
}
