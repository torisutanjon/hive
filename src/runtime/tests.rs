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
use crate::storage::tests::{git as out, real_git, ungated};

pub(crate) const TICKET: &str = "T-1";
pub(crate) const PROJECT: &str = "proj";

pub(crate) struct Fix {
    pub(crate) _dirs: [TempDir; 3],
    pub(crate) state_dir: PathBuf,
    pub(crate) app_root: PathBuf,
    pub(crate) ctx_root: PathBuf,
    pub(crate) ctx: ContextRepo,
    pub(crate) app: Git,
    pub(crate) journal: Journal,
}

pub(crate) fn git(dir: &Path, args: &[&str]) {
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

pub(crate) fn fix() -> Fix {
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

pub(crate) fn good_receipt(f: &Fix) -> TrustReceipt {
    receipt_for(PROJECT, digest(f))
}

pub(crate) fn env<'a>(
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

pub(crate) fn now() -> u64 {
    100
}

/// Ready ticket, started run at the workflow's first stage. Returns the run view.
pub(crate) fn begin(f: &Fix, workflow: &str) -> RunView {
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
    assert!(missing(claim(&e, &v.run, None).map(|_| ())));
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
        .transact(|st| crate::machine::start_attempt(st, &v.run, &who, v.revision, "check", "h"))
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

/// One tempdir holding the context copy, the app repo and the journal dir, so a second
/// process can reopen the same three places from `base` alone.
struct Rt {
    _tmp: Option<TempDir>,
    base: PathBuf,
    app_root: PathBuf,
    ctx_root: PathBuf,
    ctx: ContextRepo,
    app: Git,
    journal: Journal,
    workflow: &'static str,
}

impl Rt {
    fn new(workflow: &'static str) -> Rt {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().to_path_buf();
        for d in ["ctx", "app", "state"] {
            std::fs::create_dir(base.join(d)).unwrap();
        }
        copy_dir(
            &manifest_dir().join("tests/fixtures/icm/e2e"),
            &base.join("ctx"),
        );
        git(&base.join("app"), &["init", "-q"]);
        std::fs::write(base.join("app/README.md"), "app\n").unwrap();
        git(&base.join("app"), &["add", "."]);
        git(&base.join("app"), &["commit", "-q", "-m", "init"]);
        Rt::at(base, Some(tmp), workflow)
    }

    fn at(base: PathBuf, tmp: Option<TempDir>, workflow: &'static str) -> Rt {
        let (app_root, ctx_root) = (base.join("app"), base.join("ctx"));
        let ctx = ContextRepo::new(Git {
            program: real_git().into_os_string(),
            root: ctx_root.clone(),
        })
        .unwrap();
        let app = Git {
            program: real_git().into_os_string(),
            root: app_root.clone(),
        };
        let journal = Journal::open(&base.join("state"), PROJECT, &[&ctx_root, &app_root]).unwrap();
        Rt {
            _tmp: tmp,
            base,
            app_root,
            ctx_root,
            ctx,
            app,
            journal,
            workflow,
        }
    }

    /// A fresh handle on the same places, as a restarted process would have.
    fn open(base: &Path, workflow: &'static str) -> Rt {
        Rt::at(base.to_path_buf(), None, workflow)
    }

    /// Runs `f` with an env whose receipt matches the bundle as it is right now.
    fn with<R>(&self, f: impl FnOnce(&Env) -> R) -> R {
        let r = receipt_for(PROJECT, bundle_digest(&bundle_snapshot(&self.ctx).unwrap()));
        f(&Env {
            ctx: &self.ctx,
            app: &self.app,
            project_id: PROJECT,
            workflow: self.workflow,
            journal: &self.journal,
            receipt: Some(&r),
            owner: "me".into(),
            now: &now,
        })
    }

    fn start(&self) -> RunView {
        self.with(|e| {
            set_ticket_status(e, TICKET, TicketStatus::Ready).unwrap();
            start(e, TICKET).unwrap()
        })
    }

    fn advance(&self, run: &str, rev: u64, mv: Move) -> Result<RunView, DomainError> {
        self.with(|e| advance(e, run, rev, 1, mv))
    }

    fn go(&self, v: &RunView, to: &str) -> RunView {
        self.advance(&v.run, v.revision, Move::Advance(to.into()))
            .unwrap()
    }

    fn approve(&self, v: &RunView) {
        self.with(|e| approve(e, &v.run, v.revision)).unwrap();
    }

    fn verify(&self, run: &str, command: &str) -> AttemptView {
        let cancel = AtomicBool::new(false);
        self.with(|e| verify(e, run, 1, command, &cancel)).unwrap()
    }

    fn status(&self) -> RunView {
        self.with(|e| status(e, TICKET)).unwrap()
    }

    fn marker(&self) -> PathBuf {
        self.app_root.join("marker.txt")
    }
}

fn is_missing_or_stale(r: &Result<RunView, DomainError>) -> bool {
    is_run(r, RunError::MissingEvidence) || is_run(r, RunError::StaleEvidence)
}

/// 01 -> 04: a failing probe blocks 03-test, then a created marker lets it pass.
fn walk_to_04(rt: &Rt) -> RunView {
    let v = rt.start();
    let v = rt.go(&v, "02-plan");
    rt.approve(&v);
    let v = rt.go(&v, "03-test");
    assert_eq!(rt.verify(&v.run, "probe").outcome, Outcome::Failed(1));
    assert!(is_missing_or_stale(&rt.advance(
        &v.run,
        v.revision,
        Move::Advance("04-implement".into())
    )));
    std::fs::write(rt.marker(), "x\n").unwrap();
    assert_eq!(rt.verify(&v.run, "probe").outcome, Outcome::Passed);
    rt.go(&v, "04-implement")
}

/// 04 -> 06 through the probe gate at 05-verify.
fn walk_to_06(rt: &Rt, v: &RunView) -> RunView {
    let v = rt.go(v, "05-verify");
    assert_eq!(rt.verify(&v.run, "probe").outcome, Outcome::Passed);
    rt.go(&v, "06-review")
}

/// 06 -> 07 and Complete.
fn finish(rt: &Rt, v: &RunView) -> RunView {
    rt.approve(v);
    let v = rt.go(v, "07-handoff");
    rt.advance(&v.run, v.revision, Move::Complete).unwrap()
}

#[test]
fn e2e_intake_to_handoff_through_runtime_ops() {
    let rt = Rt::new("standard");
    let v = walk_to_04(&rt);
    assert_eq!((v.stage.as_str(), v.revision), ("04-implement", 3));
    // Out of order is refused and nothing moves.
    let before = rt.journal.read().unwrap();
    let got = rt.advance(&v.run, v.revision, Move::Advance("07-handoff".into()));
    assert!(is_run(&got, RunError::IllegalMove));
    assert_eq!(rt.journal.read().unwrap(), before);
    assert_eq!(rt.status(), v);
    let v = walk_to_06(&rt, &v);
    let v = finish(&rt, &v);
    assert_eq!(v.status, RunStatus::Complete);
    assert_eq!(v.stage, "07-handoff");
    assert_eq!(v.ticket_status, TicketStatus::InReview);
    assert_eq!(rt.status(), v);
}

#[test]
fn rework_edge_goes_back_ungated() {
    let rt = Rt::new("standard");
    let v = walk_to_04(&rt);
    let v = walk_to_06(&rt, &v);
    let back = rt
        .advance(&v.run, v.revision, Move::Rework("04-implement".into()))
        .unwrap();
    assert_eq!(back.stage, "04-implement");
    assert_eq!(back.revision, v.revision + 1);
    assert_eq!(back.status, RunStatus::Active);
    assert_eq!(back.ticket_status, TicketStatus::InProgress);
}

#[test]
fn abandon_after_workflow_change() {
    let rt = Rt::new("standard");
    let v = rt.start();
    let contract = rt.ctx_root.join("workflows/standard/04-implement/STAGE.md");
    std::fs::write(contract, "# Stage\n\nchanged\n").unwrap();
    let got = rt.advance(&v.run, v.revision, Move::Advance("02-plan".into()));
    assert!(is_run(&got, RunError::WorkflowChanged));
    let gone = rt.advance(&v.run, v.revision, Move::Abandon).unwrap();
    assert_eq!(gone.status, RunStatus::Abandoned);
    assert_eq!(gone.ticket_status, TicketStatus::Ready);
}

#[test]
fn block_unblock_abandon_wrappers() {
    let rt = Rt::new("standard");
    let v = rt.start();
    let b = rt.with(|e| block(e, &v.run, v.revision, 1)).unwrap();
    assert_eq!(b.status, RunStatus::Blocked);
    assert_eq!(b.ticket_status, TicketStatus::Blocked);
    let u = rt.with(|e| unblock(e, &v.run, b.revision, 1)).unwrap();
    assert_eq!(u.status, RunStatus::Active);
    assert_eq!(u.ticket_status, TicketStatus::InProgress);
    let a = rt.with(|e| abandon(e, &v.run, u.revision, 1)).unwrap();
    assert_eq!(a.status, RunStatus::Abandoned);
    assert_eq!(a.ticket_status, TicketStatus::Ready);
}

fn spawn_child(base: &Path, phase: &str) -> std::process::Child {
    Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "runtime::tests::e2e_child_phase",
            "--ignored",
            "--nocapture",
        ])
        .env("HIVE_E2E_DIR", base)
        .env("HIVE_E2E_PHASE", phase)
        .spawn()
        .unwrap()
}

/// Waits for the child's `ready` file, then SIGKILLs it. Kills it too if it never shows.
fn kill_when_ready(child: &mut std::process::Child, ready: &Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !ready.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let seen = ready.exists();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(seen, "child never became ready");
}

fn dump(rt: &Rt, v: &RunView) -> String {
    format!("{v:?}\n{:?}", rt.journal.read().unwrap().runs[&v.run])
}

/// Child half of the restart tests; a normal `cargo test` skips it (ignored, and a no-op
/// without HIVE_E2E_DIR). Phases: a/b = commit then resume; c/d = die mid-gate, then inspect.
#[test]
#[ignore]
fn e2e_child_phase() {
    let (Ok(dir), Ok(phase)) = (
        std::env::var("HIVE_E2E_DIR"),
        std::env::var("HIVE_E2E_PHASE"),
    ) else {
        return;
    };
    let base = PathBuf::from(dir);
    let expected = base.join("expected.txt");
    match phase.as_str() {
        "a" => {
            let rt = Rt::open(&base, "standard");
            let v = walk_to_04(&rt);
            std::fs::write(&expected, dump(&rt, &v)).unwrap();
            std::fs::write(base.join("ready"), "").unwrap();
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
        "b" => {
            let rt = Rt::open(&base, "standard");
            let v = rt.status();
            assert_eq!((v.stage.as_str(), v.revision), ("04-implement", 3));
            assert_eq!(std::fs::read_to_string(&expected).unwrap(), dump(&rt, &v));
            let v = finish(&rt, &walk_to_06(&rt, &v));
            assert_eq!(v.status, RunStatus::Complete);
            assert_eq!(v.ticket_status, TicketStatus::InReview);
        }
        "c" => {
            let rt = Rt::open(&base, "slowgate");
            let v = rt.start();
            let v = rt.go(&v, "02-b");
            let ready = base.join("ready");
            std::thread::scope(|s| {
                // Signals once the attempt intent is durable, while the gate command runs.
                s.spawn(|| {
                    while !rt.status().interrupted.contains(&"slow".to_string()) {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                    std::fs::write(&ready, "").unwrap();
                });
                rt.verify(&v.run, "slow");
            });
        }
        "d" => {
            let rt = Rt::open(&base, "slowgate");
            let v = rt.status();
            assert_eq!(v.stage, "02-b");
            assert_eq!(v.interrupted, ["slow"]);
            let got = rt.advance(&v.run, v.revision, Move::Complete);
            assert!(is_missing_or_stale(&got), "{got:?}");
        }
        other => panic!("unknown phase {other}"),
    }
}

#[test]
fn e2e_restart_resumes_in_fresh_process() {
    let rt = Rt::new("standard");
    let mut a = spawn_child(&rt.base, "a");
    kill_when_ready(&mut a, &rt.base.join("ready"));
    let mut b = spawn_child(&rt.base, "b");
    assert!(b.wait().unwrap().success(), "phase b failed");
}

#[test]
fn e2e_command_killed_mid_gate_reads_interrupted_after_restart() {
    let rt = Rt::new("slowgate");
    let mut c = spawn_child(&rt.base, "c");
    kill_when_ready(&mut c, &rt.base.join("ready"));
    let mut d = spawn_child(&rt.base, "d");
    assert!(d.wait().unwrap().success(), "phase d failed");
}

/// Ops must parse stages and commands from the snapshot `trust` hashed, never from a
/// second read of the working tree. Source check: simple and deterministic.
#[test]
fn ops_never_reread_the_working_tree_for_stages_or_commands() {
    let src = include_str!("../runtime.rs");
    for banned in ["context::stages(", "commands::load("] {
        assert!(!src.contains(banned), "runtime.rs calls {banned}");
    }
}

fn as_owner<'a>(e: Env<'a>, owner: &str) -> Env<'a> {
    Env {
        owner: owner.into(),
        ..e
    }
}

fn run_err(r: Result<RunView, DomainError>) -> RunError {
    match r {
        Err(DomainError::Run(e)) => e,
        other => panic!("expected a run error, got {other:?}"),
    }
}

#[test]
fn holder_claim_is_noop_other_owner_takes_over() {
    let f = fix();
    let v = to_gate(&f);
    let r = good_receipt(&f);
    let mine = env(&f, "standard", Some(&r), &now);
    let journal = f.state_dir.join(PROJECT).join("journal.jsonl");
    let before = std::fs::read(&journal).ok();
    assert_eq!(claim(&mine, &v.run, None).unwrap().epoch, 1);
    assert_eq!(std::fs::read(&journal).ok(), before);
    let other = as_owner(env(&f, "standard", Some(&r), &now), "other");
    let unconfirmed = claim(&other, &v.run, None);
    assert_eq!(run_err(unconfirmed), RunError::HolderChanged);
    assert_eq!(claim(&other, &v.run, Some("me")).unwrap().epoch, 2);
    // The new holder with the old epoch is fenced, for advance and for verify.
    let to_done = || Move::Advance("04-done".into());
    let stale = advance(&other, &v.run, v.revision, 1, to_done());
    assert_eq!(run_err(stale), RunError::Fenced);
    let got = verify(&other, &v.run, 1, "check", &AtomicBool::new(false));
    assert!(matches!(got, Err(DomainError::Run(RunError::Fenced))));
    // The previous owner is no longer the holder at all.
    let old = advance(&mine, &v.run, v.revision, 1, to_done());
    assert_eq!(run_err(old), RunError::NotOwner);
}

#[test]
fn verify_without_a_gate_says_how_to_add_one() {
    let f = fix();
    let v = begin(&f, "standard");
    let r = good_receipt(&f);
    let e = env(&f, "standard", Some(&r), &now);
    let got = verify(&e, &v.run, 1, "no\x1b\npe", &AtomicBool::new(false));
    let want = format!(
        "stage {} has no gate for command nope; add it under gates in \
         workflows/standard/workflow.yaml, define commands/nope.yaml, then run hive setup",
        v.stage
    );
    assert!(
        matches!(&got, Err(DomainError::Context(m)) if *m == want),
        "{got:?}"
    );
    assert!(f.journal.read().unwrap().runs[&v.run].attempts.is_empty());
}

#[test]
fn verify_works_at_any_clock() {
    let f = fix();
    let v = to_gate(&f);
    let r = good_receipt(&f);
    let e = env(&f, "standard", Some(&r), &|| u64::MAX);
    let got = verify(&e, &v.run, 1, "check", &AtomicBool::new(false)).unwrap();
    assert_eq!(got.outcome, Outcome::Passed);
}

#[test]
fn verify_refuses_a_changed_workflow_before_spawning() {
    let f = fix();
    let v = to_gate(&f);
    let contract = f.ctx_root.join("workflows/standard/04-done/STAGE.md");
    std::fs::write(contract, "# Stage\n\nchanged\n").unwrap();
    // The receipt matches the edited bundle, so only the pinned digest differs.
    let (r, n) = (good_receipt(&f), &now);
    let e = env(&f, "standard", Some(&r), n);
    let got = verify(&e, &v.run, 1, "check", &AtomicBool::new(false));
    assert!(matches!(
        got,
        Err(DomainError::Run(RunError::WorkflowChanged))
    ));
    assert!(f.journal.read().unwrap().runs[&v.run].attempts.is_empty());
}

/// One developer: their clone of the context repo, app repo and journal.
struct Dev {
    ctx_root: PathBuf,
    ctx: ContextRepo,
    app: Git,
    journal: Journal,
    actor: Author,
}

impl Dev {
    fn new(tmp: &Path, name: &str) -> Self {
        let ctx_root = tmp.join(name);
        git(tmp, &["clone", "-q", "origin.git", name]);
        git(&ctx_root, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        let app_root = tmp.join(format!("{name}-app"));
        std::fs::create_dir(&app_root).unwrap();
        git(&app_root, &["init", "-q"]);
        std::fs::write(app_root.join("README.md"), "app\n").unwrap();
        git(&app_root, &["add", "."]);
        git(&app_root, &["commit", "-q", "-m", "init"]);
        let program = real_git().into_os_string();
        let ctx = ContextRepo::new(Git {
            program: program.clone(),
            root: ctx_root.clone(),
        })
        .unwrap();
        let state_dir = tmp.join(format!("{name}-state"));
        std::fs::create_dir(&state_dir).unwrap();
        let journal = Journal::open(&state_dir, PROJECT, &[&ctx_root, &app_root]).unwrap();
        Self {
            ctx_root,
            ctx,
            app: Git {
                program,
                root: app_root,
            },
            journal,
            actor: Author {
                name: name.into(),
                email: format!("{}@example.com", name.to_lowercase()),
            },
        }
    }
}

/// A bare origin holding the runtime bundle and ticket T-1, and two developers' clones.
fn pair() -> (TempDir, Dev, Dev) {
    let tmp = TempDir::new().unwrap();
    let seed = tmp.path().join("seed");
    copy_dir(&manifest_dir().join("tests/fixtures/icm/runtime"), &seed);
    std::fs::create_dir(seed.join("tickets")).unwrap();
    let ticket = "---\ntitle: \"t\"\nstatus: todo\nassignee: \"\"\n---\n";
    std::fs::write(seed.join("tickets/T-1.md"), ticket).unwrap();
    git(&seed, &["init", "-q", "-b", "main"]);
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "-q", "-m", "seed"]);
    git(tmp.path(), &["clone", "-q", "--bare", "seed", "origin.git"]);
    let (a, b) = (Dev::new(tmp.path(), "Ada"), Dev::new(tmp.path(), "Bob"));
    (tmp, a, b)
}

