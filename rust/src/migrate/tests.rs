use std::path::Path;
use std::process::Command;

use sha2::{Digest, Sha256};

use super::*;
use crate::machine::{Event, TicketStatus};
use crate::storage::tests::{Shared, calls, instrumented_git, real_git, shared, write_script};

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

/// Dry-run then apply on `s` with `program` as git.
fn dry_run_and_apply(s: &Shared, program: &Path) -> Result<serde_json::Value, DomainError> {
    let state = s.tmp.path().join("state");
    let author = Author {
        name: "Ann".into(),
        email: "ann@example.com".into(),
    };
    let mut site = Site {
        git: real_git().into(),
        ctx: &s.local,
        state_dir: &state,
        project_id: "8caa9d62-963a-4d9b-8f13-16b7f10c7b80",
        branch: "main",
        author: &author,
    };
    let id = run(&site, Mode::DryRun).unwrap()["plan_id"]
        .as_str()
        .unwrap()
        .to_owned();
    site.git = program.into();
    run(&site, Mode::Apply(id))
}

fn origin_refs(s: &Shared) -> String {
    let refs = git_bytes(&s.local, &["ls-remote", "--heads", "origin"]);
    String::from_utf8(refs).unwrap()
}

#[test]
fn mig_g7_a_runnable_command_does_not_block() {
    let s = shared();
    put(
        &s.local,
        "commands/lint.yaml",
        "schema_version: 1\nid: \"lint\"\nexecutable: \"/usr/bin/true\"\nargv: []\ntimeout_seconds: 5\nmax_output_bytes: 4096\nallowed_stages: []\n",
    );
    put(&s.local, "commands/broken.yaml", "id: broken\n");
    commit(&s.local);
    let repo = ContextRepo::new(main_git(&s.local)).unwrap();
    let paths: Vec<_> = diagnostics(&repo)
        .into_iter()
        .filter_map(|d| match d {
            Diagnostic::Invalid { path, .. } => Some(path),
            _ => None,
        })
        .collect();
    assert_eq!(paths, ["commands/broken.yaml"]);
}

#[test]
fn mig_g3_injected_errors_block_publishing() {
    let s = shared();
    put(&s.local, "decisions/bad.md", "---\ntitle: [\n---\n");
    put(
        &s.local,
        "tickets/T-1.md",
        "---\ntitle: \"t\"\nlinks: [\"specs/missing.md\"]\n---\n",
    );
    commit(&s.local);
    git_bytes(&s.local, &["push", "-q", "origin", "main"]);
    let before = origin_refs(&s);
    let error = dry_run_and_apply(&s, &real_git()).unwrap_err().to_string();
    for path in ["decisions/bad.md", "tickets/T-1.md"] {
        assert!(error.contains(path), "{path}: {error}");
    }
    assert_eq!(origin_refs(&s), before);
    assert!(!before.contains("refs/heads/hive/"));
}

#[test]
fn mig_g3_moved_source_aborts_publishing() {
    let s = shared();
    let tmp = s.tmp.path();
    let wrapper = tmp.join("git-moving");
    let script = format!(
        "#!/bin/sh\nif [ \"${{7-}}\" = ls-remote ] && [ ! -e '{tmp}/moved' ]; then\ncase \"$*\" in *refs/heads/main*)\n\
         touch '{tmp}/moved'\n(\nset -e\n'{git}' clone -q \"$('{git}' config --get remote.origin.url)\" '{tmp}/late'\ncd '{tmp}/late'\n\
         mkdir notes\necho late > notes/late.md\n'{git}' add -A\n\
         '{git}' -c user.name=Bob -c user.email=bob@example.com -c commit.gpgsign=false commit -qm late\n\
         '{git}' push -q origin HEAD:main\n) >/dev/null 2>&1 || exit 99\n;;\nesac\nfi\nexec '{git}' \"$@\"\n",
        tmp = tmp.display(),
        git = real_git().display(),
    );
    write_script(&wrapper, &script);
    let error = dry_run_and_apply(&s, &wrapper).unwrap_err().to_string();
    assert!(error.contains("origin moved since approval"), "{error}");
    assert!(tmp.join("late").exists());
    assert!(!origin_refs(&s).contains("refs/heads/hive/"));
}

