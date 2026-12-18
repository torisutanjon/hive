use super::*;
use crate::commands::Expect;
use crate::context::Gate;

use RunStatus as R;
use TicketStatus as T;

const ALL_T: [T; 7] = [
    T::Draft,
    T::Ready,
    T::InProgress,
    T::Blocked,
    T::InReview,
    T::Done,
    T::Cancelled,
];
const ALL_R: [R; 4] = [R::Active, R::Blocked, R::Complete, R::Abandoned];
const IDS: [&str; 7] = [
    "01-intake",
    "02-plan",
    "03-test",
    "04-implement",
    "05-verify",
    "06-review",
    "07-handoff",
];

fn fp() -> Fingerprint {
    Fingerprint {
        head: "h".into(),
        tree: "t".into(),
        workflow: "wf".into(),
    }
}

fn stage(id: &str, next: &[&str], rework: &[&str], gates: Vec<Gate>, approval: bool) -> Stage {
    Stage {
        id: id.into(),
        contract: String::new(),
        next: next.iter().map(|s| s.to_string()).collect(),
        rework: rework.iter().map(|s| s.to_string()).collect(),
        gates,
        approval,
    }
}

fn gate(command: &str, expect: Expect) -> Gate {
    Gate {
        command: command.into(),
        expect,
    }
}

/// The seed's seven stages, with a gate on 03-test (expect fail) and 05-verify (expect pass).
fn stages() -> Vec<Stage> {
    vec![
        stage("01-intake", &["02-plan"], &[], vec![], false),
        stage("02-plan", &["03-test"], &[], vec![], true),
        stage(
            "03-test",
            &["04-implement"],
            &[],
            vec![gate("t", Expect::Fail)],
            false,
        ),
        stage("04-implement", &["05-verify"], &[], vec![], false),
        stage(
            "05-verify",
            &["06-review"],
            &["04-implement"],
            vec![gate("v", Expect::Pass)],
            false,
        ),
        stage(
            "06-review",
            &["07-handoff"],
            &["02-plan", "04-implement", "05-verify"],
            vec![],
            true,
        ),
        stage("07-handoff", &[], &[], vec![], false),
    ]
}

fn finished(command: &str, outcome: Outcome) -> Attempt {
    Attempt {
        command: command.into(),
        revision: 3,
        epoch: 2,
        def_hash: "d".into(),
        finished: Some(Finished {
            outcome,
            post: fp(),
        }),
    }
}

/// A run at `at`, revision 3, lease epoch 2 held by "me" until 1000, with satisfied gates and approval.
fn fixture(at: &str) -> (State, Live) {
    let stage = stages().into_iter().find(|s| s.id == at).unwrap();
    let attempts = stage
        .gates
        .iter()
        .map(|g| match g.expect {
            Expect::Pass => finished(&g.command, Outcome::Passed),
            Expect::Fail => finished(&g.command, Outcome::Failed(1)),
        })
        .collect();
    let approvals = if stage.approval {
        vec![Approval {
            stage: at.into(),
            revision: 3,
            workflow: "wf".into(),
            subject: Some("s".into()),
        }]
    } else {
        vec![]
    };
    let run = RunState {
        id: "r1".into(),
        ticket: "k1".into(),
        stage: at.into(),
        status: R::Active,
        revision: 3,
        workflow: "wf".into(),
        lease: Lease {
            owner: "me".into(),
            epoch: 2,
            expires: 1000,
        },
        attempts,
        approvals,
        loop_state: None,
    };
    let state = State {
        tickets: [("k1".to_string(), T::InProgress)].into(),
        runs: [("r1".to_string(), run)].into(),
    };
    let live = Live {
        fingerprint: fp(),
        def_hashes: [
            ("t".to_string(), "d".to_string()),
            ("v".to_string(), "d".to_string()),
        ]
        .into(),
        subjects: [(at.to_string(), "s".to_string())].into(),
        now: 10,
    };
    (state, live)
}

fn me() -> Caller {
    Caller {
        owner: "me".into(),
        epoch: 2,
    }
}

fn adv(to: &str) -> Move {
    Move::Advance(to.into())
}

fn run_mut(state: &mut State) -> &mut RunState {
    state.runs.get_mut("r1").unwrap()
}

fn decide_at(
    state: &State,
    live: &Live,
    rev: u64,
    who: &Caller,
    mv: &Move,
) -> Result<Vec<Event>, RunError> {
    decide(state, &stages(), "r1", rev, who, mv, live)
}

