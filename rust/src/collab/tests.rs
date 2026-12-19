use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{Changes, OpRequest, Published, publish};
use crate::domain::{self, Author, DomainError, ReadRequest, context};
use crate::storage::tests::{
    Shared, assert_only_plain_pushes, calls, commit_count, commit_file, git, on_push, racing,
    real_git, reject_pushes, shared, write_script,
};
use crate::storage::{ContextRepo, Git, StorageError};

const UNREACHABLE: &str = "can't reach origin; nothing written";

#[derive(Serialize, Deserialize)]
struct State {
    rev: u64,
    epoch: u64,
}

fn author(name: &str) -> Author {
    Author {
        name: name.into(),
        email: "a@example.com".into(),
    }
}

/// Puts `state.json` at rev 0, epoch 1 on origin.
fn seed(s: &Shared) {
    let state = "{\"rev\":0,\"epoch\":1}";
    commit_file(&s.local, "state.json", state, "state");
    git(&s.local, &["push", "-q", "origin", "main"]);
}

/// The toy op: refuses a stale rev or bad epoch against the tip, else writes `rev + 1`.
fn bump(repo: &ContextRepo, input: &State) -> Result<(u64, Changes), DomainError> {
    let path = "state.json".into();
    let tip: State = serde_json::from_str(&domain::read(repo, ReadRequest { path })?.content)
        .map_err(|_| DomainError::Internal)?;
    if input.rev != tip.rev {
        return Err(context("stale revision"));
    }
    if input.epoch != tip.epoch {
        return Err(context("bad epoch"));
    }
    let next = State {
        rev: tip.rev + 1,
        epoch: tip.epoch,
    };
    let bytes = serde_json::to_vec(&next).map_err(|_| DomainError::Internal)?;
    Ok((next.rev, vec![("state.json".into(), bytes)]))
}

/// Writes one new file, whatever the tip holds.
fn touch(name: &str) -> (u64, Changes) {
    (1, vec![(name.into(), b"x".to_vec())])
}

fn run_as(
    repo: &ContextRepo,
    s: &Shared,
    actor: &str,
    branch: &str,
    op_id: &str,
    rev: u64,
    epoch: u64,
) -> Result<Published<u64>, DomainError> {
    let input = State { rev, epoch };
    let actor = author(actor);
    let request = OpRequest {
        branch,
        actor: &actor,
        op: "test.bump",
        op_id,
        input: &input,
    };
    publish(repo, &s.project, None, request, |repo| bump(repo, &input))
}

fn run(s: &Shared, op_id: &str, rev: u64) -> Result<Published<u64>, DomainError> {
    run_as(&s.repo, s, "A", "main", op_id, rev, 1)
}

fn ahead(s: &Shared) -> String {
    git(&s.local, &["rev-list", "--count", "origin/main..HEAD"])
}

fn committed(published: Published<u64>) -> (Option<String>, u64) {
    match published {
        Published::Committed { commit, result, .. } => (commit, result),
        other => panic!("not committed: {other:?}"),
    }
}

#[test]
fn two_repos_on_one_clone_never_overlap_inside_the_op() {
    let s = shared();
    let before = commit_count(&s.origin);
    let spans = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for id in ["one", "two"] {
            let (s_local, project, spans) = (&s.local, &s.project, &spans);
            scope.spawn(move || {
                let repo = ContextRepo::new(Git {
                    program: real_git().into(),
                    root: s_local.clone(),
                })
                .unwrap();
                let actor = author("A");
                let request = OpRequest {
                    branch: "main",
                    actor: &actor,
                    op: "test.bump",
                    op_id: id,
                    input: &id,
                };
                publish(&repo, project, None, request, |_| {
                    let start = Instant::now();
                    std::thread::sleep(Duration::from_millis(300));
                    spans.lock().unwrap().push((start, Instant::now()));
                    Ok(touch(id))
                })
                .unwrap();
            });
        }
    });
    let mut spans = spans.into_inner().unwrap();
    spans.sort();
    assert_eq!(spans.len(), 2);
    assert!(spans[0].1 <= spans[1].0, "the two ops overlapped");
    assert_eq!(commit_count(&s.origin), before + 2);
}

