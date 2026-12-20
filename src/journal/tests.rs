use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::Barrier;
use std::thread;

use tempfile::TempDir;

use super::*;
use crate::commands::Outcome;
use crate::context::Stage;
use crate::domain::sha256;
use crate::evidence::Fingerprint;
use crate::machine::{self, Approval, Caller, Live, Move, RunStatus, TicketStatus, decide};

struct Fix {
    _state: TempDir,
    _repo: TempDir,
    root: PathBuf,
    journal: Journal,
}

fn fix() -> Fix {
    let state = TempDir::new().unwrap();
    let repo = TempDir::new().unwrap();
    let root = repo.path().to_path_buf();
    let journal = Journal::open(state.path(), "proj", &[&root]).unwrap();
    Fix {
        _state: state,
        _repo: repo,
        root,
        journal,
    }
}

fn fp() -> Fingerprint {
    Fingerprint {
        head: "h".into(),
        tree: "t".into(),
        workflow: "wf".into(),
    }
}

fn moved(to: TicketStatus) -> Event {
    Event::TicketMoved {
        ticket: "T".into(),
        to,
    }
}

fn started() -> Event {
    Event::RunStarted {
        run: "r".into(),
        ticket: "T".into(),
        stage: "01-intake".into(),
        workflow: "wf".into(),
        owner: "o".into(),
        expires: None,
    }
}

fn renewed(expires: u64) -> Event {
    Event::LeaseRenewed {
        run: "r".into(),
        expires,
    }
}

fn stages() -> Vec<Stage> {
    ["01-intake", "02-plan"]
        .iter()
        .enumerate()
        .map(|(i, id)| Stage {
            id: (*id).into(),
            contract: String::new(),
            next: if i == 0 {
                vec!["02-plan".into()]
            } else {
                vec![]
            },
            rework: vec![],
            gates: vec![],
            approval: false,
        })
        .collect()
}

fn live() -> Live {
    Live {
        fingerprint: fp(),
        def_hashes: Default::default(),
        subjects: Default::default(),
        now: 10,
    }
}

/// Three commits; returns the state after each.
fn three(j: &Journal) -> Vec<State> {
    vec![
        j.transact(|_| Ok(vec![moved(TicketStatus::Ready)]))
            .unwrap(),
        j.transact(|_| Ok(vec![started()])).unwrap(),
        j.transact(|_| Ok(vec![renewed(200)])).unwrap(),
    ]
}

fn frame(seq: u64, events: &[Event]) -> String {
    let body = serde_json::to_string(events).unwrap();
    let sum = sha256(body.as_bytes());
    format!("{{\"v\":1,\"seq\":{seq},\"sum\":\"{sum}\",\"body\":{body}}}\n")
}

#[test]
fn torn_tail_ignored_and_state_equals_last_commit() {
    let f = fix();
    let states = three(&f.journal);
    let full = fs::read(&f.journal.path).unwrap();
    let body = &full[..full.len() - 1];
    let start = body.iter().rposition(|b| *b == b'\n').unwrap() + 1;
    for cut in start..full.len() {
        fs::write(&f.journal.path, &full[..cut]).unwrap();
        assert_eq!(f.journal.read().unwrap(), states[1], "cut at {cut}");
    }
    fs::write(&f.journal.path, &full).unwrap();
    assert_eq!(f.journal.read().unwrap(), states[2]);
}

#[test]
fn bad_checksum_last_line_is_torn() {
    let f = fix();
    let states = three(&f.journal);
    let text = fs::read_to_string(&f.journal.path).unwrap();
    let last = text[..text.len() - 1].rfind('\n').unwrap() + 1;
    let at = last + text[last..].find("\"sum\":\"").unwrap() + 7;
    let mut bytes = text.into_bytes();
    bytes[at] = if bytes[at] == b'0' { b'1' } else { b'0' };
    fs::write(&f.journal.path, &bytes).unwrap();
    assert_eq!(f.journal.read().unwrap(), states[1]);
}

#[test]
fn mid_journal_corruption_fails_closed() {
    let f = fix();
    three(&f.journal);
    let mut bytes = fs::read(&f.journal.path).unwrap();
    let first = bytes.iter().position(|b| *b == b'\n').unwrap();
    bytes[first + 5] ^= 1;
    fs::write(&f.journal.path, &bytes).unwrap();
    assert_eq!(f.journal.read(), Err(RunError::Corrupt));
    assert_eq!(
        f.journal.transact(|_| Ok(vec![renewed(300)])),
        Err(RunError::Corrupt)
    );
}