#[test]
fn two_clones_claim_one_ticket_one_winner() {
    let (tmp, a, b) = pair();
    let origin = tmp.path().join("origin.git");
    let (_app, project) = ungated();
    let receipt = receipt_for(PROJECT, bundle_digest(&bundle_snapshot(&a.ctx).unwrap()));
    let barrier = Barrier::new(2);
    let claim = |dev: &Dev, op_id: &str| {
        let owner = format!("{} <{}>", dev.actor.name, dev.actor.email);
        let env = Env {
            ctx: &dev.ctx,
            app: &dev.app,
            project_id: PROJECT,
            workflow: "standard",
            journal: &dev.journal,
            receipt: Some(&receipt),
            owner,
            now: &now,
        };
        set_ticket_status(&env, TICKET, TicketStatus::Ready).unwrap();
        let shared = super::Shared {
            project: &project,
            branch: "main",
            actor: &dev.actor,
            op_id,
        };
        barrier.wait();
        start_shared(&env, &shared, TICKET)
    };
    let (first, second) = std::thread::scope(|scope| {
        let first = scope.spawn(|| claim(&a, "op-a"));
        let second = scope.spawn(|| claim(&b, "op-b"));
        (first.join().unwrap(), second.join().unwrap())
    });
    let (winner, loser, won, lost) = match (first, second) {
        (Ok(won), Err(lost)) => (&a, &b, won, lost),
        (Err(lost), Ok(won)) => (&b, &a, won, lost),
        other => panic!("not one winner: {other:?}"),
    };
    let Published::Committed { op_id, result, .. } = won else {
        panic!("not committed");
    };
    assert_eq!((result.run.as_str(), result.epoch), ("t-1-r1", 1));
    assert!(
        matches!(lost, DomainError::Run(RunError::ActiveRunExists)),
        "{lost:?}"
    );
    let show = ["show", "--name-only", "--format=", "main"];
    assert_eq!(
        out(&origin, &show),
        format!("ops/{op_id}.json\nruns/t-1-r1/run.md\ntickets/T-1.md")
    );
    assert_eq!(
        out(&origin, &["ls-tree", "--name-only", "main", "runs/"]),
        "runs/t-1-r1"
    );
    let ticket = out(&origin, &["show", "main:tickets/T-1.md"]);
    let owner = format!("{} <{}>", winner.actor.name, winner.actor.email);
    assert!(ticket.contains("\nstatus: \"in_progress\"\n"), "{ticket}");
    assert!(
        ticket.contains(&format!("\nassignee: \"{owner}\"\n")),
        "{ticket}"
    );
    let ahead = ["rev-list", "--count", "origin/main..HEAD"];
    assert_eq!(out(&loser.ctx_root, &ahead), "0");
    assert!(loser.journal.read().unwrap().runs.is_empty());
    assert!(winner.journal.read().unwrap().runs.contains_key("t-1-r1"));
    let run = crate::context::active_run(&winner.ctx, PROJECT, TICKET).unwrap();
    assert_eq!(
        (run.id.as_str(), run.current_stage.as_str()),
        ("t-1-r1", "01-intake")
    );
}