#[test]
fn behind_clone_refuses_bad_actor_stale_rev_bad_epoch_and_reused_op_id() {
    let s = shared();
    seed(&s);
    s.remote_edit("state.json", "{\"rev\":1,\"epoch\":1}");
    let ops = || match std::fs::read_dir(s.local.join("ops")) {
        Ok(dir) => dir.map(|entry| entry.unwrap().file_name()).collect(),
        Err(_) => std::collections::BTreeSet::new(),
    };
    let refuses = |actor: &str, op_id: &str, rev: u64, epoch: u64, text: &str| {
        let tip = git(&s.origin, &["rev-parse", "main"]);
        let files = ops();
        let error = run_as(&s.repo, &s, actor, "main", op_id, rev, epoch).unwrap_err();
        assert_eq!(error.to_string(), text);
        assert_eq!(git(&s.origin, &["rev-parse", "main"]), tip, "{text}");
        assert_eq!(git(&s.local, &["rev-parse", "HEAD"]), tip, "{text}");
        assert_eq!(git(&s.local, &["status", "--porcelain"]), "", "{text}");
        assert_eq!(ops(), files, "{text}");
    };
    let head = git(&s.local, &["rev-parse", "HEAD"]);
    let tip = git(&s.origin, &["rev-parse", "main"]);
    let error = run_as(&s.repo, &s, "", "main", "a", 1, 1).unwrap_err();
    assert_eq!(
        error.to_string(),
        "author name and email must be non-empty, without <, > or line breaks"
    );
    assert_eq!(git(&s.local, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&s.origin, &["rev-parse", "main"]), tip);
    assert_eq!(git(&s.local, &["status", "--porcelain"]), "");
    refuses("A", "a", 0, 1, "stale revision");
    refuses("A", "a", 1, 0, "bad epoch");
    run(&s, "a", 1).unwrap();
    refuses(
        "A",
        "a",
        2,
        1,
        "operation id already used with different input",
    );
}

#[test]
fn one_commit_holds_the_change_and_the_op_record() {
    let s = shared();
    seed(&s);
    let (commit, result) = committed(run(&s, "op-1", 0).unwrap());
    assert_eq!(result, 1);
    assert_eq!(commit, Some(git(&s.origin, &["rev-parse", "main"])));
    let show = ["show", "--name-only", "--format=%an <%ae>|%cn", "main"];
    assert_eq!(
        git(&s.origin, &show),
        "A <a@example.com>|Hive\n\nops/op-1.json\nstate.json"
    );
}

#[test]
fn replay_makes_no_commit_and_no_push() {
    let (s, log) = on_push(|_| String::new());
    seed(&s);
    let first = serde_json::to_value(run(&s, "op-1", 0).unwrap()).unwrap();
    let count = commit_count(&s.origin);
    let pushes = |log: &Path| {
        calls(log)
            .iter()
            .filter(|(_, argv)| argv[6] == b"push")
            .count()
    };
    let pushed = pushes(&log);
    let second = serde_json::to_value(run(&s, "op-1", 0).unwrap()).unwrap();
    assert_eq!(second, first);
    assert_eq!(commit_count(&s.origin), count);
    assert_eq!(pushes(&log), pushed);
}

#[test]
fn race_revalidates_then_reports_busy_after_three_plain_pushes() {
    let (s, log) = racing("race.md");
    let mut validated = 0;
    let actor = author("A");
    let request = OpRequest {
        branch: "main",
        actor: &actor,
        op: "test.bump",
        op_id: "op-1",
        input: &"x",
    };
    let error = publish(&s.repo, &s.project, None, request, |_| {
        validated += 1;
        Ok(touch("mine.md"))
    })
    .unwrap_err();
    assert_eq!(error.to_string(), "origin is busy; try again");
    assert_eq!(validated, 3);
    assert_eq!(ahead(&s), "0");
    assert_only_plain_pushes(&s, &log, 3);
}

#[test]
fn lost_push_with_origin_gone_is_unknown_and_the_replay_finds_it() {
    let (s, _log) = on_push(|tmp| {
        format!(
            "'{git}' \"$@\"; mv '{tmp}/origin.git' '{tmp}/origin.gone'; exit 1",
            git = real_git().display(),
            tmp = tmp.display(),
        )
    });
    seed(&s);
    let published = run(&s, "op-1", 0).unwrap();
    assert!(
        matches!(&published, Published::Unknown { op_id } if op_id == "op-1"),
        "{published:?}"
    );
    assert_eq!(ahead(&s), "0");
    std::fs::rename(s.tmp.path().join("origin.gone"), &s.origin).unwrap();
    let landed = git(&s.origin, &["rev-parse", "main"]);
    let count = commit_count(&s.origin);
    let (commit, result) = committed(run(&s, "op-1", 0).unwrap());
    assert_eq!((commit, result), (Some(landed), 1));
    assert_eq!(commit_count(&s.origin), count);
}

#[test]
fn lost_push_response_is_confirmed_by_a_fetch() {
    let (s, _log) = on_push(|_| format!("'{git}' \"$@\"; exit 1", git = real_git().display()));
    seed(&s);
    let count = commit_count(&s.origin);
    let (commit, _) = committed(run(&s, "op-1", 0).unwrap());
    assert_eq!(commit, Some(git(&s.origin, &["rev-parse", "main"])));
    assert_eq!(commit_count(&s.origin), count + 1);
}

