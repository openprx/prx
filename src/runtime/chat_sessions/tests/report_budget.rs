use super::*;

/// Queue `reports` behind a publication turn that this thread holds past
/// every report's contention budget, then let them go.
///
/// Each report signals just before it asks for the turn; the holder waits
/// for every signal and then out-waits the whole budget, so every report
/// deterministically takes the turn with its budget already spent — the
/// path `PublicationTurn::take` calls not durable. Returns each report's
/// answer together with the `tracing` output of the thread that made it.
fn report_behind_an_expired_turn(
    sessions: &ChatSessions,
    registration: &Registration,
    assignment_ids: &[String],
) -> Vec<(Result<u64, ChatSessionError>, String)> {
    use crate::runtime::sqlite_pool::log_capture::capturing_logs;

    let turn = sessions.publication.lock();
    let (ready, queued) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        let mut reporters = Vec::with_capacity(assignment_ids.len());
        for assignment_id in assignment_ids {
            let ready = ready.clone();
            reporters.push(scope.spawn(move || {
                capturing_logs(|| {
                    ready.send(()).expect("test: the holder is listening");
                    sessions.report(
                        &registration.session_id,
                        &registration.token,
                        assignment_id,
                        ResultStatus::Completed,
                        "done",
                    )
                })
            }));
        }
        for _ in assignment_ids {
            queued.recv().expect("test: every reporter starts");
        }
        std::thread::sleep(BOUNDED_BUSY_WAIT + Duration::from_millis(500));
        drop(turn);
        reporters
            .into_iter()
            .map(|reporter| reporter.join().expect("test: a reporter thread finishes"))
            .collect()
    })
}

/// R-FLAKEf R1: reports that wait the whole budget out for the turn still
/// ask the store, so each one the database refuses is counted.
///
/// The pool report's `writes_failed` and `durable` are the operator's only
/// view of results a restart will not find. A turn that skipped the store
/// after its budget ran out left both untouched: K results lost behind a
/// foreign lock read as none, and `durable` stayed true.
///
/// MUTATION GUARD: skip the store in `PublicationTurn::write` when the turn
/// is not durable and `writes_failed` stays at zero here.
#[test]
fn reports_that_spent_their_budget_on_the_turn_are_counted_as_failed_writes() {
    use crate::runtime::registry::PoolStatsSource;
    const REPORTS: usize = 3;

    let dir = tempfile::tempdir().expect("test: tempdir");
    let db = dir.path().join("state").join("chat-mailbox.db");
    let store = Arc::new(SqliteMailboxStore::open(&db).expect("test: open the mailbox store"));
    let sessions = Arc::new(ChatSessions::new());
    sessions.attach_store(Arc::clone(&store) as Arc<dyn MailboxStore>);
    let registration = sessions.register(LABEL, None).expect("test: registration");
    let assignment_ids = (0..REPORTS)
        .map(|index| {
            sessions
                .assign(
                    &operator_policy(),
                    &AssignPrincipal::operator_plane(),
                    &registration.session_id,
                    &format!("task {index}"),
                    Disposition::Queue,
                )
                .expect("test: assignment accepted")
                .assignment_id
        })
        .collect::<Vec<_>>();
    sessions
        .pull(&registration.session_id, &registration.token, &[], Some(REPORTS))
        .expect("test: delivery");
    let failed = |metrics: &serde_json::Value| metrics.get("writes_failed").and_then(serde_json::Value::as_u64);
    assert_eq!(failed(&store.pool_metrics()), Some(0), "setup writes all landed");

    let foreign = rusqlite::Connection::open(&db).expect("test: open the mailbox file");
    foreign
        .execute_batch("BEGIN IMMEDIATE")
        .expect("test: hold the write lock as a second process would");
    let answers = report_behind_an_expired_turn(&sessions, &registration, &assignment_ids);
    foreign.execute_batch("ROLLBACK").expect("test: release the write lock");

    for (answer, _) in &answers {
        assert!(
            answer.is_ok(),
            "a report is accepted even when it cannot be made durable: {answer:?}"
        );
    }
    let metrics = store.pool_metrics();
    assert_eq!(
        failed(&metrics),
        Some(u64::try_from(REPORTS).unwrap_or(u64::MAX)),
        "every result the locked database refused is a counted failure: {metrics}"
    );
    assert_eq!(
        metrics.get("durable").and_then(serde_json::Value::as_bool),
        Some(false),
        "results a restart will not find must not read as durable: {metrics}"
    );
}