/// Runs `f` as `dev` against the shared context repo, with a fresh trust receipt.
fn shared_op<T>(dev: &Dev, op_id: &str, f: impl FnOnce(&Env, &super::Shared) -> T) -> T {
    let (_app, project) = ungated();
    let receipt = receipt_for(PROJECT, bundle_digest(&bundle_snapshot(&dev.ctx).unwrap()));
    let env = Env {
        ctx: &dev.ctx,
        app: &dev.app,
        project_id: PROJECT,
        workflow: "standard",
        journal: &dev.journal,
        receipt: Some(&receipt),
        owner: format!("{} <{}>", dev.actor.name, dev.actor.email),
        now: &now,
    };
    let shared = super::Shared {
        project: &project,
        branch: "main",
        actor: &dev.actor,
        op_id,
    };
    f(&env, &shared)
}

/// Ada starts the run of T-1.
fn ada_starts(a: &Dev) {
    shared_op(a, "start", |env, sh| {
        set_ticket_status(env, TICKET, TicketStatus::Ready).unwrap();
        start_shared(env, sh, TICKET).unwrap();
    });
}

fn result<R>(published: Result<Published<R>, DomainError>) -> R {
    match published {
        Ok(Published::Committed { result, .. }) => result,
        _ => panic!("not committed"),
    }
}