#[test]
fn push_that_cannot_be_confirmed_is_pending() {
    let s = shared();
    seed(&s);
    write_script(
        &s.origin.join("hooks/post-receive"),
        "#!/bin/sh\nmv \"$PWD\" \"$PWD.gone\"\n",
    );
    let published = run(&s, "op-1", 0).unwrap();
    assert!(
        matches!(&published, Published::Pending { op_id } if op_id == "op-1"),
        "{published:?}"
    );
}

#[test]
fn origin_down_is_unreachable_and_writes_nothing() {
    let s = shared();
    seed(&s);
    std::fs::rename(&s.origin, s.tmp.path().join("origin.gone")).unwrap();
    assert_eq!(run(&s, "op-1", 0).unwrap_err().to_string(), UNREACHABLE);
    assert_eq!(ahead(&s), "0");
    assert!(!s.local.join("ops").exists());
}

#[test]
fn refused_push_leaves_origin_and_the_clone_unchanged() {
    let (s, log) = on_push(|_| String::new());
    seed(&s);
    reject_pushes(&s);
    let before = s.state();
    assert_eq!(
        run(&s, "op-1", 0).unwrap_err().to_string(),
        "origin did not take the push (no push access, a protected branch or a dropped \
         connection); nothing written"
    );
    assert_eq!(s.state(), before);
    let pushes = calls(&log)
        .iter()
        .filter(|(_, argv)| argv[6] == b"push")
        .count();
    assert_eq!(pushes, 1);
}

#[test]
fn unpublished_commit_and_wrong_branch_are_refused() {
    let s = shared();
    seed(&s);
    let error = run_as(&s.repo, &s, "A", "other", "op-1", 0, 1).unwrap_err();
    assert_eq!(
        error.to_string(),
        "context repo is not on the context branch; check it out first"
    );
    commit_file(&s.local, "mine.md", "mine", "local only");
    assert_eq!(
        run(&s, "op-1", 0).unwrap_err().to_string(),
        "context repo has local commits that are not on origin; push or remove them by hand first"
    );
}

fn publish_paths(s: &Shared, paths: &[&str]) -> Result<Published<u64>, DomainError> {
    let actor = author("A");
    let request = OpRequest {
        branch: "main",
        actor: &actor,
        op: "test.bump",
        op_id: "op-1",
        input: &"x",
    };
    publish(&s.repo, &s.project, None, request, |_| {
        let changes = paths.iter().map(|p| (p.to_string(), b"x".to_vec()));
        Ok((1, changes.collect()))
    })
}

#[test]
fn a_refused_later_change_puts_the_earlier_ones_back() {
    let s = shared();
    let tip = git(&s.origin, &["rev-parse", "main"]);
    let error = publish_paths(&s, &["new/a.md", ".git/x"]).unwrap_err();
    let inside_git = DomainError::from(StorageError::InsideGit);
    assert_eq!(error.to_string(), inside_git.to_string());
    assert_eq!(git(&s.local, &["status", "--porcelain"]), "");
    assert!(!s.local.join("new").exists());
    assert_eq!(git(&s.origin, &["rev-parse", "main"]), tip);
}

#[test]
fn a_change_under_ops_is_refused_before_anything_is_written() {
    let s = shared();
    let before = s.state();
    for path in [
        "ops/x.json",
        "OPS/x.json",
        "./ops/x.json",
        "new/../ops/x.json",
    ] {
        let outcome = publish_paths(&s, &["new/a.md", path]);
        assert!(
            matches!(outcome, Err(DomainError::Internal)),
            "{path}: {outcome:?}"
        );
        assert_eq!(s.state(), before, "{path}");
    }
}

#[test]
fn pushed_commit_that_origin_dropped_is_unknown_and_rolled_back() {
    let s = shared();
    seed(&s);
    let hook = s.origin.join("hooks/post-receive");
    write_script(
        &hook,
        "#!/bin/sh\nread old new ref\ngit update-ref \"$ref\" \"$old\"\n",
    );
    let tip = git(&s.local, &["rev-parse", "HEAD"]);
    let published = run(&s, "op-1", 0).unwrap();
    assert!(
        matches!(&published, Published::Unknown { op_id } if op_id == "op-1"),
        "{published:?}"
    );
    assert_eq!(git(&s.local, &["rev-parse", "HEAD"]), tip);
    std::fs::remove_file(hook).unwrap();
    assert_eq!(committed(run(&s, "op-1", 0).unwrap()).1, 1);
}