/// R-FLAKEf R1 and R4: a report whose budget ran out on the turn still
/// lands once the database is free, and only a report that owes the store
/// a write warns that it may not be durable.
///
/// Skipping the store threw away a write that would have succeeded, and the
/// warning fired in `take`, before the caller knew it had anything to
/// write — so a replayed report, which writes nothing, warned too.
///
/// MUTATION GUARD: skip the store when the turn is not durable and the
/// fresh result is missing from the file; warn in `take` again and the
/// replay's log carries the warning.
#[test]
fn a_report_that_spent_its_budget_on_the_turn_lands_once_the_store_is_free() {
    let dir = tempfile::tempdir().expect("test: tempdir");
    let db = dir.path().join("state").join("chat-mailbox.db");
    let sessions = mailbox_at(&db);
    let registration = sessions.register(LABEL, None).expect("test: registration");
    let assignment_ids = ["already reported", "fresh"].map(|task| {
        sessions
            .assign(
                &operator_policy(),
                &AssignPrincipal::operator_plane(),
                &registration.session_id,
                task,
                Disposition::Queue,
            )
            .expect("test: assignment accepted")
            .assignment_id
    });
    sessions
        .pull(&registration.session_id, &registration.token, &[], Some(2))
        .expect("test: delivery");
    let [reported_id, _] = &assignment_ids;
    let replayed_seq = sessions
        .report(
            &registration.session_id,
            &registration.token,
            reported_id,
            ResultStatus::Completed,
            "done",
        )
        .expect("test: first report");

    let [(replay, replay_logs), (fresh, fresh_logs)]: [_; 2] =
        report_behind_an_expired_turn(&sessions, &registration, &assignment_ids)
            .try_into()
            .expect("test: one answer per report");
    assert_eq!(
        replay.as_ref().ok(),
        Some(&replayed_seq),
        "a replay is answered with the original sequence"
    );
    assert!(
        !replay_logs.contains("durable"),
        "a replay owes the store nothing and must not warn about durability: {replay_logs}"
    );
    assert!(fresh.is_ok(), "the fresh report is accepted: {fresh:?}");
    assert!(
        fresh_logs.contains("may not be durable"),
        "a write made with no budget left says so: {fresh_logs}"
    );

    let disk = SqliteMailboxStore::open(&db)
        .expect("test: reopen the mailbox file")
        .hydrate()
        .expect("test: read the mailbox file back");
    let mut persisted = disk
        .results
        .iter()
        .map(|result| result.assignment_id.clone())
        .collect::<Vec<_>>();
    persisted.sort();
    let mut expected = assignment_ids;
    expected.sort();
    assert_eq!(
        persisted, expected,
        "the late write reached the free database instead of being skipped"
    );
}

/// An operator kill that has to wait for the publication lock waits on the
/// blocking pool, never on an async worker.
///
/// The kill watcher is an async task. Recording the cancellation takes the
/// publication lock and writes to the store, both blocking; run inline, a
/// kill queued behind a slow result write parked the worker thread, and on
/// a current-thread runtime nothing else could run until it was let go.
///
/// The holder lets go after three seconds at the latest, so the unfixed
/// code fails instead of hanging; a 50 ms sleep on the same runtime has to
/// finish in under one.
///
/// MUTATION GUARD: call `discard` directly from the watcher task and this
/// test goes red.
#[tokio::test]
async fn a_kill_waiting_on_publication_does_not_hold_an_async_worker() {
    use std::sync::mpsc::sync_channel;

    let sessions = Arc::new(ChatSessions::new());
    let registration = sessions.register(LABEL, None).expect("test: registration");
    let receipt = sessions
        .assign(
            &operator_policy(),
            &AssignPrincipal::operator_plane(),
            &registration.session_id,
            "kill me while a result is being written",
            Disposition::Queue,
        )
        .expect("test: assignment accepted");

    let (held_tx, held_rx) = sync_channel::<()>(1);
    let (release_tx, release_rx) = sync_channel::<()>(1);
    let holder = {
        let sessions = Arc::clone(&sessions);
        std::thread::spawn(move || {
            let _held = sessions.publication.lock();
            let _ = held_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(3));
        })
    };
    held_rx.recv().expect("test: the holder takes the lock");

    let kill = tokio::spawn(crate::runtime::registry::kill(receipt.work_id, true));
    let started = Instant::now();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let slept = started.elapsed();
    let _ = release_tx.send(());
    holder.join().expect("test: the holder thread");
    let outcomes = kill.await.expect("test: the kill task");

    assert!(
        slept < Duration::from_secs(1),
        "a 50 ms sleep took {slept:?}: the kill parked the runtime's worker"
    );
    assert_eq!(
        outcomes.first().map(|result| result.outcome),
        Some(KillOutcome::Killed),
        "the kill still completes once the lock is free"
    );
}