#[test]
fn takeover_imports_and_needs_reverify() {
    for take_back in [false, true] {
        let (tmp, a, b) = pair();
        let origin = tmp.path().join("origin.git");
        let ada = format!("{} <{}>", a.actor.name, a.actor.email);
        let bob = format!("{} <{}>", b.actor.name, b.actor.email);
        let check = |dev: &Dev, epoch| {
            let got = shared_op(dev, "verify", |env, _| {
                verify(env, "t-1-r1", epoch, "check", &AtomicBool::new(false)).unwrap()
            });
            assert_eq!(got.outcome, Outcome::Passed);
        };
        let step = |dev: &Dev, op: &str, rev, epoch, to: &str| {
            shared_op(dev, op, |env, sh| {
                let mv = Move::Advance(to.into());
                advance_shared(env, sh, "t-1-r1", rev, epoch, mv)
            })
        };
        let take = |dev: &Dev, op: &str, holder: &str| {
            shared_op(dev, op, |env, sh| {
                result(claim_shared(env, sh, "t-1-r1", Some(holder)))
            })
        };
        ada_starts(&a);
        result(step(&a, "to-plan", 0, 1, "02-plan"));
        shared_op(&a, "ok", |env, _| approve(env, "t-1-r1", 1).unwrap());
        result(step(&a, "to-test", 1, 1, "03-test"));
        check(&a, 1);

        let taken = take(&b, "take", &ada);
        assert_eq!((taken.epoch, taken.from), (2, Some(ada.clone())));
        let author = ["log", "-1", "--format=%an", "main"];
        assert_eq!(out(&origin, &author), "Bob");
        let record = out(&origin, &["show", "main:ops/take.json"]);
        assert!(record.contains("\"actor\": \"Bob <"), "{record}");
        let run = b.journal.read().unwrap().runs["t-1-r1"].clone();
        assert_eq!((run.lease.owner, run.lease.epoch), (bob.clone(), 2));
        assert_eq!((run.stage.as_str(), run.revision), ("03-test", 2));
        assert!(run.attempts.is_empty() && run.approvals.is_empty());
        let unverified = step(&b, "early", 2, 2, "04-done").map(|_| ());
        assert!(
            matches!(unverified, Err(DomainError::Run(RunError::MissingEvidence))),
            "{unverified:?}"
        );

        let tip = out(&origin, &["rev-parse", "main"]);
        let got = step(&a, "stale", 2, 1, "04-done").map(|_| ());
        assert!(
            matches!(got, Err(DomainError::Run(RunError::Fenced))),
            "{got:?}"
        );
        assert_eq!(out(&origin, &["rev-parse", "main"]), tip);

        // Once with Bob finishing the run, once with Ada taking it back first.
        if !take_back {
            check(&b, 2);
            let done = result(step(&b, "done", 2, 2, "04-done"));
            assert_eq!(done.stage, "04-done");
            continue;
        }

        // The old holder takes it back: its journal is re-synced, its evidence dropped.
        assert_eq!(take(&a, "back", &bob).epoch, 3);
        let run = a.journal.read().unwrap().runs["t-1-r1"].clone();
        assert_eq!((run.lease.owner, run.lease.epoch), (ada.clone(), 3));
        assert!(run.attempts.is_empty() && run.approvals.is_empty());
        check(&a, 3);
        let done = result(step(&a, "done", 2, 3, "04-done"));
        assert_eq!(done.stage, "04-done");
    }
}

