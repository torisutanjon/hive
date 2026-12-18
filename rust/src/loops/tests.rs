use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::sync::Barrier;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use tempfile::TempDir;

use super::*;
use crate::agents::{ADAPTERS_FILE, AgentError, load_bindings};
use crate::context::OnExhaustion;
use crate::journal::Journal;
use crate::machine::{Limit, LoopState, TicketStatus};
use crate::runtime::tests::{Fix, PROJECT, begin, env, fix, git, good_receipt, now};

const PASS: &str = r#"{"schema_version":1,"verdict":"pass"}"#;
const FAIL: &str = r#"{"schema_version":1,"verdict":"fail"}"#;

fn say(json: &str) -> Vec<String> {
    vec!["/usr/bin/printf".into(), "%s".into(), json.into()]
}

/// Writes `<state_dir>/adapters.yaml` (0600) and loads it. Each slice is `[executable, argv...]`.
fn bind(
    f: &Fix,
    planner: &[String],
    executor: &[String],
    verifier: &[String],
) -> Result<Bindings, AgentError> {
    let quote = |s: &[String]| serde_json::to_string(s).unwrap();
    let mut yaml = String::from("schema_version: 1\nadapters:\n");
    for (id, cmd) in [
        ("mock-plan", planner),
        ("mock-exec", executor),
        ("mock-verify", verifier),
    ] {
        yaml.push_str(&format!(
            "  {id}: {{executable: {}, argv: {}, env: [\"PATH\"], timeout_seconds: 30, max_output_bytes: 4096}}\n",
            serde_json::to_string(&cmd[0]).unwrap(),
            quote(&cmd[1..]),
        ));
    }
    let path = f.state_dir.join(ADAPTERS_FILE);
    std::fs::write(&path, yaml).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    load_bindings(&f.state_dir)
}

/// run_loop on an already started `looping` run with owner "me", epoch 1.
fn go(f: &Fix, run: &str, b: &Bindings, cancel: &AtomicBool) -> Result<LoopView, DomainError> {
    let (r, n) = (good_receipt(f), &now);
    run_loop(&env(f, "looping", Some(&r), n), b, run, 1, cancel)
}

fn loop_state(f: &Fix, run: &str) -> Option<LoopState> {
    f.journal.read().unwrap().runs[run].loop_state.clone()
}

fn mocks(f: &Fix) -> Result<Bindings, AgentError> {
    let planner = ["/usr/bin/touch".to_string(), "spawned.marker".to_string()];
    bind(f, &planner, &say(PASS), &say(PASS))
}

#[test]
fn g1_invalid_policy_rejected_before_any_spawn() {
    const YAML: &str = "metadata is not valid YAML";
    const RANGE: &str = "loop limit out of range";
    let rows = [
        ("on_exhaustion:", "surprise: 1, on_exhaustion:", YAML),
        ("max_iterations: 3", "max_iterations: 0", RANGE),
        (
            "max_duration_seconds: 60",
            "max_duration_seconds: 14401",
            RANGE,
        ),
        ("on_exhaustion: require_human", "on_exhaustion: retry", YAML),
        (", verifier: mock-verify", "", YAML),
        (
            "planner: mock-plan",
            "planner: Bad/Id",
            "invalid role adapter",
        ),
        ("loop: {", "# {", "no loop policy"),
    ];
    for (from, to, want) in rows {
        let f = fix();
        let path = f.ctx_root.join("workflows/looping/workflow.yaml");
        let yaml = std::fs::read_to_string(&path).unwrap();
        assert!(yaml.contains(from), "{from}");
        std::fs::write(&path, yaml.replace(from, to)).unwrap();
        let v = begin(&f, "looping");
        let b = mocks(&f).unwrap();
        let before = f.journal.read().unwrap();
        let err = go(&f, &v.run, &b, &AtomicBool::new(false))
            .unwrap_err()
            .to_string();
        assert!(err.ends_with(want), "{to}: got {err}");
        assert_eq!(f.journal.read().unwrap(), before, "{to}");
        assert!(loop_state(&f, &v.run).is_none(), "{to}");
        assert!(!f.app_root.join("spawned.marker").exists(), "{to}");
    }

    let f = fix();
    begin(&f, "looping");
    mocks(&f).unwrap();
    let before = f.journal.read().unwrap();
    let path = f.state_dir.join(ADAPTERS_FILE);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let err = load_bindings(&f.state_dir).unwrap_err().to_string();
    assert_eq!(
        err,
        "adapter bindings must be a private regular file (0600)"
    );
    assert_eq!(f.journal.read().unwrap(), before);
    assert!(!f.app_root.join("spawned.marker").exists());
}