#[test]
fn mig_g3_pushes_are_plain() {
    let s = shared();
    let tools = s.tmp.path().join("tools");
    std::fs::create_dir(&tools).unwrap();
    let log = tools.join("log");
    let program = instrumented_git(&tools, &log, "");
    dry_run_and_apply(&s, &program).unwrap();
    let pushes: Vec<_> = calls(&log)
        .into_iter()
        .filter(|(_, argv)| argv[6] == b"push")
        .collect();
    assert_eq!(pushes.len(), 1);
    for arg in &pushes[0].1 {
        let forced = ["--force", "-f", "--mirror", "+"]
            .iter()
            .any(|p| arg.starts_with(p.as_bytes()));
        assert!(!forced, "{:?}", String::from_utf8_lossy(arg));
    }
}

#[test]
fn mig_g5_run_records_block_and_are_not_replayed() {
    let s = shared();
    let run_md = "---\nstatus: active\n---\n# Run\n";
    put(&s.local, "runs/r1/run.md", run_md);
    put(
        &s.local,
        "tickets/T-2.md",
        "---\ntitle: \"t\"\nstatus: todo\nactive_run: \"r2\"\n---\n",
    );
    commit(&s.local);
    git_bytes(&s.local, &["push", "-q", "origin", "main"]);
    let state = s.tmp.path().join("state");
    let id = "8caa9d62-963a-4d9b-8f13-16b7f10c7b80";
    // A closed run in the local journal neither blocks nor gets rewritten.
    crate::journal::Journal::open(&state, id, &[&s.local])
        .unwrap()
        .transact(|_| {
            Ok(vec![
                Event::TicketMoved {
                    ticket: "T-3".into(),
                    to: TicketStatus::Ready,
                },
                Event::RunStarted {
                    run: "r3".into(),
                    ticket: "T-3".into(),
                    stage: "01-intake".into(),
                    workflow: "wf".into(),
                    owner: "o".into(),
                    expires: None,
                },
                Event::Transition {
                    run: "r3".into(),
                    rev: 1,
                    to_stage: "01-intake".into(),
                    run_status: RunStatus::Abandoned,
                },
            ])
        })
        .unwrap();
    let journal = state.join(id).join("journal.jsonl");
    let events = std::fs::read(&journal).unwrap();
    assert!(!events.is_empty());
    let author = Author {
        name: "Ann".into(),
        email: "ann@example.com".into(),
    };
    let site = Site {
        git: real_git().into(),
        ctx: &s.local,
        state_dir: &state,
        project_id: id,
        branch: "main",
        author: &author,
    };
    let plan = run(&site, Mode::DryRun).unwrap();
    assert_eq!(plan["open_runs"], serde_json::json!(["r1", "r2"]), "{plan}");
    assert_eq!(
        run(&site, Mode::Status).unwrap()["open_runs"],
        serde_json::json!(["r1", "r2"])
    );
    let blocked = run(&site, Mode::Apply(plan["plan_id"].as_str().unwrap().into())).unwrap_err();
    assert!(
        blocked
            .to_string()
            .contains("open runs block migration: r1, r2"),
        "{blocked}"
    );

    put(
        &s.local,
        "runs/r1/run.md",
        "---\nstatus: complete\n---\n# Run\n",
    );
    put(
        &s.local,
        "tickets/T-2.md",
        "---\ntitle: \"t\"\nstatus: todo\n---\n",
    );
    commit(&s.local);
    git_bytes(&s.local, &["push", "-q", "origin", "main"]);
    let plan = run(&site, Mode::DryRun).unwrap();
    assert_eq!(plan["open_runs"], serde_json::json!([]), "{plan}");
    let published = run(&site, Mode::Apply(plan["plan_id"].as_str().unwrap().into())).unwrap();
    let actions = published["required_actions"].to_string();
    assert!(
        actions.contains(
            "protect main before migrating, because release 0.1.0 cannot refuse a migrated context"
        ),
        "{actions}"
    );
    assert!(!actions.contains("HIVE-034"), "{actions}");
    let commit_sha = published["commit"].as_str().unwrap();
    let kept = git_bytes(&s.local, &["show", &format!("{commit_sha}:runs/r1/run.md")]);
    assert_eq!(kept, "---\nstatus: complete\n---\n# Run\n".as_bytes());
    assert_eq!(
        run(&site, Mode::Status).unwrap()["open_runs"],
        serde_json::json!([])
    );
    assert_eq!(std::fs::read(&journal).unwrap(), events);
}