#[test]
fn same_owner_claim_makes_no_commit() {
    let (tmp, a, _b) = pair();
    let origin = tmp.path().join("origin.git");
    ada_starts(&a);
    let tip = out(&origin, &["rev-parse", "main"]);
    let journal = a.journal.read().unwrap();
    let taken = shared_op(&a, "again", |env, sh| {
        result(claim_shared(env, sh, "t-1-r1", None))
    });
    assert_eq!((taken.epoch, taken.from), (1, None));
    assert_eq!(out(&origin, &["rev-parse", "main"]), tip);
    assert_eq!(a.journal.read().unwrap(), journal);
}

#[test]
fn shared_abandon_frees_the_ticket_and_the_journal_follows() {
    let (tmp, a, _b) = pair();
    let origin = tmp.path().join("origin.git");
    ada_starts(&a);
    let gone = shared_op(&a, "drop", |env, sh| {
        result(advance_shared(env, sh, "t-1-r1", 0, 1, Move::Abandon))
    });
    assert_eq!(gone.status, RunStatus::Abandoned);
    let ticket = out(&origin, &["show", "main:tickets/T-1.md"]);
    assert!(ticket.contains("\nstatus: \"ready\"\n"), "{ticket}");
    assert!(ticket.contains("\nactive_run: null"), "{ticket}");
}

