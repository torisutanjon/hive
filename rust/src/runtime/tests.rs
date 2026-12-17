use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Barrier;
use std::sync::atomic::AtomicBool;

use tempfile::TempDir;

use super::*;
use crate::commands;
use crate::context::tests::{copy_dir, manifest_dir};
use crate::context::{bundle_digest, bundle_snapshot};
use crate::evidence::fingerprint;
use crate::machine::{Caller, RunError};
use crate::security::TrustError;
use crate::storage::tests::real_git;

const TICKET: &str = "T-1";
const PROJECT: &str = "proj";

struct Fix {
    _dirs: [TempDir; 3],
    state_dir: PathBuf,
    app_root: PathBuf,
    ctx_root: PathBuf,
    ctx: ContextRepo,
    app: Git,
    journal: Journal,
}

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new(real_git())
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "git {args:?}");
}

fn fix() -> Fix {
    let (ctx_dir, app_dir, state) = (
        TempDir::new().unwrap(),
        TempDir::new().unwrap(),
        TempDir::new().unwrap(),
    );
    let ctx_root = ctx_dir.path().to_path_buf();
    let app_root = app_dir.path().to_path_buf();
    copy_dir(
        &manifest_dir().join("tests/fixtures/icm/runtime"),
        &ctx_root,
    );
    git(&app_root, &["init", "-q"]);
    std::fs::write(app_root.join("README.md"), "app\n").unwrap();
    git(&app_root, &["add", "."]);
    git(&app_root, &["commit", "-q", "-m", "init"]);
    let ctx = ContextRepo::new(Git {
        program: real_git().into_os_string(),
        root: ctx_root.clone(),
    })
    .unwrap();
    let app = Git {
        program: real_git().into_os_string(),
        root: app_root.clone(),
    };
    let state_dir = state.path().to_path_buf();
    let journal = Journal::open(&state_dir, PROJECT, &[&ctx_root, &app_root]).unwrap();
    Fix {
        _dirs: [ctx_dir, app_dir, state],
        state_dir,
        app_root,
        ctx_root,
        ctx,
        app,
        journal,
    }
}

fn digest(f: &Fix) -> String {
    bundle_digest(&bundle_snapshot(&f.ctx).unwrap())
}

fn receipt_for(project: &str, bundle_hash: String) -> TrustReceipt {
    TrustReceipt {
        project_id: project.into(),
        bundle_hash,
    }
}

fn good_receipt(f: &Fix) -> TrustReceipt {
    receipt_for(PROJECT, digest(f))
}

fn env<'a>(
    f: &'a Fix,
    workflow: &'a str,
    receipt: Option<&'a TrustReceipt>,
    now: &'a dyn Fn() -> u64,
) -> Env<'a> {
    Env {
        ctx: &f.ctx,
        app: &f.app,
        project_id: PROJECT,
        workflow,
        journal: &f.journal,
        receipt,
        owner: "me".into(),
        now,
    }
}

fn now() -> u64 {
    100
}

/// Ready ticket, started run at the workflow's first stage. Returns the run view.
fn begin(f: &Fix, workflow: &str) -> RunView {
    let (r, n) = (good_receipt(f), &now);
    let e = env(f, workflow, Some(&r), n);
    set_ticket_status(&e, TICKET, TicketStatus::Ready).unwrap();
    start(&e, TICKET).unwrap()
}

/// Walks the `standard` run to 03-test (approving 02-plan on the way).
fn to_gate(f: &Fix) -> RunView {
    let v = begin(f, "standard");
    let (r, n) = (good_receipt(f), &now);
    let e = env(f, "standard", Some(&r), n);
    let v = advance(&e, &v.run, 0, 1, Move::Advance("02-plan".into())).unwrap();
    approve(&e, &v.run, v.revision).unwrap();
    advance(&e, &v.run, v.revision, 1, Move::Advance("03-test".into())).unwrap()
}

fn verify_check(f: &Fix, run: &str) -> AttemptView {
    let (r, n) = (good_receipt(f), &now);
    let e = env(f, "standard", Some(&r), n);
    verify(&e, run, 1, "check", &AtomicBool::new(false)).unwrap()
}

fn try_advance(f: &Fix, run: &str, rev: u64, to: &str) -> Result<RunView, DomainError> {
    let (r, n) = (good_receipt(f), &now);
    let e = env(f, "standard", Some(&r), n);
    advance(&e, run, rev, 1, Move::Advance(to.into()))
}

