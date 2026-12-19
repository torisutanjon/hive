use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{
    Changes, Checkpoint, Claim, Claimed, OpRequest, Published, checkpoint, claim, publish,
    take_over,
};
use crate::domain::{self, Author, DomainError, ReadRequest, context};
use crate::machine::{RunError, RunStatus};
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

const OWNER: &str = "A <a@example.com>";

fn claim_t1(repo: &ContextRepo, ticket: &str) -> Result<(Claimed, Changes), DomainError> {
    let claimed = Claim {
        project_id: "proj",
        ticket,
        workflow: "standard",
        stage: "01-intake",
        bundle_digest: "0",
        owner: OWNER,
    };
    claim(repo, &claimed)
}

fn publish_claim(s: &Shared) -> Result<Published<Claimed>, DomainError> {
    let actor = author("A");
    let request = OpRequest {
        branch: "main",
        actor: &actor,
        op: "run.start",
        op_id: "op-1",
        input: &"T-1",
    };
    publish(&s.repo, &s.project, None, request, |repo| {
        claim_t1(repo, "T-1")
    })
}

/// A shared repo whose origin holds `tickets/T-1.md` with `text`.
fn with_ticket(text: &str) -> Shared {
    let s = shared();
    commit_file(&s.local, "tickets/T-1.md", text, "ticket");
    git(&s.local, &["push", "-q", "origin", "main"]);
    s
}

fn text_of(changes: &Changes, path: &str) -> String {
    let (_, bytes) = changes.iter().find(|(p, _)| p == path).unwrap();
    String::from_utf8(bytes.clone()).unwrap()
}

fn claim_error(s: &Shared) -> String {
    claim_t1(&s.repo, "T-1").unwrap_err().to_string()
}

#[test]
fn claim_forced_race_loses_to_the_run_already_on_origin() {
    let (s, _log) = on_push(|tmp| {
        format!(
            "'{git}' clone -q '{tmp}/origin.git' '{tmp}/race' && cd '{tmp}/race' && \
             printf -- '---\\ntitle: \"t\"\\nactive_run: \"t-1-r9\"\\n---\\n' > tickets/T-1.md && \
             '{git}' -c user.name=Bob -c user.email=bob@example.com -c commit.gpgsign=false \
             commit -qam race && '{git}' push -q origin main",
            tmp = tmp.display(),
            git = real_git().display(),
        )
    });
    commit_file(
        &s.local,
        "tickets/T-1.md",
        "---\ntitle: \"t\"\n---\n",
        "ticket",
    );
    git(&s.local, &["push", "-q", "origin", "main"]);
    let error = publish_claim(&s).unwrap_err();
    assert!(
        matches!(error, DomainError::Run(RunError::ActiveRunExists)),
        "{error:?}"
    );
    assert_eq!(
        git(&s.origin, &["ls-tree", "--name-only", "main", "runs/"]),
        ""
    );
    assert!(!s.local.join("runs/t-1-r1").exists());
    assert_eq!(ahead(&s), "0");
}

#[test]
fn claim_adds_a_missing_id_and_sets_run_status_and_assignee() {
    let s = with_ticket("---\ntitle: \"t\"\nstatus: todo\nassignee: \"\"\n---\nbody\n");
    let (claimed, changes) = claim_t1(&s.repo, "T-1").unwrap();
    assert_eq!((claimed.run.as_str(), claimed.epoch), ("t-1-r1", 1));
    assert_eq!(
        text_of(&changes, "tickets/T-1.md"),
        "---\ntitle: \"t\"\nstatus: \"in_progress\"\nassignee: \"A <a@example.com>\"\n\
         id: \"T-1\"\nactive_run: \"t-1-r1\"\n---\nbody\n"
    );
    let run = text_of(&changes, "runs/t-1-r1/run.md");
    assert!(
        run.contains("\nstatus: \"active\"\nowner: \"A <a@example.com>\"\nepoch: 1\n"),
        "{run}"
    );
}