#[test]
fn a_refused_journal_names_the_op_and_a_replay_completes_it() {
    let (tmp, a, _b) = pair();
    ada_starts(&a);
    let state_dir = tmp.path().join(format!("{}-state", a.actor.name));
    let file = state_dir.join(PROJECT).join("journal.jsonl");
    let writable = std::fs::metadata(&file).unwrap().permissions();
    let mut readonly = writable.clone();
    readonly.set_readonly(true);
    let block = || {
        shared_op(&a, "block", |env, sh| {
            advance_shared(env, sh, "t-1-r1", 0, 1, Move::Block)
        })
    };
    std::fs::set_permissions(&file, readonly).unwrap();
    let error = block().map(|_| ()).unwrap_err().to_string();
    assert!(error.contains("replay with --op block"), "{error}");
    std::fs::set_permissions(&file, writable).unwrap();
    assert_eq!(result(block()).status, RunStatus::Blocked);
    let run = a.journal.read().unwrap().runs["t-1-r1"].clone();
    assert_eq!((run.revision, run.status), (1, RunStatus::Blocked));
}

#[test]
fn a_taken_over_blocked_run_can_be_unblocked() {
    let (tmp, a, b) = pair();
    let origin = tmp.path().join("origin.git");
    let ada = format!("{} <{}>", a.actor.name, a.actor.email);
    ada_starts(&a);
    shared_op(&a, "block", |env, sh| {
        result(advance_shared(env, sh, "t-1-r1", 0, 1, Move::Block))
    });
    shared_op(&b, "take", |env, sh| {
        result(claim_shared(env, sh, "t-1-r1", Some(&ada)))
    });
    let free = shared_op(&b, "unblock", |env, sh| {
        result(advance_shared(env, sh, "t-1-r1", 1, 2, Move::Unblock))
    });
    assert_eq!(free.status, RunStatus::Active);
    let record = out(&origin, &["show", "main:ops/unblock.json"]);
    assert!(record.contains("\"actor\": \"Bob <"), "{record}");
}