#[test]
fn ticket_edges_table() {
    let allowed = [
        (T::Draft, T::Ready),
        (T::Draft, T::Cancelled),
        (T::Ready, T::Draft),
        (T::Ready, T::Cancelled),
        (T::Ready, T::InProgress),
        (T::InProgress, T::Blocked),
        (T::InProgress, T::InReview),
        (T::InProgress, T::Ready),
        (T::Blocked, T::InProgress),
        (T::Blocked, T::Ready),
        (T::Blocked, T::Cancelled),
        (T::InReview, T::Done),
        (T::InReview, T::InProgress),
    ];
    let mut pairs = 0;
    for from in ALL_T {
        for to in ALL_T {
            pairs += 1;
            assert_eq!(
                ticket_edge(from, to),
                allowed.contains(&(from, to)),
                "{from:?}->{to:?}"
            );
        }
    }
    assert_eq!(pairs, 49);
}

#[test]
fn run_edges_table() {
    let allowed = [
        (R::Active, R::Blocked),
        (R::Active, R::Complete),
        (R::Active, R::Abandoned),
        (R::Blocked, R::Active),
        (R::Blocked, R::Abandoned),
    ];
    let mut pairs = 0;
    for from in ALL_R {
        for to in ALL_R {
            pairs += 1;
            assert_eq!(
                run_edge(from, to),
                allowed.contains(&(from, to)),
                "{from:?}->{to:?}"
            );
        }
    }
    assert_eq!(pairs, 16);
}

#[test]
fn stage_pairs_table() {
    for from in IDS {
        let (state, live) = fixture(from);
        let def = stages().into_iter().find(|s| s.id == from).unwrap();
        for to in IDS {
            let got = decide_at(&state, &live, 3, &me(), &adv(to));
            assert_eq!(
                got.is_ok(),
                def.next.iter().any(|n| n == to),
                "advance {from}->{to}"
            );
            if let Err(e) = got {
                assert_eq!(e, RunError::IllegalMove, "advance {from}->{to}");
            }
            let got = decide_at(&state, &live, 3, &me(), &Move::Rework(to.into()));
            assert_eq!(
                got.is_ok(),
                def.rework.iter().any(|n| n == to),
                "rework {from}->{to}"
            );
            if let Err(e) = got {
                assert_eq!(e, RunError::IllegalMove, "rework {from}->{to}");
            }
        }
        let got = decide_at(&state, &live, 3, &me(), &Move::Complete);
        assert_eq!(got.is_ok(), def.next.is_empty(), "complete from {from}");
    }
}

#[test]
fn stale_revision_rejected() {
    let (state, live) = fixture("01-intake");
    let got = decide_at(&state, &live, 2, &me(), &adv("02-plan"));
    assert_eq!(got, Err(RunError::StaleRevision { current: 3 }));
}

#[test]
fn wrong_owner_rejected() {
    let (state, live) = fixture("01-intake");
    let who = Caller {
        owner: "you".into(),
        epoch: 2,
    };
    assert_eq!(
        decide_at(&state, &live, 3, &who, &adv("02-plan")),
        Err(RunError::NotOwner)
    );
}

#[test]
fn expired_lease_rejected() {
    let (state, mut live) = fixture("01-intake");
    live.now = 1000;
    assert_eq!(
        decide_at(&state, &live, 3, &me(), &adv("02-plan")),
        Err(RunError::LeaseExpired)
    );
}

#[test]
fn takeover_after_expiry_bumps_epoch() {
    let (mut state, _) = fixture("01-intake");
    assert_eq!(
        take_lease(&state, "r1", "you", 999),
        Err(RunError::NotOwner)
    );
    let events = take_lease(&state, "r1", "you", 1000).unwrap();
    assert_eq!(
        events,
        vec![Event::LeaseTaken {
            run: "r1".into(),
            owner: "you".into(),
            epoch: 3,
            expires: 1000 + LEASE_TTL
        }]
    );
    for e in &events {
        state.apply(e).unwrap();
    }
    assert_eq!(
        state.runs["r1"].lease,
        Lease {
            owner: "you".into(),
            epoch: 3,
            expires: 1000 + LEASE_TTL
        }
    );
    let (_, mut live) = fixture("01-intake");
    live.now = 1001;
    // the old holder is out; the new owner with the old epoch is fenced
    assert_eq!(
        decide_at(&state, &live, 3, &me(), &adv("02-plan")),
        Err(RunError::NotOwner)
    );
    let stale = Caller {
        owner: "you".into(),
        epoch: 2,
    };
    assert_eq!(
        decide_at(&state, &live, 3, &stale, &adv("02-plan")),
        Err(RunError::Fenced)
    );
    // same owner renews without a new epoch
    let renew = take_lease(&state, "r1", "you", 1002).unwrap();
    assert_eq!(
        renew,
        vec![Event::LeaseRenewed {
            run: "r1".into(),
            expires: 1002 + LEASE_TTL
        }]
    );
}

#[test]
fn illegal_stage_move_rejected() {
    let (state, live) = fixture("01-intake");
    assert_eq!(
        decide_at(&state, &live, 3, &me(), &adv("04-implement")),
        Err(RunError::IllegalMove)
    );
    assert_eq!(
        decide_at(&state, &live, 3, &me(), &Move::Rework("02-plan".into())),
        Err(RunError::IllegalMove)
    );
    assert_eq!(
        decide_at(&state, &live, 3, &me(), &Move::Complete),
        Err(RunError::IllegalMove)
    );
}