#[test]
fn two_threads_same_revision_one_wins() {
    let f = fix();
    f.journal
        .transact(|_| Ok(vec![moved(TicketStatus::Ready), started()]))
        .unwrap();
    let barrier = Barrier::new(2);
    let stages = stages();
    let results: Vec<Result<State, RunError>> = thread::scope(|s| {
        let handles: Vec<_> = (0..2)
            .map(|_| {
                s.spawn(|| {
                    barrier.wait();
                    f.journal.transact(|state| {
                        let who = Caller {
                            owner: "o".into(),
                            epoch: 1,
                        };
                        decide(
                            state,
                            &stages,
                            "r",
                            0,
                            &who,
                            &Move::Advance("02-plan".into()),
                            &live(),
                        )
                    })
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    let lost = results.iter().find_map(|r| r.as_ref().err()).unwrap();
    assert_eq!(*lost, RunError::StaleRevision { current: 1 });
    assert_eq!(f.journal.read().unwrap().runs["r"].revision, 1);
}

#[test]
fn state_survives_reopen() {
    let f = fix();
    let events = vec![
        moved(TicketStatus::Ready),
        started(),
        Event::AttemptStarted {
            run: "r".into(),
            attempt: 0,
            command: "t".into(),
            revision: 0,
            epoch: 1,
            def_hash: "d".into(),
        },
        Event::AttemptFinished {
            run: "r".into(),
            attempt: 0,
            command: "t".into(),
            epoch: 1,
            outcome: Outcome::Passed,
            post: fp(),
        },
        Event::Approved {
            run: "r".into(),
            approval: Approval {
                stage: "01-intake".into(),
                revision: 0,
                workflow: "wf".into(),
                subject: Some("s".into()),
            },
        },
    ];
    let written = f.journal.transact(|_| Ok(events)).unwrap();
    let reopened = Journal::open(f._state.path(), "proj", &[&f.root]).unwrap();
    let state = reopened.read().unwrap();
    assert_eq!(state, written);
    let run = &state.runs["r"];
    assert_eq!(run.revision, 0);
    assert_eq!(run.status, RunStatus::Active);
    assert!(run.attempts[0].finished.is_some());
    assert_eq!(run.approvals.len(), 1);
}

#[test]
fn file_mode_0600_dir_0700() {
    let f = fix();
    let file = fs::metadata(&f.journal.path).unwrap().permissions().mode();
    let dir = fs::metadata(f.journal.path.parent().unwrap())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(file & 0o777, 0o600);
    assert_eq!(dir & 0o777, 0o700);
}

#[test]
fn open_refuses_loose_permissions() {
    let f = fix();
    let dir = f.journal.path.parent().unwrap().to_path_buf();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    let r = Journal::open(f._state.path(), "proj", &[&f.root]);
    assert_eq!(r.err(), Some(RunError::Io));
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&f.journal.path, fs::Permissions::from_mode(0o644)).unwrap();
    let r = Journal::open(f._state.path(), "proj", &[&f.root]);
    assert_eq!(r.err(), Some(RunError::Io));
}

#[test]
fn journal_inside_repo_refused() {
    let repo = TempDir::new().unwrap();
    let r = Journal::open(&repo.path().join("state"), "p", &[repo.path()]);
    assert_eq!(r.err(), Some(RunError::InsideRepo));

    let state = TempDir::new().unwrap();
    let nested = state.path().join("p").join("repo");
    fs::create_dir_all(&nested).unwrap();
    fs::set_permissions(state.path().join("p"), fs::Permissions::from_mode(0o700)).unwrap();
    let r = Journal::open(state.path(), "p", &[&nested]);
    assert_eq!(r.err(), Some(RunError::InsideRepo));
}

#[test]
fn bad_project_id_refused() {
    let state = TempDir::new().unwrap();
    let long = "a".repeat(129);
    for id in ["../x", "", ".hidden", "a/b", "a b", long.as_str()] {
        let r = Journal::open(state.path(), id, &[]);
        assert_eq!(r.err(), Some(RunError::BadProjectId), "id {id:?}");
    }
    assert!(Journal::open(state.path(), "ok.id_1-x", &[]).is_ok());
}

#[test]
fn corrupt_error_has_no_path() {
    let f = fix();
    three(&f.journal);
    let mut bytes = fs::read(&f.journal.path).unwrap();
    let first = bytes.iter().position(|b| *b == b'\n').unwrap();
    bytes[first + 5] ^= 1;
    fs::write(&f.journal.path, &bytes).unwrap();
    let state_path = f._state.path().to_string_lossy().into_owned();
    let repo_path = f.root.to_string_lossy().into_owned();
    let errors = vec![
        f.journal.read().unwrap_err(),
        Journal::open(f._state.path(), "../x", &[]).unwrap_err(),
        Journal::open(&f.root.join("s"), "p", &[&f.root]).unwrap_err(),
        RunError::Io,
        RunError::StaleRevision { current: 3 },
    ];
    assert_eq!(RunError::Corrupt.to_string(), "internal error");
    for e in errors {
        let text = format!("{e} {e:?}");
        assert!(
            !text.contains(&state_path) && !text.contains(&repo_path),
            "{text}"
        );
    }
}

#[test]
fn next_writer_truncates_torn_tail() {
    let f = fix();
    three(&f.journal);
    let good = fs::read(&f.journal.path).unwrap();
    let before = f.journal.read().unwrap();
    let mut torn = good.clone();
    torn.extend_from_slice(b"{\"v\":1,\"seq\":4,\"su");
    fs::write(&f.journal.path, &torn).unwrap();
    assert_eq!(f.journal.read().unwrap(), before);
    assert_eq!(
        fs::read(&f.journal.path).unwrap(),
        torn,
        "a reader must not truncate"
    );

    let state = f.journal.transact(|_| Ok(vec![renewed(300)])).unwrap();
    let after = fs::read(&f.journal.path).unwrap();
    assert_eq!(&after[..good.len()], &good[..]);
    let new = &after[good.len()..];
    assert_eq!(new.iter().filter(|b| **b == b'\n').count(), 1);
    assert_eq!(new.last(), Some(&b'\n'));
    assert_eq!(new, frame(4, &[renewed(300)]).as_bytes());
    assert_eq!(f.journal.read().unwrap(), state);
}

#[test]
fn seq_gap_is_corrupt() {
    let f = fix();
    let one = frame(1, &[moved(TicketStatus::Ready)]);
    let two = frame(3, &[moved(TicketStatus::InProgress)]);
    let three = frame(4, &[moved(TicketStatus::Blocked)]);
    fs::write(&f.journal.path, format!("{one}{two}{three}")).unwrap();
    assert_eq!(f.journal.read(), Err(RunError::Corrupt));
    // A gap on the last line is a torn tail.
    fs::write(&f.journal.path, format!("{one}{two}")).unwrap();
    let state = f.journal.read().unwrap();
    assert_eq!(state.ticket_status("T"), TicketStatus::Ready);
}

#[test]
fn failed_apply_writes_nothing() {
    let f = fix();
    three(&f.journal);
    let before = fs::read(&f.journal.path).unwrap();
    let r = f
        .journal
        .transact(|_| Ok(vec![renewed(300), moved(TicketStatus::Done)]));
    assert_eq!(r, Err(RunError::Corrupt));
    let r = f.journal.transact(|_| Err(RunError::NotOwner));
    assert_eq!(r, Err(RunError::NotOwner));
    let same = f.journal.transact(|_| Ok(vec![])).unwrap();
    assert_eq!(same, f.journal.read().unwrap());
    assert_eq!(fs::read(&f.journal.path).unwrap(), before);
}

#[test]
fn inside_repo_refusal_creates_nothing() {
    let repo = TempDir::new().unwrap();
    let state = repo.path().join("state");
    let r = Journal::open(&state, "p", &[repo.path()]);
    assert_eq!(r.err(), Some(RunError::InsideRepo));
    assert!(!state.exists(), "state dir was created before the check");
    assert_eq!(fs::read_dir(repo.path()).unwrap().count(), 0);

    // A repo nested under the would-be journal dir is refused the same way.
    let outer = TempDir::new().unwrap();
    let nested = outer.path().join("state").join("p").join("repo");
    fs::create_dir_all(&nested).unwrap();
    let r = Journal::open(&outer.path().join("state"), "p", &[&nested]);
    assert_eq!(r.err(), Some(RunError::InsideRepo));
    assert!(!outer.path().join("state/p/journal.jsonl").exists());
}

#[test]
fn legacy_expires_journal_replays() {
    let f = fix();
    let bodies = [
        r#"[{"ticket_moved":{"ticket":"T","to":"ready"}}]"#,
        r#"[{"run_started":{"run":"r","ticket":"T","stage":"01-intake","workflow":"wf","owner":"o","expires":100}}]"#,
        r#"[{"lease_renewed":{"run":"r","expires":200}}]"#,
        r#"[{"lease_taken":{"run":"r","owner":"b","epoch":2,"expires":300}}]"#,
    ];
    let lines: String = bodies
        .iter()
        .enumerate()
        .map(|(i, body)| {
            format!(
                "{{\"v\":1,\"seq\":{},\"sum\":\"{}\",\"body\":{body}}}\n",
                i + 1,
                sha256(body.as_bytes())
            )
        })
        .collect();
    fs::write(&f.journal.path, &lines).unwrap();
    let state = f.journal.read().unwrap();
    let lease = &state.runs["r"].lease;
    assert_eq!((lease.owner.as_str(), lease.epoch), ("b", 2));
    f.journal
        .transact(|st| machine::take_lease(st, "r", "c"))
        .unwrap();
    assert_eq!(
        fs::read_to_string(&f.journal.path).unwrap().lines().count(),
        5
    );
}