#[test]
fn claim_keeps_an_existing_id() {
    let s = with_ticket("---\nid: T-1\ntitle: t\nactive_run: null\n---\n");
    let (_, changes) = claim_t1(&s.repo, "T-1").unwrap();
    let ticket = text_of(&changes, "tickets/T-1.md");
    assert!(
        ticket.starts_with("---\nid: T-1\ntitle: t\nactive_run: \"t-1-r1\"\n"),
        "{ticket}"
    );
}

#[test]
fn claim_refuses_what_it_cannot_edit_safely() {
    let multi = |key: &str| format!("tickets/T-1.md: {key} must be a single line");
    let cases = [
        (
            "---\r\ntitle: t\r\n---\r\n",
            "tickets/T-1.md: CRLF front matter is not supported".into(),
        ),
        (
            "---\nactive_run: |\n  x\n---\n",
            "an active run exists".into(),
        ),
        ("---\nactive_run:\n  null\n---\n", multi("active_run")),
        ("---\nassignee:\n- Bob\n---\n", multi("assignee")),
        ("---\nstatus: >\n  todo\n---\n", multi("status")),
        (
            "---\nid: T-2\n---\n",
            "tickets/T-1.md: id does not match file name".into(),
        ),
        (
            "no front matter\n",
            "tickets/T-1.md: missing frontmatter".into(),
        ),
    ];
    for (text, want) in cases {
        let s = with_ticket(text);
        assert_eq!(claim_error(&s), want, "{text:?}");
    }
    let s = shared();
    assert_eq!(claim_error(&s), "tickets/T-1.md: not found");
    let quoted = with_ticket("---\n\"status\": todo\n---\n");
    assert!(claim_t1(&quoted.repo, "T-1").is_err(), "duplicate key");
    let dotted = claim_t1(&with_ticket_at("T.1").repo, "T.1").unwrap_err();
    assert_eq!(
        dotted.to_string(),
        "ticket id cannot name a shared run; use letters, digits and -"
    );
}

fn with_ticket_at(name: &str) -> Shared {
    let s = shared();
    commit_file(
        &s.local,
        &format!("tickets/{name}.md"),
        "---\ntitle: t\n---\n",
        "ticket",
    );
    s
}

#[test]
fn next_run_counts_a_run_that_was_deleted_from_history() {
    let s = with_ticket("---\ntitle: t\n---\n");
    commit_file(&s.local, "runs/t-1-r3/run.md", "x", "run");
    git(&s.local, &["rm", "-rq", "runs"]);
    git(&s.local, &["commit", "-qm", "drop"]);
    assert_eq!(claim_t1(&s.repo, "T-1").unwrap().0.run, "t-1-r4");
}

#[test]
fn empty_changes_commit_nothing() {
    let s = shared();
    let count = commit_count(&s.origin);
    let (commit, result) = committed(publish_paths(&s, &[]).unwrap());
    assert_eq!((commit, result), (None, 1));
    assert_eq!(commit_count(&s.origin), count);
}

const BOB: &str = "Bob <bob@example.com>";

/// Puts a change set in the working tree, as a publish would leave it.
fn apply(s: &Shared, changes: &Changes) {
    for (path, bytes) in changes {
        let abs = s.local.join(path);
        std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
        std::fs::write(abs, bytes).unwrap();
    }
}

/// T-1 claimed by OWNER, in the working tree.
fn claimed() -> Shared {
    let s = with_ticket("---\ntitle: t\nstatus: todo\nassignee: \"\"\n---\nbody\n");
    let (_, changes) = claim_t1(&s.repo, "T-1").unwrap();
    apply(&s, &changes);
    s
}

fn read(s: &Shared, path: &str) -> String {
    std::fs::read_to_string(s.local.join(path)).unwrap()
}