#[test]
fn missing_evidence_rejected() {
    let (mut state, live) = fixture("05-verify");
    run_mut(&mut state).attempts.clear();
    assert_eq!(
        decide_at(&state, &live, 3, &me(), &adv("06-review")),
        Err(RunError::MissingEvidence)
    );
    // an attempt that never finished is not evidence (interrupted, so stale)
    run_mut(&mut state).attempts.push(Attempt {
        finished: None,
        ..finished("v", Outcome::Passed)
    });
    assert_eq!(
        decide_at(&state, &live, 3, &me(), &adv("06-review")),
        Err(RunError::StaleEvidence)
    );
}

#[test]
fn stale_evidence_rejected() {
    let go = |edit: &dyn Fn(&mut State, &mut Live)| {
        let (mut state, mut live) = fixture("05-verify");
        edit(&mut state, &mut live);
        decide_at(&state, &live, 3, &me(), &adv("06-review"))
    };
    assert!(go(&|_, _| {}).is_ok());
    let stale = Err(RunError::StaleEvidence);
    assert_eq!(go(&|s, _| run_mut(s).attempts[0].revision = 2), stale);
    assert_eq!(go(&|s, _| run_mut(s).attempts[0].epoch = 1), stale);
    assert_eq!(
        go(&|s, _| run_mut(s).attempts[0].finished.as_mut().unwrap().post.tree = "other".into()),
        stale
    );
    assert_eq!(go(&|_, l| l.fingerprint.tree = "other".into()), stale);
    assert_eq!(
        go(&|_, l| {
            l.def_hashes.insert("v".into(), "other".into());
        }),
        stale
    );
    assert_eq!(
        go(&|s, _| run_mut(s).attempts[0].finished.as_mut().unwrap().outcome = Outcome::Failed(1)),
        stale
    );
}

#[test]
fn missing_approval_rejected() {
    let go = |edit: &dyn Fn(&mut State, &mut Live)| {
        let (mut state, mut live) = fixture("02-plan");
        edit(&mut state, &mut live);
        decide_at(&state, &live, 3, &me(), &adv("03-test"))
    };
    let missing = Err(RunError::MissingApproval);
    assert!(go(&|_, _| {}).is_ok());
    assert_eq!(go(&|s, _| run_mut(s).approvals.clear()), missing);
    assert_eq!(go(&|s, _| run_mut(s).approvals[0].revision = 2), missing);
    assert_eq!(
        go(&|s, _| run_mut(s).approvals[0].workflow = "other".into()),
        missing
    );
    assert_eq!(
        go(&|s, _| run_mut(s).approvals[0].subject = Some("other".into())),
        missing
    );
    assert_eq!(go(&|s, _| run_mut(s).approvals[0].subject = None), missing);
    assert_eq!(
        go(&|s, _| run_mut(s).approvals[0].stage = "06-review".into()),
        missing
    );
}

#[test]
fn workflow_digest_mismatch_rejected() {
    let (state, mut live) = fixture("01-intake");
    live.fingerprint.workflow = "other".into();
    assert_eq!(
        decide_at(&state, &live, 3, &me(), &adv("02-plan")),
        Err(RunError::WorkflowChanged)
    );
    // abandoning must stay possible after the workflow changed
    assert!(decide_at(&state, &live, 3, &me(), &Move::Abandon).is_ok());
}

#[test]
fn denied_leaves_state_and_revision() {
    let (state, live) = fixture("05-verify");
    let before = state.clone();
    let who = Caller {
        owner: "you".into(),
        epoch: 2,
    };
    let denials = [
        decide_at(&state, &live, 2, &me(), &adv("06-review")),
        decide_at(&state, &live, 3, &who, &adv("06-review")),
        decide_at(&state, &live, 3, &me(), &adv("01-intake")),
        decide_at(&state, &live, 3, &me(), &Move::Unblock),
        decide(&state, &stages(), "nope", 3, &me(), &Move::Block, &live),
    ];
    for d in denials {
        assert!(d.is_err());
        assert_eq!(state, before);
        assert_eq!(state.runs["r1"].revision, 3);
    }
}