#[test]
fn g2_mock_run_succeeds_on_second_iteration() {
    const SCRIPT: &str =
        r#"if grep -q "\"iteration\":1," ; then printf %s "$0"; else printf %s "$1"; fi"#;
    let f = fix();
    let v = begin(&f, "looping");
    let verifier = ["/bin/sh", "-c", SCRIPT, FAIL, PASS].map(String::from);
    let b = bind(&f, &say(PASS), &say(PASS), &verifier).unwrap();
    let cancel = AtomicBool::new(false);

    let view = go(&f, &v.run, &b, &cancel).unwrap();
    assert_eq!(view.stopped, Some(StopReason::Succeeded));
    assert_eq!((view.iterations, view.invocations), (2, 6));

    let ls = loop_state(&f, &v.run).unwrap();
    let got: Vec<_> = ls
        .dispatches
        .iter()
        .map(|d| (d.role, d.iteration))
        .collect();
    let (p, e, r) = (Role::Planner, Role::Executor, Role::Verifier);
    assert_eq!(got, [(p, 1), (e, 1), (r, 1), (p, 2), (e, 2), (r, 2)]);
    assert!(
        ls.dispatches
            .iter()
            .all(|d| d.finished.is_some() && d.pgid.is_some())
    );
    let attempts = f.journal.read().unwrap().runs[&v.run].attempts.clone();
    assert_eq!(attempts.iter().filter(|a| a.command == "check").count(), 2);

    assert_eq!(go(&f, &v.run, &b, &cancel).unwrap(), view);
    assert_eq!(loop_state(&f, &v.run).unwrap().dispatches.len(), 6);
}

const LOOP_LINE: &str = "loop: {max_iterations: 3, max_duration_seconds: 60, max_agent_invocations: 9, no_progress_limit: 3, on_exhaustion: require_human}";

/// Runs the looping workflow with `policy` and the given executor and verifier.
fn limited(
    policy: &str,
    executor: &[String],
    verifier: &[String],
) -> (Fix, String, Result<LoopView, DomainError>) {
    let f = fix();
    let path = f.ctx_root.join("workflows/looping/workflow.yaml");
    let yaml = std::fs::read_to_string(&path).unwrap();
    assert!(yaml.contains(LOOP_LINE));
    let loop_line = format!("loop: {{{policy}, on_exhaustion: require_human}}");
    std::fs::write(&path, yaml.replace(LOOP_LINE, &loop_line)).unwrap();
    let v = begin(&f, "looping");
    let b = bind(&f, &say(PASS), executor, verifier).unwrap();
    let r = go(&f, &v.run, &b, &AtomicBool::new(false));
    (f, v.run, r)
}

fn gone(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(s) => s.contains(") Z"),
    }
}