fn is_run(r: &Result<RunView, DomainError>, want: RunError) -> bool {
    matches!(r, Err(DomainError::Run(e)) if *e == want)
}

#[test]
fn no_receipt_refused_before_any_effect() {
    let f = fix();
    let v = begin(&f, "mutating");
    let (r, n) = (good_receipt(&f), &now);
    advance(
        &env(&f, "mutating", Some(&r), n),
        &v.run,
        0,
        1,
        Move::Advance("02-gate".into()),
    )
    .unwrap();
    let before = f.journal.read().unwrap();
    let tree_before = std::fs::read_dir(&f.app_root).unwrap().count();
    let e = env(&f, "mutating", None, &now);
    let cancel = AtomicBool::new(false);
    let missing = |r: Result<(), DomainError>| {
        matches!(
            r,
            Err(DomainError::Run(RunError::Trust(TrustError::Missing)))
        )
    };
    assert!(missing(
        set_ticket_status(&e, "T-2", TicketStatus::Ready).map(|_| ())
    ));
    assert!(missing(start(&e, "T-2").map(|_| ())));
    assert!(missing(
        advance(&e, &v.run, 1, 1, Move::Advance("03-end".into())).map(|_| ())
    ));
    assert!(missing(
        verify(&e, &v.run, 1, "mutate", &cancel).map(|_| ())
    ));
    assert!(missing(approve(&e, &v.run, 1)));
    assert!(missing(status(&e, TICKET).map(|_| ())));
    assert_eq!(f.journal.read().unwrap(), before);
    // The mutating command never ran.
    assert!(!f.app_root.join("mutated.txt").exists());
    assert_eq!(std::fs::read_dir(&f.app_root).unwrap().count(), tree_before);
}

#[test]
fn wrong_project_receipt_refused() {
    let f = fix();
    let r = receipt_for("other", digest(&f));
    let e = env(&f, "standard", Some(&r), &now);
    let got = set_ticket_status(&e, TICKET, TicketStatus::Ready);
    assert!(matches!(
        got,
        Err(DomainError::Run(RunError::Trust(TrustError::WrongProject)))
    ));
    let r = receipt_for(PROJECT, "a".repeat(64));
    let e = env(&f, "standard", Some(&r), &now);
    assert!(matches!(
        start(&e, TICKET),
        Err(DomainError::Run(RunError::Trust(TrustError::Invalid)))
    ));
    assert_eq!(f.journal.read().unwrap(), crate::machine::State::default());
}

#[test]
fn pass_binds_three_values_and_permits_advance() {
    let f = fix();
    let v = to_gate(&f);
    assert_eq!(v.stage, "03-test");
    let a = verify_check(&f, &v.run);
    assert_eq!(a.outcome, Outcome::Passed);
    let def = commands::load(&f.ctx, "check").unwrap();
    assert_eq!(a.def_hash, commands::def_hash(&def));
    let st = f.journal.read().unwrap();
    let done = st.runs[&v.run].attempts[0].finished.clone().unwrap();
    let want = fingerprint(&f.app, &f.app_root, &digest(&f)).unwrap();
    assert_eq!(done.post, want);
    assert_eq!(done.post.workflow, digest(&f));
    assert_eq!(st.runs[&v.run].attempts[0].def_hash, a.def_hash);
    let next = try_advance(&f, &v.run, v.revision, "04-done").unwrap();
    assert_eq!(next.stage, "04-done");
    assert_eq!(next.revision, v.revision + 1);
}

#[test]
fn changed_head_alone_rejects_old_evidence() {
    let f = fix();
    let v = to_gate(&f);
    verify_check(&f, &v.run);
    git(
        &f.app_root,
        &["commit", "-q", "--allow-empty", "-m", "more"],
    );
    assert!(is_run(
        &try_advance(&f, &v.run, v.revision, "04-done"),
        RunError::StaleEvidence
    ));
}

#[test]
fn changed_tree_alone_rejects_old_evidence() {
    let f = fix();
    let v = to_gate(&f);
    verify_check(&f, &v.run);
    std::fs::write(f.app_root.join("README.md"), "edited\n").unwrap();
    assert!(is_run(
        &try_advance(&f, &v.run, v.revision, "04-done"),
        RunError::StaleEvidence
    ));
}