#[test]
fn allowed_bumps_revision_once() {
    let (mut state, live) = fixture("05-verify");
    let events = decide_at(&state, &live, 3, &me(), &adv("06-review")).unwrap();
    assert_eq!(
        events,
        vec![
            Event::Transition {
                run: "r1".into(),
                rev: 4,
                to_stage: "06-review".into(),
                run_status: R::Active
            },
            Event::LeaseRenewed {
                run: "r1".into(),
                expires: 10 + LEASE_TTL
            },
        ]
    );
    for e in &events {
        state.apply(e).unwrap();
    }
    assert_eq!(state.runs["r1"].revision, 4);
    assert_eq!(state.runs["r1"].stage, "06-review");

    // coupled ticket events
    let (state, live) = fixture("07-handoff");
    let events = decide_at(&state, &live, 3, &me(), &Move::Complete).unwrap();
    assert_eq!(
        events[1],
        Event::TicketMoved {
            ticket: "k1".into(),
            to: T::InReview
        }
    );
    let (state, live) = fixture("01-intake");
    let events = decide_at(&state, &live, 3, &me(), &Move::Block).unwrap();
    assert_eq!(
        events[1],
        Event::TicketMoved {
            ticket: "k1".into(),
            to: T::Blocked
        }
    );
    let events = decide_at(&state, &live, 3, &me(), &Move::Abandon).unwrap();
    assert_eq!(
        events[1],
        Event::TicketMoved {
            ticket: "k1".into(),
            to: T::Ready
        }
    );
    let (mut state, live) = fixture("01-intake");
    run_mut(&mut state).status = R::Blocked;
    state.tickets.insert("k1".into(), T::Blocked);
    let events = decide_at(&state, &live, 3, &me(), &Move::Unblock).unwrap();
    assert_eq!(
        events[1],
        Event::TicketMoved {
            ticket: "k1".into(),
            to: T::InProgress
        }
    );
    assert_eq!(
        decide_at(&state, &live, 3, &me(), &adv("02-plan")),
        Err(RunError::NotActive)
    );
    assert!(decide_at(&state, &live, 3, &me(), &Move::Abandon).is_ok());
}

#[test]
fn apply_violation_is_corrupt() {
    let (state, _) = fixture("01-intake");
    let bad = |e: Event| {
        let mut s = state.clone();
        assert_eq!(s.apply(&e), Err(RunError::Corrupt), "{e:?}");
    };
    let t = |run: &str, rev, status| Event::Transition {
        run: run.into(),
        rev,
        to_stage: "02-plan".into(),
        run_status: status,
    };
    bad(t("nope", 4, R::Active));
    bad(t("r1", 5, R::Active));
    bad(t("r1", 3, R::Active));
    bad(Event::TicketMoved {
        ticket: "k1".into(),
        to: T::Done,
    });
    bad(Event::LeaseRenewed {
        run: "nope".into(),
        expires: 5,
    });
    bad(Event::LeaseTaken {
        run: "r1".into(),
        owner: "x".into(),
        epoch: 9,
        expires: 5,
    });
    bad(Event::AttemptFinished {
        run: "r1".into(),
        attempt: 0,
        command: "v".into(),
        epoch: 2,
        outcome: Outcome::Passed,
        post: fp(),
    });
    bad(Event::Approved {
        run: "r1".into(),
        approval: Approval {
            stage: "02-plan".into(),
            revision: 3,
            workflow: "wf".into(),
            subject: None,
        },
    });
}

#[test]
fn attempt_with_stale_epoch_ignored() {
    let (mut state, _) = fixture("01-intake");
    state
        .apply(&Event::AttemptStarted {
            run: "r1".into(),
            attempt: 0,
            command: "v".into(),
            revision: 3,
            epoch: 2,
            def_hash: "d".into(),
        })
        .unwrap();
    let before = state.clone();
    let stale = Event::AttemptFinished {
        run: "r1".into(),
        attempt: 0,
        command: "v".into(),
        epoch: 1,
        outcome: Outcome::Passed,
        post: fp(),
    };
    assert_eq!(state.apply(&stale), Ok(()));
    assert_eq!(state, before);
    let ok = Event::AttemptFinished {
        run: "r1".into(),
        attempt: 0,
        command: "v".into(),
        epoch: 2,
        outcome: Outcome::Passed,
        post: fp(),
    };
    state.apply(&ok).unwrap();
    assert!(state.runs["r1"].attempts[0].finished.is_some());
}

#[test]
fn one_active_run_per_ticket() {
    let mut state = State::default();
    state.tickets.insert("k1".into(), T::Ready);
    let start = |run: &str| Event::RunStarted {
        run: run.into(),
        ticket: "k1".into(),
        stage: "01-intake".into(),
        workflow: "wf".into(),
        owner: "me".into(),
        expires: 100,
    };
    state.apply(&start("r1")).unwrap();
    assert_eq!(state.ticket_status("k1"), T::InProgress);
    assert_eq!(state.runs["r1"].revision, 0);
    assert_eq!(state.runs["r1"].lease.epoch, 1);
    assert_eq!(state.apply(&start("r2")), Err(RunError::ActiveRunExists));
    // a live run owns the ticket: every manual move says so
    for to in [T::Blocked, T::Done] {
        assert_eq!(
            ticket_move(&state, "k1", to),
            Err(RunError::ActiveRunExists)
        );
    }
    // a ticket with no run moves freely along its edges
    assert_eq!(
        ticket_move(&State::default(), "k9", T::Ready),
        Ok(vec![Event::TicketMoved {
            ticket: "k9".into(),
            to: T::Ready
        }])
    );
}