#[test]
fn mig_g6_rollback_pushes_are_plain() {
    let s = shared();
    let tools = s.tmp.path().join("tools");
    std::fs::create_dir(&tools).unwrap();
    let log = tools.join("log");
    let program = instrumented_git(&tools, &log, "");
    let report = dry_run_and_apply(&s, &program).unwrap();
    let branch = report["branch"].as_str().unwrap();
    git_bytes(&s.local, &["fetch", "-q", "origin", branch]);
    let identity = ["-c", "user.name=Bob", "-c", "user.email=bob@example.com"];
    let merge = [
        "merge",
        "--no-ff",
        "--no-gpg-sign",
        "-qm",
        "m",
        "FETCH_HEAD",
    ];
    git_bytes(&s.local, &[&identity[..], &merge[..]].concat());
    git_bytes(&s.local, &["push", "-q", "origin", "main"]);
    let pushes = || {
        calls(&log)
            .into_iter()
            .map(|(_, argv)| argv)
            .filter(|argv| argv[6] == b"push")
            .collect::<Vec<_>>()
    };
    let before = pushes().len();

    let state = s.tmp.path().join("state");
    let author = Author {
        name: "Ann".into(),
        email: "ann@example.com".into(),
    };
    let site = Site {
        git: program.clone().into(),
        ctx: &s.local,
        state_dir: &state,
        project_id: "8caa9d62-963a-4d9b-8f13-16b7f10c7b80",
        branch: "main",
        author: &author,
    };
    let id = report["plan_id"].as_str().unwrap().into();
    run(&site, Mode::Rollback(id)).unwrap();
    let after = pushes();
    assert_eq!(after.len(), before + 1);
    for arg in &after[before] {
        let forced = ["--force", "-f", "--mirror", "+"]
            .iter()
            .any(|p| arg.starts_with(p.as_bytes()));
        assert!(!forced, "{:?}", String::from_utf8_lossy(arg));
    }
}

#[test]
fn mig_g1_credential_files_are_excluded() {
    let paths = [
        ".git-credentials",
        "a/.PGPASS",
        "certs/x.p12",
        "certs/x.PFX",
        ".aws/credentials",
        "a/.AWS/Credentials",
    ];
    let files = paths.map(|path| file(path, "x"));
    let out = transform(&files, 2);
    for path in paths {
        assert!(out.removes.contains(path), "{path}");
    }
}

#[test]
fn mig_g1_records_are_not_excluded_by_name() {
    let kept = "decisions/id_rsa-rotation.md";
    let dot = "tickets/.env-x.md";
    let files = [
        file(kept, "# Rotate the key\n"),
        file(dot, "---\ntitle: \"t\"\n---\n"),
        file("context/id_rsa-rotation.md", "x"),
    ];
    let out = transform(&files, 2);
    assert!(out.writes.contains_key(kept));
    assert!(!out.writes.contains_key(dot));
    assert_eq!(
        out.removes.iter().collect::<Vec<_>>(),
        ["context/id_rsa-rotation.md"]
    );
    let unresolved = |r: &Disposition| r.path == dot && r.disposition == "unresolved";
    assert!(out.records.iter().any(unresolved), "{:?}", out.records);
}

#[test]
fn mig_g4_unstage_leaves_a_users_worktree() {
    let s = shared();
    let mine = s.tmp.path().join("hive-migrate-mine");
    let unique = s.tmp.path().file_name().unwrap().to_str().unwrap();
    let staged = std::env::temp_dir().join(format!("{STAGE_PREFIX}test{unique}"));
    for dir in [&mine, &staged] {
        let dir = dir.to_str().unwrap();
        git_bytes(
            &s.local,
            &["worktree", "add", "-q", "--detach", dir, "HEAD"],
        );
    }
    unstage_all(&main_git(&s.local));
    assert!(mine.exists());
    assert!(!staged.exists());
}