/// Retiring an assignment and recording its result are one commit.
///
/// The failure is injected into the real database rather than into a
/// double: a trigger makes every result insert abort, which is exactly the
/// boundary the audit crashed at. Either both halves land or neither does,
/// so a failure has to leave the work outstanding on disk where a restart
/// can find it.
///
/// MUTATION GUARD: split `complete_assignment` back into a delete and an
/// append and the stored assignment count reads 0.
#[tokio::test]
async fn a_failed_result_write_leaves_the_assignment_outstanding_on_disk() {
    let dir = tempfile::tempdir().expect("test: tempdir");
    let db = dir.path().join("state").join("chat-mailbox.db");
    let sessions = mailbox_at(&db);

    let registration = sessions.register(LABEL, None).expect("test: registration");
    let receipt = sessions
        .assign(
            &operator_policy(),
            &AssignPrincipal::operator_plane(),
            &registration.session_id,
            "inspect fixture",
            Disposition::Queue,
        )
        .expect("test: assignment accepted");
    sessions
        .pull(&registration.session_id, &registration.token, &[], Some(1))
        .expect("test: pull");

    let injector = rusqlite::Connection::open(&db).expect("test: open the mailbox file");
    injector
        .execute_batch(
            "CREATE TRIGGER refuse_results BEFORE INSERT ON chat_results
                 BEGIN SELECT RAISE(ABORT, 'injected result failure'); END;",
        )
        .expect("test: install the failure trigger");

    sessions
        .report(
            &registration.session_id,
            &registration.token,
            &receipt.assignment_id,
            ResultStatus::Completed,
            "fixture checked",
        )
        .expect("test: a failed write costs durability, never the answer");

    let disk = {
        let reader = SqliteMailboxStore::open(&db).expect("test: reopen the mailbox file");
        reader.hydrate().expect("test: read the mailbox file back")
    };
    assert!(
        disk.results.is_empty(),
        "the injected failure must keep the result off disk"
    );
    assert_eq!(
        disk.assignments.len(),
        1,
        "an assignment whose result could not be recorded must stay outstanding, not vanish with it"
    );
    assert_eq!(
        disk.assignments.first().map(|entry| entry.assignment_id.clone()),
        Some(receipt.assignment_id.clone())
    );

    injector
        .execute_batch("DROP TRIGGER refuse_results")
        .expect("test: remove the failure trigger");
    drop(injector);
    drop(sessions);

    let after = mailbox_at(&db);
    let pulled = after
        .pull(&registration.session_id, &registration.token, &[], None)
        .expect("test: pull after the restart");
    assert_eq!(
        pulled.assignments.first().map(|entry| entry.assignment_id.clone()),
        Some(receipt.assignment_id),
        "work whose completion never committed must come back, not be lost between two writes"
    );
}

/// A report whose response was lost is replayed by the chat session. The
/// replay must find its own result rather than be told the assignment is
/// unknown, and it must not mint a second completion sequence.
///
/// MUTATION GUARD: remove the replay lookup from `report` and the second
/// call refuses with `UnknownAssignment`.
#[tokio::test]
async fn replaying_a_report_returns_the_original_sequence() {
    let dir = tempfile::tempdir().expect("test: tempdir");
    let db = dir.path().join("state").join("chat-mailbox.db");
    let sessions = mailbox_at(&db);

    let registration = sessions.register(LABEL, None).expect("test: registration");
    let receipt = sessions
        .assign(
            &operator_policy(),
            &AssignPrincipal::operator_plane(),
            &registration.session_id,
            "inspect fixture",
            Disposition::Queue,
        )
        .expect("test: assignment accepted");
    sessions
        .pull(&registration.session_id, &registration.token, &[], Some(1))
        .expect("test: pull");

    let report_once = || {
        sessions.report(
            &registration.session_id,
            &registration.token,
            &receipt.assignment_id,
            ResultStatus::Completed,
            "fixture checked",
        )
    };
    let seq = report_once().expect("test: the first report");
    let replayed = report_once().expect("test: the replay must be answered, not refused");
    assert_eq!(replayed, seq, "a replay may not mint a second completion sequence");

    let recorded = sessions
        .results_after(0, RESULT_LOG_CAPACITY)
        .results
        .into_iter()
        .filter(|result| result.assignment_id == receipt.assignment_id)
        .count();
    assert_eq!(recorded, 1, "the feed holds one record for one assignment");

    let disk = {
        let reader = SqliteMailboxStore::open(&db).expect("test: reopen the mailbox file");
        reader.hydrate().expect("test: read the mailbox file back")
    };
    assert_eq!(disk.results.len(), 1, "and so does the file");
    assert!(disk.assignments.is_empty(), "the assignment is retired exactly once");
}