#[test]
fn gate_expect_fail_satisfied_only_by_nonzero_exit() {
    let cases = [
        (Outcome::Passed, false),
        (Outcome::Failed(0), false),
        (Outcome::Failed(1), true),
        (Outcome::Failed(-1), true),
        (Outcome::TimedOut, false),
        (Outcome::Cancelled, false),
        (Outcome::SpawnFailed, false),
        (Outcome::Signaled, false),
        (Outcome::Leaked, false),
    ];
    for (outcome, ok) in cases {
        let (mut state, live) = fixture("03-test");
        run_mut(&mut state).attempts[0]
            .finished
            .as_mut()
            .unwrap()
            .outcome = outcome.clone();
        let got = decide_at(&state, &live, 3, &me(), &adv("04-implement"));
        assert_eq!(got.is_ok(), ok, "{outcome:?}");
    }
}

#[test]
fn interrupted_latest_attempt_does_not_satisfy() {
    let (mut state, live) = fixture("05-verify");
    assert!(decide_at(&state, &live, 3, &me(), &adv("06-review")).is_ok());
    // A newer attempt at the same revision and epoch was started but never finished.
    let older = run_mut(&mut state).attempts[0].clone();
    run_mut(&mut state).attempts.push(Attempt {
        finished: None,
        ..older
    });
    assert_eq!(
        decide_at(&state, &live, 3, &me(), &adv("06-review")),
        Err(RunError::StaleEvidence)
    );
}

#[test]
fn start_attempt_is_fenced_and_applies() {
    let (mut state, _) = fixture("05-verify");
    let events = start_attempt(&state, "r1", &me(), 3, "v", "d2", 10).unwrap();
    assert_eq!(
        events,
        vec![Event::AttemptStarted {
            run: "r1".into(),
            attempt: 1,
            command: "v".into(),
            revision: 3,
            epoch: 2,
            def_hash: "d2".into(),
        }]
    );
    let other = Caller {
        owner: "x".into(),
        epoch: 2,
    };
    assert_eq!(
        start_attempt(&state, "r1", &other, 3, "v", "d", 10),
        Err(RunError::NotOwner)
    );
    assert_eq!(
        start_attempt(&state, "r1", &me(), 3, "v", "d", 1000),
        Err(RunError::LeaseExpired)
    );
    assert_eq!(
        start_attempt(&state, "nope", &me(), 3, "v", "d", 10),
        Err(RunError::UnknownRun)
    );
    events.iter().for_each(|e| state.apply(e).unwrap());
    assert_eq!(run_mut(&mut state).attempts.last().unwrap().finished, None);
    run_mut(&mut state).status = R::Blocked;
    assert_eq!(
        start_attempt(&state, "r1", &me(), 3, "v", "d", 10),
        Err(RunError::NotActive)
    );
}

fn moved_to(ticket: &str, to: T) -> Vec<Event> {
    vec![Event::TicketMoved {
        ticket: ticket.into(),
        to,
    }]
}

#[test]
fn manual_ticket_moves_are_the_narrow_set() {
    let allowed = [
        (T::Draft, T::Ready),
        (T::Ready, T::Draft),
        (T::Draft, T::Cancelled),
        (T::Ready, T::Cancelled),
    ];
    let mut pairs = 0;
    for from in ALL_T {
        for to in ALL_T {
            pairs += 1;
            let mut state = State::default();
            state.tickets.insert("k1".into(), from);
            let want = if allowed.contains(&(from, to)) {
                Ok(moved_to("k1", to))
            } else {
                Err(RunError::IllegalStatus)
            };
            assert_eq!(ticket_move(&state, "k1", to), want, "{from:?}->{to:?}");
        }
    }
    assert_eq!(pairs, 49);
}

fn in_review_with(runs: &[(&str, R)]) -> State {
    let (mut state, _) = fixture("01-intake");
    state.tickets.insert("k1".into(), T::InReview);
    let template = state.runs["r1"].clone();
    state.runs.clear();
    for (id, status) in runs {
        let run = RunState {
            id: (*id).into(),
            status: *status,
            ..template.clone()
        };
        state.runs.insert((*id).into(), run);
    }
    state
}