fn at<'a>(actor: &'a str, epoch: u64, rev: u64, status: RunStatus) -> Checkpoint<'a> {
    Checkpoint {
        run: "t-1-r1",
        actor,
        epoch,
        rev,
        stage: "02-plan",
        revision: rev + 1,
        status,
    }
}

fn refused<T: std::fmt::Debug>(result: Result<T, DomainError>) -> RunError {
    match result {
        Err(DomainError::Run(e)) => e,
        other => panic!("expected a run error, got {other:?}"),
    }
}

#[test]
fn takeover_changes_owner_epoch_and_assignee_only() {
    let s = claimed();
    let (run, ticket) = (read(&s, "runs/t-1-r1/run.md"), read(&s, "tickets/T-1.md"));
    let (taken, changes) = take_over(&s.repo, "t-1-r1", BOB, Some(OWNER)).unwrap();
    assert_eq!((taken.owner.as_str(), taken.epoch), (BOB, 2));
    assert_eq!(taken.from.as_deref(), Some(OWNER));
    assert_eq!(
        text_of(&changes, "runs/t-1-r1/run.md"),
        run.replace(OWNER, BOB).replace("epoch: 1", "epoch: 2")
    );
    assert_eq!(
        text_of(&changes, "tickets/T-1.md"),
        ticket.replace(OWNER, BOB)
    );
}

#[test]
fn takeover_by_the_holder_changes_nothing() {
    let s = claimed();
    let (taken, changes) = take_over(&s.repo, "t-1-r1", OWNER, None).unwrap();
    assert_eq!((taken.epoch, taken.from, changes.len()), (1, None, 0));
}

#[test]
fn takeover_refuses_a_holder_that_was_not_confirmed() {
    let s = claimed();
    for confirmed in [None, Some("Eve <eve@example.com>")] {
        let got = take_over(&s.repo, "t-1-r1", BOB, confirmed);
        assert_eq!(refused(got), RunError::HolderChanged);
    }
    assert!(take_over(&s.repo, "../t-1", BOB, None).is_err());
}

#[test]
fn checkpoint_fences_epoch_before_owner_before_revision() {
    let s = claimed();
    let check = |c| refused(checkpoint(&s.repo, &c));
    let active = RunStatus::Active;
    assert_eq!(check(at(BOB, 9, 9, active)), RunError::Fenced);
    assert_eq!(check(at(BOB, 1, 9, active)), RunError::NotOwner);
    assert_eq!(
        check(at(OWNER, 1, 9, active)),
        RunError::StaleRevision { current: 0 }
    );
}

#[test]
fn completing_marks_the_ticket_done_and_frees_it() {
    let s = claimed();
    let (_, changes) = checkpoint(&s.repo, &at(OWNER, 1, 0, RunStatus::Complete)).unwrap();
    let ticket = text_of(&changes, "tickets/T-1.md");
    assert!(ticket.contains("\nstatus: \"done\"\n"), "{ticket}");
    assert!(ticket.contains("\nactive_run: null\n"), "{ticket}");
    assert!(ticket.contains(OWNER), "{ticket}");
    apply(&s, &changes);
    let got = take_over(&s.repo, "t-1-r1", BOB, Some(OWNER));
    assert_eq!(refused(got), RunError::NotActive);
}

#[test]
fn abandoning_resets_the_ticket_for_a_new_claim() {
    let s = claimed();
    commit_file(
        &s.local,
        "runs/t-1-r1/run.md",
        &read(&s, "runs/t-1-r1/run.md"),
        "run",
    );
    let (_, changes) = checkpoint(&s.repo, &at(OWNER, 1, 0, RunStatus::Abandoned)).unwrap();
    let ticket = text_of(&changes, "tickets/T-1.md");
    assert!(ticket.contains("\nstatus: \"ready\"\n"), "{ticket}");
    assert!(ticket.contains("\nassignee: \"\"\n"), "{ticket}");
    apply(&s, &changes);
    assert_eq!(claim_t1(&s.repo, "T-1").unwrap().0.run, "t-1-r2");
}