#[test]
fn g3_each_limit_records_require_human() {
    let exhausted = |limit| StopReason::Exhausted {
        limit,
        action: OnExhaustion::RequireHuman,
    };

    let (_, _, r) = limited(
        "max_iterations: 2, max_duration_seconds: 60, max_agent_invocations: 150, no_progress_limit: 50",
        &say(PASS),
        &say(FAIL),
    );
    let view = r.unwrap();
    assert_eq!(view.stopped, Some(exhausted(Limit::MaxIterations)));
    assert_eq!((view.iterations, view.invocations), (2, 6));

    let (_, _, r) = limited(
        "max_iterations: 3, max_duration_seconds: 60, max_agent_invocations: 4, no_progress_limit: 3",
        &say(PASS),
        &say(FAIL),
    );
    let view = r.unwrap();
    assert_eq!(view.stopped, Some(exhausted(Limit::MaxAgentInvocations)));
    assert_eq!(view.invocations, 4);

    let sleeper = ["/bin/sh", "-c", "sleep 100 & echo $! > gc.pid; sleep 100"].map(String::from);
    let started = Instant::now();
    let (f, run, r) = limited(
        "max_iterations: 3, max_duration_seconds: 1, max_agent_invocations: 9, no_progress_limit: 3",
        &sleeper,
        &say(FAIL),
    );
    let view = r.unwrap();
    assert_eq!(view.stopped, Some(exhausted(Limit::MaxDurationSeconds)));
    assert!(started.elapsed() < Duration::from_secs(5));
    let pgid = loop_state(&f, &run).unwrap().dispatches[1].pgid.unwrap();
    let pid: u32 = std::fs::read_to_string(f.app_root.join("gc.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !(gone(pgid) && gone(pid)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(gone(pgid) && gone(pid), "executor group survived");
}

#[test]
fn g4_unchanged_failure_hits_no_progress_limit() {
    let repeated =
        say(r#"{"schema_version":1,"verdict":"fail","failing_gates":["check","check"]}"#);
    let (_, _, r) = limited(
        "max_iterations: 10, max_duration_seconds: 60, max_agent_invocations: 150, no_progress_limit: 2",
        &say(PASS),
        &repeated,
    );
    let view = r.unwrap();
    let stopped = StopReason::Exhausted {
        limit: Limit::NoProgressLimit,
        action: OnExhaustion::RequireHuman,
    };
    assert_eq!(view.stopped, Some(stopped));
    assert_eq!((view.iterations, view.streak), (2, 2));

    let changing = [
        "/bin/sh",
        "-c",
        r#"date +%s%N >> progress.txt; printf %s "$0""#,
        FAIL,
    ]
    .map(String::from);
    let (_, _, r) = limited(
        "max_iterations: 3, max_duration_seconds: 60, max_agent_invocations: 150, no_progress_limit: 2",
        &say(PASS),
        &changing,
    );
    let view = r.unwrap();
    let exhausted = StopReason::Exhausted {
        limit: Limit::MaxIterations,
        action: OnExhaustion::RequireHuman,
    };
    assert_eq!(view.stopped, Some(exhausted));
    assert_eq!(view.iterations, 3);
}

#[test]
fn g4_fingerprint_order_and_components() {
    let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let base = loop_fingerprint("t", &ids(&["check", "b"]), FailureClass::GateFailed);
    let same = loop_fingerprint(
        "t",
        &ids(&["b", "check", "check"]),
        FailureClass::GateFailed,
    );
    assert_eq!(base, same);
    let tree = loop_fingerprint("u", &ids(&["check", "b"]), FailureClass::GateFailed);
    assert_ne!(base, tree);
    let gates = loop_fingerprint("t", &ids(&["check"]), FailureClass::GateFailed);
    assert_ne!(base, gates);
    let class = loop_fingerprint("t", &ids(&["check", "b"]), FailureClass::VerifierRejected);
    assert_ne!(base, class);
}

/// The journal line (one transaction) holding the last finish also holds the stop.
fn assert_stop_committed_with_finish(f: &Fix) {
    let path = f.state_dir.join(PROJECT).join("journal.jsonl");
    let journal = std::fs::read_to_string(path).unwrap();
    let line = journal
        .lines()
        .rfind(|l| l.contains("\"dispatch_finished\""))
        .expect("a finished dispatch");
    assert!(
        line.contains("\"loop_stopped\""),
        "stop committed apart: {line}"
    );
}

#[test]
fn g10_deciding_finish_and_stop_share_one_transaction() {
    const DENIED: &str = r#"{"schema_version":1,"verdict":"fail","class":"permission_denied"}"#;
    let f = fix();
    let v = begin(&f, "looping");
    let b = bind(&f, &say(DENIED), &say(PASS), &say(PASS)).unwrap();
    let view = go(&f, &v.run, &b, &AtomicBool::new(false)).unwrap();
    let class = FailureClass::PermissionDenied;
    assert_eq!(view.stopped, Some(StopReason::Failure { class }));
    assert_stop_committed_with_finish(&f);

    let f = fix();
    let v = begin(&f, "looping");
    let b = bind(&f, &say(PASS), &say(PASS), &say(PASS)).unwrap();
    let view = go(&f, &v.run, &b, &AtomicBool::new(false)).unwrap();
    assert_eq!(view.stopped, Some(StopReason::Succeeded));
    assert_stop_committed_with_finish(&f);

    let (f, _, r) = limited(
        "max_iterations: 10, max_duration_seconds: 60, max_agent_invocations: 150, no_progress_limit: 2",
        &say(PASS),
        &say(FAIL),
    );
    let stopped = StopReason::Exhausted {
        limit: Limit::NoProgressLimit,
        action: OnExhaustion::RequireHuman,
    };
    assert_eq!(r.unwrap().stopped, Some(stopped));
    assert_stop_committed_with_finish(&f);
}

#[test]
fn g11_recording_renews_the_lease() {
    let f = fix();
    let v = begin(&f, "looping");
    let b = bind(&f, &say(PASS), &say(PASS), &say(PASS)).unwrap();
    // Every read of the clock moves it on; the whole run outlasts the first lease.
    let clock = std::cell::Cell::new(100);
    let tick = || {
        clock.set(clock.get() + machine::LEASE_TTL / 8);
        clock.get()
    };
    let r = good_receipt(&f);
    let e = env(&f, "looping", Some(&r), &tick);
    let view = run_loop(&e, &b, &v.run, 1, &AtomicBool::new(false)).unwrap();
    assert_eq!(view.stopped, Some(StopReason::Succeeded));
    let first_expiry = 100 + machine::LEASE_TTL / 8 + machine::LEASE_TTL;
    assert!(clock.get() > first_expiry);
}

#[test]
fn g5_intent_durable_and_resume_keeps_budgets() {
    const SCRIPT: &str = r#"grep -q "\"dispatch_intent\"" "$0" && printf %s "$1""#;
    let f = fix();
    let v = begin(&f, "looping");

    // (a) the planner sees its own intent on disk at launch.
    let journal = f.state_dir.join(PROJECT).join("journal.jsonl");
    let path = journal.to_string_lossy().into_owned();
    let planner = ["/bin/sh", "-c", SCRIPT, path.as_str(), PASS].map(String::from);
    let b = bind(&f, &planner, &say(PASS), &say(PASS)).unwrap();
    let view = go(&f, &v.run, &b, &AtomicBool::new(false)).unwrap();
    assert_eq!(view.stopped, Some(StopReason::Succeeded));

    // (b) a resumed run keeps its budgets and runs one more dispatch, then stops.
    let f = fix();
    let v = begin(&f, "looping");
    let budgets = LoopPolicy {
        max_iterations: 5,
        max_duration_seconds: 60,
        max_agent_invocations: 4,
        no_progress_limit: 5,
        on_exhaustion: OnExhaustion::RequireHuman,
    };
    let run = v.run.clone();
    let intent = |inv, role, iteration| Event::DispatchIntent {
        run: run.clone(),
        epoch: 1,
        inv,
        role,
        iteration,
        binding_hash: "h".into(),
    };
    let finish = |inv, elapsed_ms, fingerprint: Option<&str>| Event::DispatchFinished {
        run: run.clone(),
        epoch: 1,
        inv,
        outcome: Outcome::Passed,
        class: fingerprint.map(|_| FailureClass::GateFailed),
        failing_gates: Vec::new(),
        elapsed_ms,
        fingerprint: fingerprint.map(String::from),
    };
    let (p, e, r) = (Role::Planner, Role::Executor, Role::Verifier);
    let history = vec![
        Event::LoopStarted {
            run: run.clone(),
            epoch: 1,
            budgets,
            worktree: "wt".into(),
        },
        intent(0, p, 1),
        finish(0, 0, None),
        intent(1, e, 1),
        finish(1, 0, None),
        intent(2, r, 1),
        finish(2, 5000, Some("x")),
    ];
    f.journal.transact(|_| Ok(history)).unwrap();
    let journal = Journal::open(&f.state_dir, PROJECT, &[&f.ctx_root, &f.app_root]).unwrap();
    let (receipt, n) = (good_receipt(&f), &now);
    let env = Env {
        ctx: &f.ctx,
        app: &f.app,
        project_id: PROJECT,
        workflow: "looping",
        journal: &journal,
        receipt: Some(&receipt),
        owner: "me".into(),
        now: n,
    };
    let b = bind(&f, &say(PASS), &say(PASS), &say(PASS)).unwrap();
    let view = run_loop(&env, &b, &run, 1, &AtomicBool::new(false)).unwrap();
    let stopped = StopReason::Exhausted {
        limit: Limit::MaxAgentInvocations,
        action: OnExhaustion::RequireHuman,
    };
    assert_eq!(view.stopped, Some(stopped));
    assert_eq!((view.iterations, view.invocations), (2, 4));
    assert!(view.active_ms >= 5000);
    assert_eq!(view.streak, 1);
    let ls = loop_state(&f, &run).unwrap();
    assert_eq!((ls.dispatches[3].role, ls.dispatches[3].iteration), (p, 2));

    // (c) an open dispatch whose group is gone stops unresolved and replays nothing.
    let f = fix();
    let v = begin(&f, "looping");
    let mut reaped = std::process::Command::new("/usr/bin/true").spawn().unwrap();
    reaped.wait().unwrap();
    let run = v.run.clone();
    let history = vec![
        Event::LoopStarted {
            run: run.clone(),
            epoch: 1,
            budgets,
            worktree: "wt".into(),
        },
        Event::DispatchIntent {
            run: run.clone(),
            epoch: 1,
            inv: 0,
            role: p,
            iteration: 1,
            binding_hash: "h".into(),
        },
        Event::DispatchLaunched {
            run: run.clone(),
            epoch: 1,
            inv: 0,
            pgid: reaped.id(),
        },
    ];
    f.journal.transact(|_| Ok(history)).unwrap();
    let b = mocks(&f).unwrap();
    let view = go(&f, &run, &b, &AtomicBool::new(false)).unwrap();
    assert_eq!(view.stopped, Some(StopReason::Unresolved { inv: 0 }));
    assert_eq!(loop_state(&f, &run).unwrap().dispatches.len(), 1);
    assert!(!f.app_root.join("spawned.marker").exists());
}

#[test]
fn g6_classify_table() {
    let reply = |verdict, gates: &[&str], class| AgentReply {
        schema_version: 1,
        verdict,
        failing_gates: gates.iter().map(|g| g.to_string()).collect(),
        class,
    };
    let dispatched = |outcome, reply| Dispatched {
        inv: 0,
        outcome,
        reply,
        by_budget: false,
    };
    let fail = |class| StopReason::Failure { class };
    let (p, e, r) = (Role::Planner, Role::Executor, Role::Verifier);
    let (pass, no_fail) = (Verdict::Pass, Verdict::Fail);

    let ok = Some(reply(pass, &[], None));
    assert_eq!(
        classify(p, &dispatched(Outcome::Passed, ok)),
        Step::Continue
    );
    let bad = || Some(reply(no_fail, &[], None));
    let got = classify(p, &dispatched(Outcome::Passed, bad()));
    assert_eq!(got, Step::Stop(fail(FailureClass::Ambiguous)));
    let got = classify(e, &dispatched(Outcome::Passed, bad()));
    assert_eq!(got, Step::Stop(fail(FailureClass::Ambiguous)));
    let stop = Some(reply(no_fail, &[], Some(FailureClass::PermissionDenied)));
    let got = classify(p, &dispatched(Outcome::Passed, stop));
    assert_eq!(got, Step::Stop(fail(FailureClass::PermissionDenied)));
    let stop = Some(reply(pass, &[], Some(FailureClass::InvalidPolicy)));
    let got = classify(e, &dispatched(Outcome::Passed, stop));
    assert_eq!(got, Step::Stop(fail(FailureClass::InvalidPolicy)));
    let none = Some(reply(no_fail, &[], Some(FailureClass::Ambiguous)));
    let got = classify(r, &dispatched(Outcome::Passed, none));
    assert_eq!(got, Step::Stop(fail(FailureClass::Ambiguous)));

    let rejected = Some(reply(no_fail, &[], None));
    let got = classify(r, &dispatched(Outcome::Passed, rejected));
    assert_eq!(got, Step::Fail(FailureClass::VerifierRejected, Vec::new()));
    let gated = Some(reply(no_fail, &["check"], None));
    let got = classify(r, &dispatched(Outcome::Passed, gated));
    assert_eq!(
        got,
        Step::Fail(FailureClass::GateFailed, vec!["check".into()])
    );
    let kept = Some(reply(no_fail, &[], Some(FailureClass::GateFailed)));
    let got = classify(r, &dispatched(Outcome::Passed, kept));
    assert_eq!(got, Step::Fail(FailureClass::GateFailed, Vec::new()));

    let timed = Dispatched {
        inv: 0,
        outcome: Outcome::TimedOut,
        reply: None,
        by_budget: true,
    };
    let got = classify(e, &timed);
    let limit = StopReason::Exhausted {
        limit: Limit::MaxDurationSeconds,
        action: OnExhaustion::RequireHuman,
    };
    assert_eq!(got, Step::Stop(limit));
}

#[test]
fn g6_stop_classes_never_retry() {
    for class in [
        "permission_denied",
        "invalid_policy",
        "missing_credentials",
        "ambiguous",
    ] {
        let f = fix();
        let v = begin(&f, "looping");
        let planner = say(&format!(
            r#"{{"schema_version":1,"verdict":"fail","class":"{class}"}}"#
        ));
        let b = bind(&f, &planner, &say(PASS), &say(PASS)).unwrap();
        let cancel = AtomicBool::new(false);
        let view = go(&f, &v.run, &b, &cancel).unwrap();
        let want: FailureClass = serde_json::from_str(&format!("\"{class}\"")).unwrap();
        assert_eq!(view.stopped, Some(StopReason::Failure { class: want }));
        assert_eq!(view.invocations, 1, "{class}");
        assert_eq!(go(&f, &v.run, &b, &cancel).unwrap(), view, "{class}");
        assert_eq!(loop_state(&f, &v.run).unwrap().dispatches.len(), 1);
    }

    let f = fix();
    let v = begin(&f, "looping");
    let verifier = say(r#"{"schema_version":1,"verdict":"fail","class":"missing_credentials"}"#);
    let b = bind(&f, &say(PASS), &say(PASS), &verifier).unwrap();
    let view = go(&f, &v.run, &b, &AtomicBool::new(false)).unwrap();
    let stop = StopReason::Failure {
        class: FailureClass::MissingCredentials,
    };
    assert_eq!(view.stopped, Some(stop));
    assert_eq!(view.invocations, 3);
}

#[test]
fn g7_cancel_kills_tree_and_stops() {
    let f = fix();
    let v = begin(&f, "looping");
    let executor = ["/bin/sh", "-c", "sleep 100 & echo $! > gc.pid; sleep 100"]
        .map(String::from)
        .to_vec();
    let b = bind(&f, &say(PASS), &executor, &say(PASS)).unwrap();
    let cancel = AtomicBool::new(false);
    let pid_file = f.app_root.join("gc.pid");
    let view = std::thread::scope(|s| {
        s.spawn(|| {
            for _ in 0..500 {
                let ready = std::fs::read_to_string(&pid_file)
                    .is_ok_and(|t| t.trim().parse::<u32>().is_ok());
                if ready {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        go(&f, &v.run, &b, &cancel).unwrap()
    });
    assert_eq!(view.stopped, Some(StopReason::Cancelled));
    let ls = loop_state(&f, &v.run).unwrap();
    assert_eq!(ls.dispatches.len(), 2, "no verifier after cancel");
    let pgid = ls.dispatches[1].pgid.expect("executor pgid recorded");
    let grandchild: u32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(!agents::group_alive(pgid), "executor group survived");
    assert!(gone(grandchild), "grandchild survived");
    assert_eq!(go(&f, &v.run, &b, &cancel).unwrap(), view);
    assert_eq!(loop_state(&f, &v.run).unwrap().dispatches.len(), 2);
}

#[test]
fn g8_one_mutator_and_fenced_takeover() {
    const LOOP_BUDGETS: LoopPolicy = LoopPolicy {
        max_iterations: 3,
        max_duration_seconds: 60,
        max_agent_invocations: 9,
        no_progress_limit: 3,
        on_exhaustion: OnExhaustion::RequireHuman,
    };
    // (a) two runs in one worktree: exactly one loop is admitted.
    let f = fix();
    let (r, n) = (good_receipt(&f), &now);
    let e = env(&f, "looping", Some(&r), n);
    let v1 = begin(&f, "looping");
    runtime::set_ticket_status(&e, "T-2", TicketStatus::Ready).unwrap();
    let v2 = runtime::start(&e, "T-2").unwrap();
    let planner = ["/bin/sh", "-c", r#"sleep 1; printf %s "$0""#, PASS].map(String::from);
    let b = bind(&f, &planner, &say(PASS), &say(PASS)).unwrap();
    let barrier = Barrier::new(2);
    let attempt = |run: &str| {
        let e = env(&f, "looping", Some(&r), &now);
        barrier.wait();
        run_loop(&e, &b, run, 1, &AtomicBool::new(false))
    };
    let (ra, rb) = std::thread::scope(|s| {
        let ha = s.spawn(|| attempt(&v1.run));
        let hb = s.spawn(|| attempt(&v2.run));
        (ha.join().unwrap(), hb.join().unwrap())
    });
    let outcomes = [(v1.run.clone(), ra), (v2.run.clone(), rb)];
    let (wins, losses): (Vec<_>, Vec<_>) = outcomes.into_iter().partition(|(_, o)| o.is_ok());
    assert_eq!(wins.len(), 1, "exactly one mutator");
    assert_eq!(
        wins[0].1.as_ref().unwrap().stopped,
        Some(StopReason::Succeeded)
    );
    let (lost_run, lost) = &losses[0];
    assert_eq!(
        lost.as_ref().unwrap_err().to_string(),
        "another run is mutating this working tree"
    );
    assert!(loop_state(&f, lost_run).is_none());

    // (b) a prior owner whose dispatch group is alive cannot be taken over, and is never replayed.
    let f = fix();
    let v = begin(&f, "looping");
    let r = good_receipt(&f);
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .process_group(0)
        .spawn()
        .unwrap();
    let pgid = child.id();
    f.journal
        .transact(|_| {
            Ok(vec![
                Event::LoopStarted {
                    run: v.run.clone(),
                    epoch: 1,
                    budgets: LOOP_BUDGETS,
                    worktree: "w".into(),
                },
                Event::DispatchIntent {
                    run: v.run.clone(),
                    epoch: 1,
                    inv: 0,
                    role: Role::Planner,
                    iteration: 1,
                    binding_hash: "h".into(),
                },
                Event::DispatchLaunched {
                    run: v.run.clone(),
                    epoch: 1,
                    inv: 0,
                    pgid,
                },
            ])
        })
        .unwrap();
    let late = || 100 + machine::LEASE_TTL + 1;
    let other = Env {
        owner: "other".into(),
        ..env(&f, "looping", Some(&r), &late)
    };
    let err = runtime::claim(&other, &v.run).unwrap_err();
    assert_eq!(err.to_string(), "a prior dispatch is still running");
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(runtime::claim(&other, &v.run).unwrap().epoch, 2);

    let mock_b = mocks(&f).unwrap();
    let fenced = run_loop(
        &env(&f, "looping", Some(&r), &late),
        &mock_b,
        &v.run,
        1,
        &AtomicBool::new(false),
    );
    assert!(fenced.is_err());
    assert_eq!(loop_state(&f, &v.run).unwrap().dispatches.len(), 1);

    let view = run_loop(&other, &mock_b, &v.run, 2, &AtomicBool::new(false)).unwrap();
    assert_eq!(view.stopped, Some(StopReason::Unresolved { inv: 0 }));
    assert_eq!(loop_state(&f, &v.run).unwrap().dispatches.len(), 1);
}

/// A fresh fixture whose app repo has a bare `origin` remote.
fn with_origin() -> (Fix, TempDir) {
    let f = fix();
    let origin = TempDir::new().unwrap();
    git(origin.path(), &["init", "-q", "--bare"]);
    let url = origin.path().to_str().unwrap();
    git(&f.app_root, &["remote", "add", "origin", url]);
    (f, origin)
}

fn git_stdout(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap()
}

fn set_policy(f: &Fix, policy: &str) {
    let path = f.ctx_root.join("workflows/looping/workflow.yaml");
    let yaml = std::fs::read_to_string(&path).unwrap();
    assert!(yaml.contains(LOOP_LINE));
    let loop_line = format!("loop: {{{policy}, on_exhaustion: require_human}}");
    std::fs::write(&path, yaml.replace(LOOP_LINE, &loop_line)).unwrap();
}

/// No remote refs, no merge commits, HEAD unchanged, every dispatch on a bound adapter.
fn assert_local(f: &Fix, origin: &Path, head: &str, b: &Bindings) {
    assert_eq!(git_stdout(origin, &["for-each-ref"]), "", "remote refs");
    assert_eq!(git_stdout(&f.app_root, &["log", "--merges"]), "", "merges");
    assert_eq!(
        git_stdout(&f.app_root, &["rev-parse", "HEAD"]),
        head,
        "HEAD"
    );
    let bound: Vec<String> = ["mock-plan", "mock-exec", "mock-verify"]
        .iter()
        .filter_map(|id| b.prepare(id, &f.app_root).unwrap())
        .map(|p| p.def_hash)
        .collect();
    for run in f.journal.read().unwrap().runs.values() {
        for d in run.loop_state.iter().flat_map(|ls| &ls.dispatches) {
            assert!(bound.contains(&d.binding_hash), "unbound dispatch");
        }
    }
}

#[test]
fn g9_local_only_and_unavailable_adapter() {
    const BUDGETS: LoopPolicy = LoopPolicy {
        max_iterations: 3,
        max_duration_seconds: 60,
        max_agent_invocations: 9,
        no_progress_limit: 3,
        on_exhaustion: OnExhaustion::RequireHuman,
    };
    let cancelled = StopReason::Cancelled;
    let no_cancel = || AtomicBool::new(false);

    // success
    let (f, origin) = with_origin();
    let v = begin(&f, "looping");
    let b = bind(&f, &say(PASS), &say(PASS), &say(PASS)).unwrap();
    let head = git_stdout(&f.app_root, &["rev-parse", "HEAD"]);
    let view = go(&f, &v.run, &b, &no_cancel()).unwrap();
    assert_eq!(view.stopped, Some(StopReason::Succeeded));
    assert_local(&f, origin.path(), &head, &b);

    // adapter failure
    let (f, origin) = with_origin();
    let v = begin(&f, "looping");
    let b = bind(&f, &["/bin/false".into()], &say(PASS), &say(PASS)).unwrap();
    let head = git_stdout(&f.app_root, &["rev-parse", "HEAD"]);
    let view = go(&f, &v.run, &b, &no_cancel()).unwrap();
    assert!(matches!(view.stopped, Some(StopReason::Failure { .. })));
    assert_local(&f, origin.path(), &head, &b);

    // exhaustion
    let (f, origin) = with_origin();
    set_policy(
        &f,
        "max_iterations: 1, max_duration_seconds: 60, max_agent_invocations: 9, no_progress_limit: 3",
    );
    let v = begin(&f, "looping");
    let b = bind(&f, &say(PASS), &say(PASS), &say(FAIL)).unwrap();
    let head = git_stdout(&f.app_root, &["rev-parse", "HEAD"]);
    let view = go(&f, &v.run, &b, &no_cancel()).unwrap();
    assert_eq!(
        view.stopped,
        Some(StopReason::Exhausted {
            limit: Limit::MaxIterations,
            action: OnExhaustion::RequireHuman,
        })
    );
    assert_local(&f, origin.path(), &head, &b);

    // resume: an unresolved planner intent is stopped, never replayed
    let (f, origin) = with_origin();
    let v = begin(&f, "looping");
    let b = mocks(&f).unwrap();
    let head = git_stdout(&f.app_root, &["rev-parse", "HEAD"]);
    let planner = b
        .prepare("mock-plan", &f.app_root)
        .unwrap()
        .unwrap()
        .def_hash;
    f.journal
        .transact(|_| {
            Ok(vec![
                Event::LoopStarted {
                    run: v.run.clone(),
                    epoch: 1,
                    budgets: BUDGETS,
                    worktree: "w".into(),
                },
                Event::DispatchIntent {
                    run: v.run.clone(),
                    epoch: 1,
                    inv: 0,
                    role: Role::Planner,
                    iteration: 1,
                    binding_hash: planner.clone(),
                },
            ])
        })
        .unwrap();
    let view = go(&f, &v.run, &b, &no_cancel()).unwrap();
    assert_eq!(view.stopped, Some(StopReason::Unresolved { inv: 0 }));
    assert_local(&f, origin.path(), &head, &b);

    // cancellation before any dispatch
    let (f, origin) = with_origin();
    let v = begin(&f, "looping");
    let b = mocks(&f).unwrap();
    let head = git_stdout(&f.app_root, &["rev-parse", "HEAD"]);
    let view = go(&f, &v.run, &b, &AtomicBool::new(true)).unwrap();
    assert_eq!(view.stopped, Some(cancelled));
    assert!(loop_state(&f, &v.run).unwrap().dispatches.is_empty());
    assert_local(&f, origin.path(), &head, &b);

    // a planner executable that does not exist is a recorded stop after one dispatch
    let (f, _origin) = with_origin();
    let v = begin(&f, "looping");
    let missing = ["/nonexistent/hive-mock".into()];
    let b = bind(&f, &missing, &say(PASS), &say(PASS)).unwrap();
    let view = go(&f, &v.run, &b, &no_cancel()).unwrap();
    let unavailable = StopReason::Failure {
        class: FailureClass::AdapterUnavailable,
    };
    assert_eq!(view.stopped, Some(unavailable.clone()));
    assert_eq!(loop_state(&f, &v.run).unwrap().dispatches.len(), 1);

    // a role whose adapter id is unbound is a recorded stop with no dispatch
    let (f, _origin) = with_origin();
    let path = f.ctx_root.join("workflows/looping/workflow.yaml");
    let yaml = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        yaml.replace("verifier: mock-verify", "verifier: mock-gone"),
    )
    .unwrap();
    let v = begin(&f, "looping");
    let b = mocks(&f).unwrap();
    let view = go(&f, &v.run, &b, &no_cancel()).unwrap();
    assert_eq!(view.stopped, Some(unavailable));
    assert!(loop_state(&f, &v.run).unwrap().dispatches.is_empty());
}

#[test]
fn g9_loop_sources_have_no_remote_calls() {
    let sources = [include_str!("../loops.rs"), include_str!("../agents.rs")];
    let forbidden = [
        "\"push\"",
        "\"merge\"",
        "\"pull\"",
        "\"fetch\"",
        "http://",
        "https://",
        "git push",
        "git merge",
    ];
    for src in sources {
        for needle in forbidden {
            assert!(!src.contains(needle), "{needle}");
        }
    }
}

#[test]
fn g12_tree_lock_spans_state_dirs() {
    const WAIT: &str =
        r#"touch started; while [ ! -f release ]; do sleep 0.02; done; printf %s "$0""#;
    const BUSY: &str = "another run is mutating this working tree";
    let (f, other) = (fix(), fix());
    let v = begin(&f, "looping");
    let w = begin(&other, "looping");
    let planner = ["/bin/sh", "-c", WAIT, PASS].map(String::from);
    let b = bind(&f, &planner, &say(PASS), &say(PASS)).unwrap();
    let mock_b = mocks(&other).unwrap();
    let (r, n) = (good_receipt(&other), &now);
    let second = Env {
        app: &f.app,
        ..env(&other, "looping", Some(&r), n)
    };
    let cancel = AtomicBool::new(false);
    std::thread::scope(|s| {
        let first = s.spawn(|| go(&f, &v.run, &b, &cancel));
        for _ in 0..500 {
            if f.app_root.join("started").exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let got = run_loop(&second, &mock_b, &w.run, 1, &cancel);
        std::fs::write(f.app_root.join("release"), "").unwrap();
        assert_eq!(got.unwrap_err().to_string(), BUSY);
        let view = first.join().unwrap().unwrap();
        assert_eq!(view.stopped, Some(StopReason::Succeeded));
    });
    assert!(loop_state(&other, &w.run).is_none());
}

#[test]
fn g12_orphan_child_keeps_the_tree_locked() {
    let dir = TempDir::new().unwrap();
    let lock = lock_tree(dir.path()).unwrap();
    let mut child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
    drop(lock);
    let busy = lock_tree(dir.path()).map(drop);
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(
        busy.unwrap_err().to_string(),
        "another run is mutating this working tree"
    );
    // A child spawned by a parallel test may hold the descriptor briefly.
    let deadline = Instant::now() + Duration::from_secs(5);
    while lock_tree(dir.path()).is_err() {
        assert!(Instant::now() < deadline, "tree still locked");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn g12_returning_releases_a_lock_an_unrelated_child_inherited() {
    let dir = TempDir::new().unwrap();
    let lock = TreeLock(lock_tree(dir.path()).unwrap());
    let mut child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
    drop(lock);
    let again = lock_tree(dir.path()).map(drop);
    child.kill().unwrap();
    child.wait().unwrap();
    again.unwrap();
}

#[test]
fn g13_gates_are_bounded_by_the_duration_budget() {
    let f = fix();
    set_policy(
        &f,
        "max_iterations: 3, max_duration_seconds: 1, max_agent_invocations: 2, no_progress_limit: 3",
    );
    let path = f.ctx_root.join("commands/check.yaml");
    let yaml = std::fs::read_to_string(&path).unwrap();
    let slow = yaml
        .replace("/usr/bin/true", "/bin/sleep")
        .replace("argv: []", "argv: [\"30\"]")
        .replace("timeout_seconds: 5", "timeout_seconds: 10");
    std::fs::write(&path, slow).unwrap();
    let v = begin(&f, "looping");
    let b = bind(&f, &say(PASS), &say(PASS), &say(PASS)).unwrap();
    let started = Instant::now();
    let view = go(&f, &v.run, &b, &AtomicBool::new(false)).unwrap();
    let stopped = StopReason::Exhausted {
        limit: Limit::MaxDurationSeconds,
        action: OnExhaustion::RequireHuman,
    };
    assert_eq!(view.stopped, Some(stopped));
    assert_eq!(view.invocations, 2);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn g14_resume_finishes_the_interrupted_iteration() {
    let (p, e, r) = (Role::Planner, Role::Executor, Role::Verifier);
    for done in [&[p][..], &[p, e]] {
        let f = fix();
        let v = begin(&f, "looping");
        let run = v.run.clone();
        let mut history = vec![Event::LoopStarted {
            run: run.clone(),
            epoch: 1,
            budgets: LoopPolicy {
                max_iterations: 1,
                max_duration_seconds: 60,
                max_agent_invocations: 9,
                no_progress_limit: 3,
                on_exhaustion: OnExhaustion::RequireHuman,
            },
            worktree: "wt".into(),
        }];
        for (inv, &role) in (0..).zip(done) {
            history.push(Event::DispatchIntent {
                run: run.clone(),
                epoch: 1,
                inv,
                role,
                iteration: 1,
                binding_hash: "h".into(),
            });
            history.push(Event::DispatchFinished {
                run: run.clone(),
                epoch: 1,
                inv,
                outcome: Outcome::Passed,
                class: None,
                failing_gates: Vec::new(),
                elapsed_ms: 0,
                fingerprint: None,
            });
        }
        f.journal.transact(|_| Ok(history)).unwrap();
        let b = bind(&f, &say(PASS), &say(PASS), &say(PASS)).unwrap();
        let view = go(&f, &run, &b, &AtomicBool::new(false)).unwrap();
        assert_eq!(view.stopped, Some(StopReason::Succeeded));
        let ls = loop_state(&f, &run).unwrap();
        let got: Vec<_> = ls
            .dispatches
            .iter()
            .map(|d| (d.role, d.iteration))
            .collect();
        assert_eq!(got, [(p, 1), (e, 1), (r, 1)]);
    }
}