#[test]
fn in_review_to_done_needs_a_complete_latest_run() {
    let complete = in_review_with(&[("k1-r1", R::Abandoned), ("k1-r2", R::Complete)]);
    let active = in_review_with(&[("k1-r1", R::Complete), ("k1-r2", R::Active)]);
    // r10 is later than r2 by number, not by string order.
    let numeric = in_review_with(&[("k1-r2", R::Complete), ("k1-r10", R::Abandoned)]);
    for to in ALL_T {
        let want = match to {
            T::Done => Ok(moved_to("k1", to)),
            _ => Err(RunError::IllegalStatus),
        };
        assert_eq!(ticket_move(&complete, "k1", to), want, "complete {to:?}");
        assert_eq!(
            ticket_move(&active, "k1", to),
            Err(RunError::ActiveRunExists),
            "active {to:?}"
        );
        assert_eq!(
            ticket_move(&numeric, "k1", to),
            Err(RunError::IllegalStatus),
            "numeric {to:?}"
        );
    }
}

fn started_event(state: &State) -> Event {
    let who = me();
    let mut events = start_attempt(state, "r1", &who, 3, "v", "d", 10).unwrap();
    events.remove(0)
}

fn finish_event(attempt: u64, epoch: u64, outcome: Outcome) -> Event {
    Event::AttemptFinished {
        run: "r1".into(),
        attempt,
        command: "v".into(),
        epoch,
        outcome,
        post: fp(),
    }
}

#[test]
fn interleaved_attempts_finish_onto_their_own_index() {
    let (mut state, _) = fixture("01-intake");
    for want in [0, 1] {
        let e = started_event(&state);
        assert!(matches!(&e, Event::AttemptStarted { attempt, .. } if *attempt == want));
        state.apply(&e).unwrap();
    }
    // The second attempt finishes first; neither result may land on the other.
    state.apply(&finish_event(1, 2, Outcome::Passed)).unwrap();
    state
        .apply(&finish_event(0, 2, Outcome::Failed(1)))
        .unwrap();
    let outcomes: Vec<_> = state.runs["r1"]
        .attempts
        .iter()
        .map(|a| a.finished.as_ref().unwrap().outcome.clone())
        .collect();
    assert_eq!(outcomes, [Outcome::Failed(1), Outcome::Passed]);
}

#[test]
fn finishing_a_missing_or_finished_attempt_is_corrupt() {
    let (mut state, _) = fixture("01-intake");
    state.apply(&started_event(&state)).unwrap();
    state.apply(&finish_event(0, 2, Outcome::Passed)).unwrap();
    let before = state.clone();
    for e in [
        finish_event(0, 2, Outcome::Passed),
        finish_event(1, 2, Outcome::Passed),
    ] {
        assert_eq!(state.apply(&e), Err(RunError::Corrupt), "{e:?}");
    }
    // A fenced-out holder's result is ignored whatever its index.
    assert_eq!(state.apply(&finish_event(7, 1, Outcome::Passed)), Ok(()));
    assert_eq!(state, before);
}

#[test]
fn start_attempt_refuses_a_stale_revision() {
    // The run moved on between the caller's read and its start_attempt.
    let (state, _) = fixture("05-verify");
    for stale in [2, 4] {
        assert_eq!(
            start_attempt(&state, "r1", &me(), stale, "v", "d", 10),
            Err(RunError::StaleRevision { current: 3 })
        );
    }
}

#[test]
fn g2_apply_loop_events() {
    let budgets = LoopPolicy {
        max_iterations: 3,
        max_duration_seconds: 60,
        max_agent_invocations: 12,
        no_progress_limit: 2,
        on_exhaustion: OnExhaustion::RequireHuman,
    };
    let started = |run: &str, epoch| Event::LoopStarted {
        run: run.into(),
        epoch,
        budgets,
        worktree: "w".into(),
    };
    let intent = |inv, role, iteration| Event::DispatchIntent {
        run: "r1".into(),
        epoch: 2,
        inv,
        role,
        iteration,
        binding_hash: "h".into(),
    };
    let launched = |inv| Event::DispatchLaunched {
        run: "r1".into(),
        epoch: 2,
        inv,
        pgid: 7,
    };
    let finish = |inv| Event::DispatchFinished {
        run: "r1".into(),
        epoch: 2,
        inv,
        outcome: Outcome::Passed,
        class: None,
        failing_gates: vec![],
        elapsed_ms: 5,
        fingerprint: None,
    };
    let stop = |reason| Event::LoopStopped {
        run: "r1".into(),
        epoch: 2,
        reason,
        elapsed_ms: 3,
    };
    let bad = |s: &State, e: Event| {
        let mut after = s.clone();
        assert_eq!(after.apply(&e), Err(RunError::Corrupt), "{e:?}");
        assert_eq!(&after, s, "{e:?}");
    };
    let ok = |s: &mut State, e: Event| assert_eq!(s.apply(&e), Ok(()), "{e:?}");

    let (mut s, _) = fixture("04-implement");
    bad(&s, started("nope", 2));
    bad(&s, started("r1", 1));
    bad(&s, intent(0, Role::Planner, 1));
    bad(&s, stop(StopReason::Cancelled));
    let mut blocked = s.clone();
    run_mut(&mut blocked).status = R::Blocked;
    bad(&blocked, started("r1", 2));

    ok(&mut s, started("r1", 2));
    bad(&s, started("r1", 2));
    bad(&s, intent(1, Role::Planner, 1));
    bad(&s, intent(0, Role::Planner, 2));
    bad(&s, intent(0, Role::Executor, 1));
    bad(&s, intent(0, Role::Verifier, 0));
    bad(&s, launched(0));
    bad(&s, finish(0));

    ok(&mut s, intent(0, Role::Planner, 1));
    bad(&s, intent(1, Role::Executor, 1));
    bad(&s, launched(1));
    bad(&s, finish(1));
    bad(&s, stop(StopReason::Cancelled));
    bad(&s, stop(StopReason::Unresolved { inv: 1 }));
    ok(&mut s, launched(0));
    bad(&s, launched(0));
    ok(&mut s, finish(0));
    bad(&s, finish(0));
    bad(&s, stop(StopReason::Unresolved { inv: 0 }));
    bad(&s, intent(1, Role::Executor, 2));
    ok(&mut s, intent(1, Role::Executor, 1));

    let mut unresolved = s.clone();
    ok(&mut unresolved, stop(StopReason::Unresolved { inv: 1 }));

    ok(&mut s, finish(1));
    ok(&mut s, stop(StopReason::Succeeded));
    bad(&s, stop(StopReason::Succeeded));
    bad(&s, intent(2, Role::Verifier, 1));

    let ls = run_mut(&mut s).loop_state.clone().unwrap();
    assert_eq!((ls.iterations, ls.invocations(), ls.active_ms), (1, 2, 13));
    assert_eq!(ls.dispatches[0].pgid, Some(7));
    assert!(ls.open().is_none());
    assert_eq!(ls.stopped, Some(StopReason::Succeeded));
}