/// Deregistration is the same commit: the session cascade and every
/// cancellation it owes go together, so a failure cannot leave an assigner
/// with neither its work nor an answer.
///
/// MUTATION GUARD: delete the session before recording the cancellations
/// and the stored session count reads 0.
#[tokio::test]
async fn a_failed_deregistration_keeps_the_session_and_its_queue_on_disk() {
    let dir = tempfile::tempdir().expect("test: tempdir");
    let db = dir.path().join("state").join("chat-mailbox.db");
    let sessions = mailbox_at(&db);

    let registration = sessions.register(LABEL, None).expect("test: registration");
    sessions
        .assign(
            &operator_policy(),
            &AssignPrincipal::operator_plane(),
            &registration.session_id,
            "inspect fixture",
            Disposition::Queue,
        )
        .expect("test: assignment accepted");

    let injector = rusqlite::Connection::open(&db).expect("test: open the mailbox file");
    injector
        .execute_batch(
            "CREATE TRIGGER refuse_results BEFORE INSERT ON chat_results
                 BEGIN SELECT RAISE(ABORT, 'injected result failure'); END;",
        )
        .expect("test: install the failure trigger");

    assert_eq!(
        sessions.deregister(&registration.session_id),
        Some(1),
        "deregistration still answers while the disk is refusing"
    );

    let disk = {
        let reader = SqliteMailboxStore::open(&db).expect("test: reopen the mailbox file");
        reader.hydrate().expect("test: read the mailbox file back")
    };
    assert_eq!(
        disk.sessions.len(),
        1,
        "a cascade whose cancellation records could not be written must not commit half of itself"
    );
    assert_eq!(disk.assignments.len(), 1);
    assert!(disk.results.is_empty());
}

/// A pull that has to wait on a database another process holds spends
/// **one** contention budget, not one per write it owes.
///
/// MUTATION GUARD: drop the `BoundedBusyBudget` from `flush_pending` and
/// each of the pull's writes waits out the full bound on its own, which is
/// the eleven seconds the audit measured for a single assignment.
#[tokio::test]
async fn a_locked_mailbox_costs_one_contention_budget_for_a_whole_pull() {
    let dir = tempfile::tempdir().expect("test: tempdir");
    let db = dir.path().join("state").join("chat-mailbox.db");
    let sessions = mailbox_at(&db);

    let registration = sessions.register(LABEL, None).expect("test: registration");
    sessions
        .assign(
            &operator_policy(),
            &AssignPrincipal::operator_plane(),
            &registration.session_id,
            "inspect fixture",
            Disposition::Queue,
        )
        .expect("test: assignment accepted");

    let foreign = rusqlite::Connection::open(&db).expect("test: open the mailbox file");
    foreign
        .execute_batch("BEGIN IMMEDIATE")
        .expect("test: hold the write lock as a second process would");
    let started = Instant::now();
    let pulled = sessions
        .pull(&registration.session_id, &registration.token, &[], Some(1))
        .expect("test: a locked database costs durability, never the work");
    let elapsed = started.elapsed();
    foreign.execute_batch("ROLLBACK").expect("test: release the write lock");

    assert_eq!(tasks_in_order(&pulled), vec!["inspect fixture".to_string()]);
    let budget = crate::runtime::sqlite_pool::BOUNDED_BUSY_WAIT;
    assert!(
        elapsed < budget.mul_f32(1.5),
        "one pull must spend one contention budget ({budget:?}), not one per write: took {elapsed:?}"
    );
}