/// A run this journal made on its own, under the id the shared repo gives T-1's first run.
fn local_only_run(dev: &Dev) {
    shared_op(dev, "local", |env, _| {
        set_ticket_status(env, "x", TicketStatus::Ready).unwrap();
        let started = Event::RunStarted {
            run: "t-1-r1".into(),
            ticket: "x".into(),
            stage: "01-intake".into(),
            workflow: bundle_digest(&bundle_snapshot(env.ctx).unwrap()),
            owner: env.owner.clone(),
            expires: None,
        };
        env.journal.transact(|_| Ok(vec![started])).unwrap();
    });
}

fn is_local_only<T: std::fmt::Debug>(result: Result<T, DomainError>) {
    let error = result.unwrap_err().to_string();
    assert!(error.contains("local-only run"), "{error}");
}

#[test]
fn a_new_shared_run_never_adopts_a_local_only_run() {
    let (tmp, a, _b) = pair();
    let origin = tmp.path().join("origin.git");
    local_only_run(&a);
    let tip = out(&origin, &["rev-parse", "main"]);
    shared_op(&a, "start", |env, sh| {
        set_ticket_status(env, TICKET, TicketStatus::Ready).unwrap();
        is_local_only(start_shared(env, sh, TICKET));
    });
    assert_eq!(out(&origin, &["rev-parse", "main"]), tip);
}