#[test]
fn g2_loop_guard_and_admit() {
    let budgets = LoopPolicy {
        max_iterations: 3,
        max_duration_seconds: 60,
        max_agent_invocations: 12,
        no_progress_limit: 2,
        on_exhaustion: OnExhaustion::RequireHuman,
    };
    let (mut s, _) = fixture("04-implement");
    let guarded = |s: &State, who: &Caller, now| loop_guard(s, "r1", who, now).cloned();
    let admit = |s: &State, who: &Caller, now| loop_admit(s, "r1", who, now, &budgets, "w");
    let other = Caller {
        owner: "you".into(),
        epoch: 2,
    };
    let old = Caller {
        owner: "me".into(),
        epoch: 1,
    };
    for (who, now, want) in [
        (&other, 10, RunError::NotOwner),
        (&old, 10, RunError::Fenced),
        (&me(), 1000, RunError::LeaseExpired),
    ] {
        assert_eq!(guarded(&s, who, now).unwrap_err(), want);
        assert_eq!(admit(&s, who, now).unwrap_err(), want);
    }
    assert_eq!(guarded(&s, &me(), 10), Err(RunError::Corrupt));
    assert_eq!(
        loop_guard(&s, "nope", &me(), 10).err(),
        Some(RunError::UnknownRun)
    );
    assert_eq!(
        loop_admit(&s, "nope", &me(), 10, &budgets, "w"),
        Err(RunError::UnknownRun)
    );

    let renewed = Event::LeaseRenewed {
        run: "r1".into(),
        expires: 10 + LEASE_TTL,
    };
    let started = Event::LoopStarted {
        run: "r1".into(),
        epoch: 2,
        budgets,
        worktree: "w".into(),
    };
    let fresh = admit(&s, &me(), 10).unwrap();
    assert_eq!(fresh, vec![started, renewed.clone()]);
    for e in &fresh {
        s.apply(e).unwrap();
    }
    assert_eq!(admit(&s, &me(), 10), Ok(vec![renewed]));
    assert!(guarded(&s, &me(), 10).is_ok());

    run_mut(&mut s).loop_state.as_mut().unwrap().stopped = Some(StopReason::Cancelled);
    assert_eq!(guarded(&s, &me(), 10), Err(RunError::NotActive));
    run_mut(&mut s).status = R::Blocked;
    assert_eq!(guarded(&s, &me(), 10), Err(RunError::NotActive));
    assert_eq!(admit(&s, &me(), 10), Err(RunError::NotActive));
}

