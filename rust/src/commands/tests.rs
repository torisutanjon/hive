use std::path::Path;

use std::collections::BTreeSet;

use super::*;
use crate::storage::tests::real_git;
use crate::storage::{ContextRepo, Git};

fn fixture_text(name: &str) -> String {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/fixtures/commands/{name}.yaml"));
    std::fs::read_to_string(path).unwrap()
}

/// A context repo whose `commands/<id>.yaml` holds `text`.
fn repo_with(id: &str, text: &str) -> (tempfile::TempDir, ContextRepo) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("commands")).unwrap();
    std::fs::write(dir.path().join(format!("commands/{id}.yaml")), text).unwrap();
    let repo = ContextRepo::new(Git {
        program: real_git().into_os_string(),
        root: dir.path().into(),
    })
    .unwrap();
    (dir, repo)
}

fn ok_def() -> Def {
    let (_dir, repo) = repo_with("echo", &fixture_text("ok"));
    load(&repo, "echo").unwrap()
}

fn loads(text: &str) -> Result<Def, CommandError> {
    let (_dir, repo) = repo_with("echo", text);
    load(&repo, "echo")
}

fn prepared(def: Def) -> Prepared {
    let root = tempfile::tempdir().unwrap();
    prepare(def, "04-implement", root.path()).unwrap()
}

#[test]
fn rejects_unknown_id() {
    let (_dir, repo) = repo_with("echo", &fixture_text("ok"));
    assert!(matches!(load(&repo, "nope"), Err(CommandError::Unknown)));
    assert!(matches!(
        load(&repo, "../echo"),
        Err(CommandError::Invalid | CommandError::Unknown)
    ));
    // The file's own id must equal the requested one.
    let (_dir, repo) = repo_with("other", &fixture_text("ok"));
    assert!(load(&repo, "other").is_err());
}

#[test]
fn rejects_invalid_yaml_and_unknown_field() {
    assert!(matches!(loads("a: [unclosed"), Err(CommandError::Invalid)));
    assert!(matches!(
        loads(&fixture_text("bad-unknown-field")),
        Err(CommandError::Invalid)
    ));
    let no_schema = fixture_text("ok").replace("schema_version: 1", "schema_version: 2");
    assert!(matches!(loads(&no_schema), Err(CommandError::Invalid)));
}

#[test]
fn rejects_disallowed_stage() {
    let root = tempfile::tempdir().unwrap();
    let err = prepare(ok_def(), "05-review", root.path()).unwrap_err();
    assert!(matches!(err, CommandError::StageNotAllowed));
}

#[test]
fn rejects_dotdot_cwd() {
    let root = tempfile::tempdir().unwrap();
    let (_dir, repo) = repo_with("bad-cwd-dotdot", &fixture_text("bad-cwd-dotdot"));
    let def = load(&repo, "bad-cwd-dotdot").unwrap();
    let err = prepare(def, "04-implement", root.path()).unwrap_err();
    assert!(matches!(err, CommandError::CwdEscapes));
}

#[test]
fn rejects_symlink_cwd_escape() {
    let outside = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), root.path().join("link")).unwrap();
    let mut def = ok_def();
    def.cwd = "link".into();
    let err = prepare(def, "04-implement", root.path()).unwrap_err();
    assert!(matches!(err, CommandError::CwdEscapes));
    // A missing dir and a regular file are refused too, without naming the path.
    std::fs::write(root.path().join("file"), "x").unwrap();
    for cwd in ["missing", "file"] {
        let mut def = ok_def();
        def.cwd = cwd.into();
        let err = prepare(def, "04-implement", root.path()).unwrap_err();
        assert!(matches!(err, CommandError::CwdEscapes));
        assert!(!err.to_string().contains(cwd));
    }
}

#[test]
fn rejects_bad_env_names_and_argv_bounds() {
    assert!(matches!(
        loads(&fixture_text("bad-env-name")),
        Err(CommandError::Invalid)
    ));
    assert!(matches!(
        loads(&fixture_text("bad-argv-nul")),
        Err(CommandError::Invalid)
    ));
    let ok = fixture_text("ok");
    for name in ["HIVE_X", "LD_PRELOAD", "DYLD_X", "1A", ""] {
        let text = ok.replace(r#"["PATH", "HOME"]"#, &format!("[\"{name}\"]"));
        assert!(matches!(loads(&text), Err(CommandError::Invalid)), "{name}");
    }
    let many = vec!["\"a\""; 65].join(",");
    let text = ok.replace(r#"["%s\n", ";"]"#, &format!("[{many}]"));
    assert!(matches!(loads(&text), Err(CommandError::Invalid)));
    let big = "a".repeat(4097);
    let text = ok.replace(r#"["%s\n", ";"]"#, &format!("[\"{big}\"]"));
    assert!(matches!(loads(&text), Err(CommandError::Invalid)));
    for (from, to) in [
        ("timeout_seconds: 5", "timeout_seconds: 0"),
        ("timeout_seconds: 5", "timeout_seconds: 3601"),
        ("max_output_bytes: 1024", "max_output_bytes: 0"),
        ("max_output_bytes: 1024", "max_output_bytes: 16777217"),
        ("executable: /usr/bin/printf", "executable: printf"),
    ] {
        assert!(
            matches!(loads(&ok.replace(from, to)), Err(CommandError::Invalid)),
            "{to}"
        );
    }
}

type Edit = Box<dyn Fn(&mut Def)>;

#[test]
fn hash_changes_per_exec_field() {
    let base = prepared(ok_def()).def_hash;
    let edits: Vec<(&str, Edit)> = vec![
        (
            "executable",
            Box::new(|d| d.executable = "/usr/bin/env".into()),
        ),
        ("argv item 0", Box::new(|d| d.argv[0] = "%s".into())),
        ("argv item 1", Box::new(|d| d.argv[1] = ":".into())),
        ("argv split", Box::new(|d| d.argv = vec!["%s\n;".into()])),
        ("cwd", Box::new(|d| d.cwd = "./".into())),
        ("env name 0", Box::new(|d| d.env[0] = "PWD".into())),
        ("env name 1", Box::new(|d| d.env[1] = "USER".into())),
        ("env added", Box::new(|d| d.env.push("TERM".into()))),
        ("timeout", Box::new(|d| d.timeout_seconds = 6)),
        ("max_output_bytes", Box::new(|d| d.max_output_bytes = 1025)),
        (
            "stages",
            Box::new(|d| d.allowed_stages.push("05-review".into())),
        ),
    ];
    let mut seen = BTreeSet::from([base.clone()]);
    for (what, edit) in edits {
        let mut def = ok_def();
        edit(&mut def);
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join(".")).unwrap();
        let hash = prepare(def, "04-implement", root.path()).unwrap().def_hash;
        assert!(seen.insert(hash), "{what} did not change the hash");
    }
    assert_eq!(base.len(), 64);
}

#[test]
fn result_records_hash() {
    let p = prepared(ok_def());
    assert_eq!(p.def_hash, prepared(ok_def()).def_hash);
    assert_eq!(p.id, "echo");
    assert_eq!(p.timeout, Duration::from_secs(5));
    assert_eq!(p.max_output_bytes, 1024);
    assert!(p.cwd.is_absolute());
    assert_eq!(p.executable, Path::new("/usr/bin/printf"));
}