/// Editing a bundle file changes the pinned workflow digest; `decide` reports
/// `WorkflowChanged` before it looks at evidence, so that is the observable error.
#[test]
fn changed_workflow_alone_rejects_old_evidence() {
    let f = fix();
    let v = to_gate(&f);
    verify_check(&f, &v.run);
    let contract = f.ctx_root.join("workflows/standard/04-done/STAGE.md");
    std::fs::write(contract, "# Stage\n\nchanged\n").unwrap();
    // The receipt is re-issued for the new bundle so only the pinned digest differs.
    assert!(is_run(
        &try_advance(&f, &v.run, v.revision, "04-done"),
        RunError::WorkflowChanged
    ));
}

#[test]
fn tree_mutated_during_verify_gives_stale() {
    let f = fix();
    let v = begin(&f, "mutating");
    let (r, n) = (good_receipt(&f), &now);
    let e = env(&f, "mutating", Some(&r), n);
    let v = advance(&e, &v.run, 0, 1, Move::Advance("02-gate".into())).unwrap();
    let a = verify(&e, &v.run, 1, "mutate", &AtomicBool::new(false)).unwrap();
    assert_eq!(a.outcome, Outcome::Stale);
    assert!(f.app_root.join("mutated.txt").exists());
    let got = advance(&e, &v.run, v.revision, 1, Move::Advance("03-end".into()));
    assert!(is_run(&got, RunError::StaleEvidence));
}

#[test]
fn interrupted_attempt_reads_interrupted_and_does_not_satisfy() {
    let f = fix();
    let v = to_gate(&f);
    let who = Caller {
        owner: "me".into(),
        epoch: 1,
    };
    f.journal
        .transact(|st| crate::machine::start_attempt(st, &v.run, &who, "check", "h", 100))
        .unwrap();
    let (r, n) = (good_receipt(&f), &now);
    let e = env(&f, "standard", Some(&r), n);
    assert_eq!(status(&e, TICKET).unwrap().interrupted, ["check"]);
    assert!(is_run(
        &try_advance(&f, &v.run, v.revision, "04-done"),
        RunError::StaleEvidence
    ));
}

#[test]
fn approval_required_stage_needs_approve() {
    let f = fix();
    let v = begin(&f, "standard");
    let v = try_advance(&f, &v.run, 0, "02-plan").unwrap();
    assert!(is_run(
        &try_advance(&f, &v.run, v.revision, "03-test"),
        RunError::MissingApproval
    ));
    let (r, n) = (good_receipt(&f), &now);
    let e = env(&f, "standard", Some(&r), n);
    approve(&e, &v.run, v.revision).unwrap();
    assert_eq!(
        try_advance(&f, &v.run, v.revision, "03-test")
            .unwrap()
            .stage,
        "03-test"
    );
    // A stage that does not ask for approval cannot be approved.
    let got = approve(&e, &v.run, v.revision + 1);
    assert!(matches!(got, Err(DomainError::Run(RunError::IllegalMove))));
}

#[test]
fn concurrent_advance_one_success() {
    let f = fix();
    let v = begin(&f, "standard");
    let r = good_receipt(&f);
    let barrier = Barrier::new(2);
    let results: Vec<Result<RunView, DomainError>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..2)
            .map(|_| {
                s.spawn(|| {
                    let e = env(&f, "standard", Some(&r), &now);
                    barrier.wait();
                    advance(&e, &v.run, 0, 1, Move::Advance("02-plan".into()))
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert!(results.iter().any(|r| matches!(
        r,
        Err(DomainError::Run(RunError::StaleRevision { current: 1 }))
    )));
}

#[test]
fn restart_restores_state() {
    let f = fix();
    let v = to_gate(&f);
    verify_check(&f, &v.run);
    let (r, n) = (good_receipt(&f), &now);
    let before = status(&env(&f, "standard", Some(&r), n), TICKET).unwrap();
    let reopened = Journal::open(&f.state_dir, PROJECT, &[&f.ctx_root, &f.app_root]).unwrap();
    let e = Env {
        journal: &reopened,
        ..env(&f, "standard", Some(&r), n)
    };
    assert_eq!(status(&e, TICKET).unwrap(), before);
    assert_eq!(before.stage, "03-test");
    assert_eq!(f.journal.read().unwrap(), reopened.read().unwrap());
}