/// F-01 (R03): a report of work an operator killed is **not** a replay of
/// this session's own report.
///
/// The kill records a `Cancelled` result under the same
/// `(assignment_id, session_id)` pair the replay path matches on, so the
/// late report used to be answered `Ok(seq)` — the operator's kill handed
/// back as the session's own receipt, with the session's real status and
/// summary dropped on the floor. The session is now told what actually
/// happened, and the feed still carries exactly one record for the
/// assignment.
///
/// The second half of the test keeps R03's guarantee honest: a genuine
/// replay of a report the session did make still answers with the original
/// sequence and mints nothing new.
///
/// MUTATION GUARD: answer the `Cancelled` arm of `report`'s
/// `recorded_result` match with `Ok(seq)` and the refusal assertions go
/// red; refuse every recorded result instead and the replay assertion does.
#[tokio::test]
async fn a_report_of_killed_work_is_refused_instead_of_replaying_the_cancellation() {
    let sessions = Arc::new(ChatSessions::new());
    let registration = sessions.register(LABEL, None).expect("test: registration");
    let assign = |task: &str| {
        sessions
            .assign(
                &operator_policy(),
                &AssignPrincipal::operator_plane(),
                &registration.session_id,
                task,
                Disposition::Queue,
            )
            .expect("test: assignment accepted")
    };
    let killed = assign("inspect fixture");
    let reported = assign("inspect the other fixture");

    // Both are delivered and acknowledged: the session holds them and owes
    // a report on each.
    sessions
        .pull(&registration.session_id, &registration.token, &[], Some(2))
        .expect("test: delivery");
    let acked = sessions
        .pull(
            &registration.session_id,
            &registration.token,
            &[killed.assignment_id.clone(), reported.assignment_id.clone()],
            Some(2),
        )
        .expect("test: acknowledgement");
    assert_eq!(acked.acked, 2);

    // An operator kills the first one out from under the session.
    let session = sessions
        .find(&registration.session_id)
        .expect("test: the session is registered");
    sessions.discard(&session, &killed.assignment_id);

    let error = sessions
        .report(
            &registration.session_id,
            &registration.token,
            &killed.assignment_id,
            ResultStatus::Completed,
            "fixture checked",
        )
        .expect_err("a report of work an operator killed must not be answered as a replay");
    let ChatSessionError::AssignmentCancelled { summary } = &error else {
        panic!("test: expected a cancellation refusal, got {error:?}");
    };
    assert!(
        summary.contains("killed by an operator"),
        "the refusal must carry why the work ended: {summary}"
    );
    assert_eq!(error.code(), "assignment_cancelled");

    // The genuine replay path is untouched: a report the session really
    // made answers with its original sequence, however often it is retried.
    let first = sessions
        .report(
            &registration.session_id,
            &registration.token,
            &reported.assignment_id,
            ResultStatus::Completed,
            "the other fixture is fine",
        )
        .expect("test: the session's own report");
    let replay = sessions
        .report(
            &registration.session_id,
            &registration.token,
            &reported.assignment_id,
            ResultStatus::Completed,
            "the other fixture is fine",
        )
        .expect("test: a replay of the session's own report");
    assert_eq!(replay, first, "a genuine replay answers with the original sequence");

    // One record per assignment: the refusal minted no second completion,
    // and the replay minted no duplicate.
    let feed = sessions.results_after(0, RESULT_LOG_CAPACITY).results;
    let killed_records = feed
        .iter()
        .filter(|result| result.assignment_id == killed.assignment_id)
        .map(|result| (result.status, result.summary.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        killed_records.len(),
        1,
        "the refused report must not add a second record: {killed_records:?}"
    );
    assert_eq!(
        killed_records.first().map(|(status, _)| *status),
        Some(ResultStatus::Cancelled),
        "the record that stands is the operator's cancellation"
    );
    assert_eq!(
        feed.iter()
            .filter(|result| result.assignment_id == reported.assignment_id)
            .count(),
        1,
        "a replayed report must not duplicate the record either"
    );
}

/// F-05 (R01): a pull counts itself and reads the clock **inside** the lock
/// that mints the revision ordering its write.
///
/// Sampled before the lock, two overlapping pulls can pair the lower poll
/// count with the higher revision — the pull that incremented first takes
/// the lock second — and the store's revision guard then keeps the lower
/// count, rolling the persisted liveness backwards.
///
/// Two halves, because a race needs both a deterministic reproduction and
/// the invariant it violates. The first holds the state lock and proves the
/// counter cannot move without it. The second runs overlapping pulls and
/// pins the invariant itself: ordered by revision, the poll counts are
/// exactly `1..=n` and the clock never runs backwards.
///
/// MUTATION GUARD: move the `polls.fetch_add` and the `unix_ms()` sample
/// back above `session.state.lock()` and the first half goes red at once.
#[tokio::test]
async fn a_pull_counts_itself_under_the_lock_that_orders_its_write() {
    /// Records what each pull asked the store to persist about liveness.
    struct RecordingStore {
        polls: Mutex<Vec<(u64, u64, u64)>>,
    }

    impl MailboxStore for RecordingStore {
        fn hydrate(&self) -> anyhow::Result<StoredState> {
            Ok(StoredState::default())
        }
        fn insert_session(&self, _session: &StoredSession) -> anyhow::Result<()> {
            Ok(())
        }
        fn record_poll(&self, _session_id: &str, polls: u64, at_unix_ms: u64, revision: u64) -> anyhow::Result<()> {
            self.polls.lock().push((revision, polls, at_unix_ms));
            Ok(())
        }
        fn enqueue(&self, _assignment: &StoredAssignment, _at_front: bool) -> anyhow::Result<()> {
            Ok(())
        }
        fn move_to_queue(
            &self,
            _assignment_id: &str,
            _queue: Queue,
            _deliveries: u32,
            _to_front: bool,
            _revision: u64,
        ) -> anyhow::Result<()> {
            Ok(())
        }
        fn complete_assignment(&self, _assignment_id: &str, _result: &StoredResult) -> anyhow::Result<()> {
            Ok(())
        }
        fn cascade_session(&self, _session_id: &str, _results: &[StoredResult]) -> anyhow::Result<()> {
            Ok(())
        }
    }

    let store = Arc::new(RecordingStore {
        polls: Mutex::new(Vec::new()),
    });
    let sessions = Arc::new(ChatSessions::new());
    sessions.attach_store(Arc::clone(&store) as Arc<dyn MailboxStore>);
    let registration = sessions.register(LABEL, None).expect("test: registration");
    let session = sessions
        .find(&registration.session_id)
        .expect("test: the session is registered");

    // Half one, deterministic: while the state lock is held here, no pull
    // may count itself, because the count belongs to the same critical
    // section as the revision that orders it.
    let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let blocked = {
        let guard = session.state.lock();
        let blocked = {
            let sessions = Arc::clone(&sessions);
            let started = Arc::clone(&started);
            let session_id = registration.session_id.clone();
            let token = registration.token.clone();
            std::thread::spawn(move || {
                started.store(true, Ordering::SeqCst);
                sessions.pull(&session_id, &token, &[], Some(1))
            })
        };
        while !started.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        // Long enough that a pull sampling its counter before the lock has
        // finished doing so many times over.
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(
            session.polls.load(Ordering::Relaxed),
            0,
            "a pull may not count itself before it holds the lock that mints its revision"
        );
        drop(guard);
        blocked
    };
    blocked
        .join()
        .expect("test: the blocked pulling thread")
        .expect("test: the blocked pull still answers");

    // Half two: the invariant itself, under real overlap.
    let threads = (0..4)
        .map(|_| {
            let sessions = Arc::clone(&sessions);
            let session_id = registration.session_id.clone();
            let token = registration.token.clone();
            std::thread::spawn(move || {
                for _ in 0..50 {
                    sessions
                        .pull(&session_id, &token, &[], Some(1))
                        .expect("test: concurrent pull");
                }
            })
        })
        .collect::<Vec<_>>();
    for thread in threads {
        thread.join().expect("test: a concurrent pulling thread");
    }

    let mut recorded = store.polls.lock().clone();
    recorded.sort_by_key(|(revision, _, _)| *revision);
    assert_eq!(recorded.len(), 201, "every pull records its liveness exactly once");
    let mut previous_at_unix_ms = 0_u64;
    for (index, (revision, polls, at_unix_ms)) in recorded.iter().enumerate() {
        let expected = index as u64 + 1;
        assert_eq!(
            *polls, expected,
            "revision {revision} carries poll count {polls} where revision order requires {expected}: \
                 a higher revision must never carry a lower count"
        );
        assert!(
            *at_unix_ms >= previous_at_unix_ms,
            "revision {revision} carries a clock reading older than the revision before it"
        );
        previous_at_unix_ms = *at_unix_ms;
    }
}

/// Mutation: log the raw chain in write_through_failed.
#[test]
fn mailbox_failure_logs_hide_nested_credentials() {
    let error = anyhow::anyhow!("token=opaque7credential").context("failed");
    let (_, logs) = crate::runtime::sqlite_pool::log_capture::capturing_logs(|| {
        write_through_failed("report", &error);
    });
    assert!(logs.contains("failed: token=[REDACTED]"), "{logs}");
    assert!(!logs.contains("opaque7credential"), "{logs}");
}