#[test]
fn a_local_only_run_is_not_shown_or_moved_as_the_shared_one() {
    let (tmp, a, b) = pair();
    let origin = tmp.path().join("origin.git");
    local_only_run(&b);
    ada_starts(&a);
    git(&b.ctx_root, &["pull", "-q"]);
    let tip = out(&origin, &["rev-parse", "main"]);
    let journal = b.journal.read().unwrap();
    let ada = format!("{} <{}>", a.actor.name, a.actor.email);
    shared_op(&b, "take", |env, sh| {
        is_local_only(status(env, "x"));
        is_local_only(approve(env, "t-1-r1", 0));
        is_local_only(verify(env, "t-1-r1", 1, "check", &AtomicBool::new(false)));
        is_local_only(holding(env, Some(sh), "t-1-r1"));
        is_local_only(claim_shared(env, sh, "t-1-r1", Some(&ada)));
        is_local_only(advance_shared(env, sh, "t-1-r1", 0, 1, Move::Block));
    });
    assert_eq!(out(&origin, &["rev-parse", "main"]), tip);
    assert_eq!(b.journal.read().unwrap(), journal);
}

#[test]
fn shared_start_refuses_a_dirty_tree() {
    let (tmp, a, _b) = pair();
    let origin = tmp.path().join("origin.git");
    let tip = out(&origin, &["rev-parse", "main"]);
    std::fs::write(a.ctx_root.join("stray.md"), "x\n").unwrap();
    let error = shared_op(&a, "start", |env, sh| {
        set_ticket_status(env, TICKET, TicketStatus::Ready).unwrap();
        start_shared(env, sh, TICKET).map(drop).unwrap_err()
    });
    assert!(error.to_string().contains("uncommitted changes"), "{error}");
    assert_eq!(out(&origin, &["rev-parse", "main"]), tip);
    assert!(a.journal.read().unwrap().runs.is_empty());
}