#[test]
fn g3_apply_refuses_intent_beyond_allowance() {
    let policy = |max_iterations, max_agent_invocations| LoopPolicy {
        max_iterations,
        max_duration_seconds: 60,
        max_agent_invocations,
        no_progress_limit: 2,
        on_exhaustion: OnExhaustion::RequireHuman,
    };
    let started = |budgets| Event::LoopStarted {
        run: "r1".into(),
        epoch: 2,
        budgets,
        worktree: "w".into(),
    };
    let intent = |inv, role, iteration| Event::DispatchIntent {
        run: "r1".into(),
        epoch: 2,
        inv,
        role,
        iteration,
        binding_hash: "h".into(),
    };
    let launched = |inv| Event::DispatchLaunched {
        run: "r1".into(),
        epoch: 2,
        inv,
        pgid: 7,
    };
    let finish = |inv| Event::DispatchFinished {
        run: "r1".into(),
        epoch: 2,
        inv,
        outcome: Outcome::Passed,
        class: None,
        failing_gates: vec![],
        elapsed_ms: 5,
        fingerprint: None,
    };

    let (mut s, _) = fixture("04-implement");
    s.apply(&started(policy(3, 1))).unwrap();
    s.apply(&intent(0, Role::Planner, 1)).unwrap();
    s.apply(&launched(0)).unwrap();
    s.apply(&finish(0)).unwrap();
    assert_eq!(
        s.apply(&intent(1, Role::Executor, 1)),
        Err(RunError::Corrupt)
    );

    let (mut s, _) = fixture("04-implement");
    s.apply(&started(policy(1, 12))).unwrap();
    for (inv, role) in [(0, Role::Planner), (1, Role::Executor), (2, Role::Verifier)] {
        s.apply(&intent(inv, role, 1)).unwrap();
        s.apply(&launched(inv)).unwrap();
        s.apply(&finish(inv)).unwrap();
    }
    assert_eq!(
        s.apply(&intent(3, Role::Planner, 2)),
        Err(RunError::Corrupt)
    );
}

#[test]
fn g4_streak_resets_on_change() {
    let budgets = LoopPolicy {
        max_iterations: 9,
        max_duration_seconds: 60,
        max_agent_invocations: 150,
        no_progress_limit: 9,
        on_exhaustion: OnExhaustion::RequireHuman,
    };
    let (mut s, _) = fixture("04-implement");
    s.apply(&Event::LoopStarted {
        run: "r1".into(),
        epoch: 2,
        budgets,
        worktree: "w".into(),
    })
    .unwrap();
    let mut inv = 0;
    let mut round = |s: &mut State, iteration: u32, fp: &str| {
        for role in [Role::Planner, Role::Executor, Role::Verifier] {
            let fingerprint = (role == Role::Verifier).then(|| fp.to_string());
            let events = [
                Event::DispatchIntent {
                    run: "r1".into(),
                    epoch: 2,
                    inv,
                    role,
                    iteration,
                    binding_hash: "h".into(),
                },
                Event::DispatchLaunched {
                    run: "r1".into(),
                    epoch: 2,
                    inv,
                    pgid: 7,
                },
                Event::DispatchFinished {
                    run: "r1".into(),
                    epoch: 2,
                    inv,
                    outcome: Outcome::Passed,
                    class: None,
                    failing_gates: vec![],
                    elapsed_ms: 1,
                    fingerprint,
                },
            ];
            for e in &events {
                s.apply(e).unwrap();
            }
            inv += 1;
        }
        s.runs["r1"].loop_state.as_ref().unwrap().streak
    };
    assert_eq!(round(&mut s, 1, "A"), 1);
    assert_eq!(round(&mut s, 2, "A"), 2);
    assert_eq!(round(&mut s, 3, "B"), 1);
    assert_eq!(round(&mut s, 4, "A"), 1);
}

#[test]
fn g8_admit_refuses_busy_worktree() {
    let budgets = LoopPolicy {
        max_iterations: 3,
        max_duration_seconds: 60,
        max_agent_invocations: 12,
        no_progress_limit: 2,
        on_exhaustion: OnExhaustion::RequireHuman,
    };
    let (mut s, _) = fixture("04-implement");
    let mut other = s.runs["r1"].clone();
    other.id = "r2".into();
    other.loop_state = None;
    s.runs.insert("r2".into(), other);
    let admit = |s: &State, run: &str, wt: &str| loop_admit(s, run, &me(), 10, &budgets, wt);
    let started = |run: &str, wt: &str| Event::LoopStarted {
        run: run.into(),
        epoch: 2,
        budgets,
        worktree: wt.into(),
    };
    s.apply(&started("r1", "w")).unwrap();

    assert_eq!(admit(&s, "r2", "w"), Err(RunError::WorktreeBusy));
    assert!(admit(&s, "r2", "x").is_ok(), "another worktree is free");
    assert_eq!(s.clone().apply(&started("r2", "w")), Err(RunError::Corrupt));

    run_mut(&mut s).status = R::Blocked;
    assert_eq!(admit(&s, "r2", "w"), Err(RunError::WorktreeBusy));

    run_mut(&mut s).loop_state.as_mut().unwrap().stopped = Some(StopReason::Cancelled);
    assert!(
        admit(&s, "r2", "w").is_ok(),
        "a stopped loop releases the worktree"
    );
    assert!(s.clone().apply(&started("r2", "w")).is_ok());
}
