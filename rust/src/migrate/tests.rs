use std::path::Path;
use std::process::Command;

use sha2::{Digest, Sha256};

use super::*;
use crate::storage::tests::{real_git, shared};

fn git_bytes(dir: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new(real_git())
        .args(["-c", "user.name=Bob", "-c", "user.email=bob@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    out.stdout
}

fn commit(dir: &Path) {
    git_bytes(dir, &["add", "-A"]);
    git_bytes(dir, &["commit", "-qm", "change"]);
}

fn put(dir: &Path, rel: &str, text: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn main_git(root: &Path) -> Git {
    Git {
        program: real_git().into(),
        root: root.into(),
    }
}

fn file(path: &str, text: &str) -> Tracked {
    Tracked {
        path: path.into(),
        mode: "100644".into(),
        bytes: text.as_bytes().to_vec(),
    }
}

#[test]
fn mig_g1_source_version_reads_the_marker() {
    let s = shared();
    let git = main_git(&s.local);
    let version = || source_version(&git, "HEAD");
    assert_eq!(version().unwrap(), 1);
    for good in ["{\"schema_version\":2}", "{\"schema_version\":2}\n"] {
        put(&s.local, "schema.json", good);
        commit(&s.local);
        assert_eq!(version().unwrap(), 2, "{good:?}");
    }
    let refused = |what: &str| {
        commit(&s.local);
        assert_eq!(version().unwrap_err().to_string(), UNSUPPORTED, "{what}");
    };
    for bad in [
        "{\"schema_version\":3}",
        "[2]",
        "{\"schema_version\":2,\"x\":1}",
        "{\"schema_version\":\"2\"}",
        "nope",
    ] {
        put(&s.local, "schema.json", bad);
        refused(bad);
    }
    let marker = s.local.join("schema.json");
    std::fs::remove_file(&marker).unwrap();
    std::os::unix::fs::symlink("project.md", &marker).unwrap();
    refused("symlink");
    std::fs::remove_file(&marker).unwrap();
    put(&s.local, "schema.json/x", "{}");
    refused("directory");
}

#[test]
fn mig_g1_transform_converts_records_and_keeps_the_rest() {
    let files = [
        file("claims/rollbar-7.md", "---\nitem: 7\n---\n"),
        file(
            "decisions/0001-use-git.md",
            "---\ntitle: \"Use git\"\nstatus: accepted\n---\n\n# Use git\n",
        ),
        file(
            "decisions/0002-keep-v1-statuses.md",
            "# Keep v1 statuses\n\nBody.\n",
        ),
        file("project.md", "---\nticket_key: \"HIVE\"\n---\n"),
        file(
            "tickets/HIVE-001.md",
            "---\ntitle: \"First ticket\"\nstatus: todo\nassignee: \"\"\nlinks: []\n---\n\n# HIVE-001: First ticket\n",
        ),
        file("tickets/README.md", "# Tickets\n"),
    ];
    let out = transform(&files, 1);
    let written = |path: &str| std::str::from_utf8(&out.writes[path]).unwrap();
    assert_eq!(
        written("tickets/HIVE-001.md"),
        "---\ntitle: \"First ticket\"\nstatus: todo\nassignee: \"\"\nlinks: []\nid: \"HIVE-001\"\nsummary: \"First ticket\"\n---\n\n# HIVE-001: First ticket\n"
    );
    assert_eq!(
        written("decisions/0002-keep-v1-statuses.md"),
        "---\nid: \"0002-keep-v1-statuses\"\ntitle: \"Keep v1 statuses\"\nsummary: \"Keep v1 statuses\"\nstatus: \"active\"\n---\n# Keep v1 statuses\n\nBody.\n"
    );
    assert_eq!(
        written("decisions/0001-use-git.md"),
        "---\ntitle: \"Use git\"\nstatus: accepted\nid: \"0001-use-git\"\nsummary: \"Use git\"\n---\n\n# Use git\n"
    );
    for path in ["tickets/README.md", "claims/rollbar-7.md", "project.md"] {
        assert!(!out.writes.contains_key(path), "{path}");
    }
    for (path, _) in SEED {
        assert!(out.writes.contains_key(path), "{path}");
    }
    assert!(out.conflicts.is_empty() && out.removes.is_empty());

    let target = target_files(&files, &out);
    let again = transform(&target, 2);
    assert!(again.writes.is_empty() && again.removes.is_empty());

    let v2 = transform(&files, 2);
    assert!(SEED.iter().all(|(path, _)| !v2.writes.contains_key(*path)));
    let taken = transform(&[file("AGENTS.md", "mine\n")], 1);
    assert_eq!(taken.conflicts, ["AGENTS.md"]);
    assert!(!taken.writes.contains_key("AGENTS.md"));
}

#[test]
fn mig_g1_malformed_records_get_path_diagnostics() {
    let long = "a".repeat(RECORD_LIMIT as usize + 1);
    let mut link = file("decisions/link.md", "project.md");
    link.mode = "120000".into();
    let files = [
        file("decisions/yaml.md", "---\ntitle: [\n---\n"),
        file("decisions/crlf.md", "# A\r\n"),
        file("decisions/long.md", &long),
        link,
        file("tickets/bare.md", "# Bare\n"),
    ];
    let out = transform(&files, 2);
    assert!(out.writes.is_empty());
    for t in &files {
        assert!(
            out.records
                .iter()
                .any(|r| r.path == t.path && r.disposition == "unresolved"),
            "{}: {:?}",
            t.path,
            out.records
        );
    }

    let s = shared();
    let record = "---\nid: \"x\"\ntitle: \"t\"\n---\n";
    put(&s.local, "decisions/a.md", record);
    put(&s.local, "decisions/b.md", record);
    put(
        &s.local,
        "tickets/T-1.md",
        "---\ntitle: \"t\"\nlinks: [\"specs/missing.md\"]\n---\n",
    );
    commit(&s.local);
    let state = s.tmp.path().join("state");
    let author = Author {
        name: "Ann".into(),
        email: "ann@example.com".into(),
    };
    let site = Site {
        git: real_git().into(),
        ctx: &s.local,
        state_dir: &state,
        project_id: "8caa9d62-963a-4d9b-8f13-16b7f10c7b80",
        branch: "main",
        author: &author,
    };
    let plan = run(&site, Mode::DryRun).unwrap();
    for path in ["decisions/b.md", "tickets/T-1.md"] {
        assert!(
            plan["records"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["path"] == path && r["disposition"] == "unresolved"),
            "{path}: {plan}"
        );
    }
    assert!(!state.exists());
    let worktrees = git_bytes(&s.local, &["worktree", "list", "--porcelain"]);
    assert!(!String::from_utf8(worktrees).unwrap().contains(STAGE_PREFIX));
}

#[test]
fn mig_g1_digest_recomputes_from_git() {
    let s = shared();
    let listing = git_bytes(&s.local, &["ls-tree", "-r", "-z", "--full-tree", "HEAD"]);
    let hex = |bytes: &[u8]| -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };
    let mut lines: Vec<(String, String)> = String::from_utf8(listing)
        .unwrap()
        .split_terminator('\0')
        .map(|entry| {
            let (meta, path) = entry.split_once('\t').unwrap();
            let sha = meta.split(' ').nth(2).unwrap();
            let bytes = git_bytes(&s.local, &["cat-file", "blob", sha]);
            (path.to_owned(), hex(&bytes))
        })
        .collect();
    lines.sort();
    let text: String = lines.iter().map(|(p, h)| format!("{p}\0{h}\n")).collect();
    let files = tree_files(&main_git(&s.local), "HEAD").unwrap();
    assert_eq!(digest(&files), hex(text.as_bytes()));
}
