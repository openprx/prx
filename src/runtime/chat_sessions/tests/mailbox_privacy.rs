use super::*;

/// The module promises `0600` for a file that holds assignment bodies and
/// plaintext origins. Under WAL that promise is about three files: the
/// `-wal` is where an un-checkpointed assignment actually lives, and it
/// used to be created `0644` by SQLite while only the (empty) main file was
/// restricted.
///
/// MUTATION GUARD: chmod only the database file in `restrict_permissions`
/// (the shape this replaced) and the second half — a database file that
/// already exists with the mode an older build left behind — fails with a
/// `0644` `-wal`.
#[cfg(unix)]
#[tokio::test]
async fn the_mailbox_database_and_its_sidecars_are_private_to_their_owner() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("test: tempdir");
    let db = dir.path().join("state").join("chat-mailbox.db");
    let sessions = mailbox_at(&db);
    let registration = sessions.register(LABEL, None).expect("test: registration");
    sessions
        .assign(
            &operator_policy(),
            &AssignPrincipal::operator_plane(),
            &registration.session_id,
            "SECRETTASKMARKER",
            Disposition::Queue,
        )
        .expect("test: assignment accepted");

    let mut checked = 0usize;
    for file in mailbox_files(&db) {
        let Ok(metadata) = std::fs::metadata(&file) else {
            continue;
        };
        checked += 1;
        assert_eq!(
            metadata.permissions().mode() & 0o777,
            0o600,
            "{} must be readable by its owner only",
            file.display()
        );
    }
    assert_eq!(
        checked, 3,
        "a WAL database is three files, and all three carry the assignment body"
    );

    // The body really is out there in the clear, which is what the mode is
    // protecting: a test that passed because nothing had been written yet
    // would be no test at all.
    let found = mailbox_files(&db).into_iter().any(|file| {
        std::fs::read(&file).is_ok_and(|bytes| {
            bytes
                .windows("SECRETTASKMARKER".len())
                .any(|window| window == b"SECRETTASKMARKER")
        })
    });
    assert!(
        found,
        "the assignment body must be on disk for this test to mean anything"
    );

    // A database file an older build left behind is `0644`, and SQLite gives
    // its sidecars the mode of the file it finds. Opening such a file has to
    // fix all three, not just the one this module used to name.
    let legacy_dir = tempfile::tempdir().expect("test: tempdir");
    let legacy = legacy_dir.path().join("state").join("chat-mailbox.db");
    std::fs::create_dir_all(legacy_dir.path().join("state")).expect("test: state directory");
    std::fs::write(&legacy, b"").expect("test: pre-existing database file");
    std::fs::set_permissions(&legacy, std::fs::Permissions::from_mode(0o644)).expect("test: legacy mode");
    let legacy_sessions = mailbox_at(&legacy);
    let legacy_registration = legacy_sessions.register(LABEL, None).expect("test: registration");
    legacy_sessions
        .assign(
            &operator_policy(),
            &AssignPrincipal::operator_plane(),
            &legacy_registration.session_id,
            "SECRETTASKMARKER",
            Disposition::Queue,
        )
        .expect("test: assignment accepted");
    for file in mailbox_files(&legacy) {
        let Ok(metadata) = std::fs::metadata(&file) else {
            continue;
        };
        assert_eq!(
            metadata.permissions().mode() & 0o777,
            0o600,
            "opening a legacy world-readable mailbox must restrict {} too",
            file.display()
        );
    }
}

/// A store write is blocking, and SQLite can be made to block for as long as
/// another process holds the file lock. Doing that write inside
/// `session.state.lock()` would put the whole session — every `/sessions`
/// listing, every new assignment for it — behind a lock this process does
/// not own.
///
/// MUTATION GUARD: move the `flush_pending` call back inside the
/// `session.state.lock()` scope in `pull` and the probe below never gets an
/// answer within its timeout.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_blocked_mailbox_write_does_not_freeze_the_session_it_writes_for() {
    use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

    struct BlockingStore {
        entered: SyncSender<()>,
        release: Mutex<Receiver<()>>,
        blocked_once: std::sync::atomic::AtomicBool,
    }

    impl MailboxStore for BlockingStore {
        fn hydrate(&self) -> anyhow::Result<StoredState> {
            Ok(StoredState::default())
        }
        fn insert_session(&self, _session: &StoredSession) -> anyhow::Result<()> {
            Ok(())
        }
        fn record_poll(&self, _session_id: &str, _polls: u64, _at_unix_ms: u64, _revision: u64) -> anyhow::Result<()> {
            if !self.blocked_once.swap(true, Ordering::SeqCst) {
                let _ = self.entered.send(());
                // Stands in for a database file locked by another process.
                let _ = self.release.lock().recv();
            }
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

    let (entered_tx, entered_rx) = sync_channel::<()>(1);
    let (release_tx, release_rx) = sync_channel::<()>(1);
    let sessions = Arc::new(ChatSessions::new());
    sessions.attach_store(Arc::new(BlockingStore {
        entered: entered_tx,
        release: Mutex::new(release_rx),
        blocked_once: std::sync::atomic::AtomicBool::new(false),
    }));
    let registration = sessions.register(LABEL, None).expect("test: registration");
    sessions
        .assign(
            &operator_policy(),
            &AssignPrincipal::operator_plane(),
            &registration.session_id,
            "do a thing",
            Disposition::Queue,
        )
        .expect("test: assignment accepted");

    let puller = {
        let sessions = Arc::clone(&sessions);
        let session_id = registration.session_id.clone();
        let token = registration.token;
        std::thread::spawn(move || sessions.pull(&session_id, &token, &[], None))
    };
    entered_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("test: the pull must reach the store");

    let (probe_tx, probe_rx) = sync_channel::<usize>(1);
    let probe = {
        let sessions = Arc::clone(&sessions);
        std::thread::spawn(move || {
            let listed = sessions.list().len();
            let _ = probe_tx.send(listed);
        })
    };
    let answered = probe_rx.recv_timeout(std::time::Duration::from_secs(2));
    let _ = release_tx.send(());
    probe.join().expect("test: the probe thread");
    let pulled = puller
        .join()
        .expect("test: the pulling thread")
        .expect("test: the pull itself must still succeed");

    assert_eq!(
        answered.ok(),
        Some(1),
        "a mailbox write that is stuck on a foreign lock must not hold the session state lock"
    );
    assert_eq!(
        tasks_in_order(&pulled),
        vec!["do a thing".to_string()],
        "the write-through is still owed, and the work is still delivered"
    );
}

/// A store that refuses every write costs durability and nothing else.
///
/// This is the availability trade-off stated in the module header, and it
/// is only a claim until something asserts it: an assignment must still be
/// accepted, delivered and reported while the disk is saying no.
#[tokio::test]
async fn a_store_that_fails_every_write_still_delivers_work() {
    struct RefusingStore;
    impl MailboxStore for RefusingStore {
        fn hydrate(&self) -> anyhow::Result<StoredState> {
            anyhow::bail!("no")
        }
        fn insert_session(&self, _session: &StoredSession) -> anyhow::Result<()> {
            anyhow::bail!("no")
        }
        fn record_poll(&self, _session_id: &str, _polls: u64, _at_unix_ms: u64, _revision: u64) -> anyhow::Result<()> {
            anyhow::bail!("no")
        }
        fn enqueue(&self, _assignment: &StoredAssignment, _at_front: bool) -> anyhow::Result<()> {
            anyhow::bail!("no")
        }
        fn move_to_queue(
            &self,
            _assignment_id: &str,
            _queue: Queue,
            _deliveries: u32,
            _to_front: bool,
            _revision: u64,
        ) -> anyhow::Result<()> {
            anyhow::bail!("no")
        }
        fn complete_assignment(&self, _assignment_id: &str, _result: &StoredResult) -> anyhow::Result<()> {
            anyhow::bail!("no")
        }
        fn cascade_session(&self, _session_id: &str, _results: &[StoredResult]) -> anyhow::Result<()> {
            anyhow::bail!("no")
        }
    }

    let sessions = Arc::new(ChatSessions::new());
    sessions.attach_store(Arc::new(RefusingStore));
    let registration = sessions
        .register(LABEL, None)
        .expect("test: registration must still succeed");
    sessions
        .assign(
            &operator_policy(),
            &AssignPrincipal::operator_plane(),
            &registration.session_id,
            "do a thing",
            Disposition::Queue,
        )
        .expect("test: a failed write must not fail the assignment");
    let pulled = sessions
        .pull(&registration.session_id, &registration.token, &[], None)
        .expect("test: pull");
    assert_eq!(tasks_in_order(&pulled), vec!["do a thing".to_string()]);
    let assignment_id = pulled
        .assignments
        .first()
        .map(|assignment| assignment.assignment_id.clone())
        .expect("test: one assignment");
    sessions
        .report(
            &registration.session_id,
            &registration.token,
            &assignment_id,
            ResultStatus::Completed,
            "done",
        )
        .expect("test: reporting must still succeed");
}

/// A restored session is as old as its last real pull.
///
/// The failure this forbids is a restart that makes every session look
/// freshly alive: an operator would read `polling` for chats that died with
/// the daemon, and the listing's whole job is to hand them evidence.
#[tokio::test]
async fn a_restored_session_is_stale_until_it_pulls_again() {
    let dir = tempfile::tempdir().expect("test: tempdir");
    let db = dir.path().join("state").join("chat-mailbox.db");

    let registration = {
        let before = mailbox_at(&db);
        let registration = before.register(LABEL, None).expect("test: registration");
        before
            .pull(&registration.session_id, &registration.token, &[], None)
            .expect("test: pull");
        registration
    };

    // Backdate the stored evidence rather than the live one: the question
    // is what the *next* process believes about a pull it never saw.
    let conn = rusqlite::Connection::open(&db).expect("test: open the mailbox file");
    let silent_ms = u64::try_from(SILENT_AFTER.as_millis()).unwrap_or(u64::MAX);
    let long_ago = unix_ms().saturating_sub(silent_ms.saturating_mul(4));
    conn.execute(
        "UPDATE chat_sessions SET last_poll_at_unix_ms = ?1",
        rusqlite::params![i64::try_from(long_ago).unwrap_or(i64::MAX)],
    )
    .expect("test: backdate the stored pull");
    drop(conn);

    let after = mailbox_at(&db);
    let listed = after.list();
    let session = listed
        .iter()
        .find(|session| session.session_id == registration.session_id)
        .expect("test: the session must be restored");
    assert_eq!(
        session.liveness,
        ChatLiveness::Silent,
        "a session restored from disk must report the age of its last real pull, not the age of the restart"
    );
    assert_eq!(session.polls, 1, "the pull count survives the restart too");

    // And a real pull clears it, because the evidence is now first-hand.
    after
        .pull(&registration.session_id, &registration.token, &[], None)
        .expect("test: pull");
    let listed = after.list();
    let session = listed
        .iter()
        .find(|session| session.session_id == registration.session_id)
        .expect("test: the session is still there");
    assert_eq!(session.liveness, ChatLiveness::Polling);
}

/// Results outlive the process that recorded them, and their sequence keeps
/// climbing so a consumer's cursor still means something.
#[tokio::test]
async fn the_result_feed_survives_a_restart_and_keeps_its_sequence() {
    let dir = tempfile::tempdir().expect("test: tempdir");
    let db = dir.path().join("state").join("chat-mailbox.db");

    let first_seq = {
        let before = mailbox_at(&db);
        let registration = before.register(LABEL, None).expect("test: registration");
        before
            .assign(
                &operator_policy(),
                &AssignPrincipal::operator_plane(),
                &registration.session_id,
                "count the crates",
                Disposition::Queue,
            )
            .expect("test: assignment accepted");
        let pulled = before
            .pull(&registration.session_id, &registration.token, &[], None)
            .expect("test: pull");
        let assignment_id = pulled
            .assignments
            .first()
            .map(|assignment| assignment.assignment_id.clone())
            .expect("test: one assignment");
        before
            .report(
                &registration.session_id,
                &registration.token,
                &assignment_id,
                ResultStatus::Completed,
                "42 crates",
            )
            .expect("test: report")
    };

    let after = mailbox_at(&db);
    let page = after.results_after(0, RESULT_LOG_CAPACITY);
    let restored = page
        .results
        .iter()
        .find(|result| result.seq == first_seq)
        .expect("test: the result must survive the restart");
    assert_eq!(restored.status, ResultStatus::Completed);
    assert_eq!(restored.summary, "42 crates");
    assert!(
        after.results.lock().next_seq > first_seq,
        "the sequence must keep climbing across restarts, or a cached cursor starts lying"
    );
}

#[tokio::test]
async fn an_unknown_session_cannot_be_pulled_or_reported() {
    assert_eq!(
        pull("no-such-session", "token", &[], None).expect_err("test: refused"),
        ChatSessionError::UnknownSession
    );
    assert_eq!(
        report(
            "no-such-session",
            "token",
            "assignment",
            ResultStatus::Completed,
            "summary",
        )
        .expect_err("test: refused"),
        ChatSessionError::UnknownSession
    );
}

/// A pull whose persistence is still in flight must not be able to undo a
/// later pull's acknowledgement once it finally lands.
///
/// The schedule is the one the audit reproduced: the first pull mutates
/// memory and then pauses at its first store write; a retry reclaims and
/// redelivers the same assignment; a third pull acknowledges it; only then
/// is the first pull's flush released. Every write *succeeds* — the defect
/// is ordering, not durability — so the assertions are on what the file
/// says afterwards and on what a fresh process makes of it.
///
/// MUTATION GUARD: drop the revision guard from `move_to_queue` and the
/// stored queue reads `delivered` again and the replay hands acknowledged
/// work back out; drop it from `record_poll` and the stored poll count
/// falls back to 1.
#[tokio::test]
async fn a_stale_flush_cannot_overwrite_a_newer_acknowledgement() {
    use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

    /// Delegates every call to the real store, and holds the *first*
    /// `record_poll` at the door until the test lets it through.
    struct GatedStore {
        inner: SqliteMailboxStore,
        armed: std::sync::atomic::AtomicBool,
        entered: SyncSender<()>,
        release: Mutex<Receiver<()>>,
    }

    impl MailboxStore for GatedStore {
        fn hydrate(&self) -> anyhow::Result<StoredState> {
            self.inner.hydrate()
        }
        fn insert_session(&self, session: &StoredSession) -> anyhow::Result<()> {
            self.inner.insert_session(session)
        }
        fn record_poll(&self, session_id: &str, polls: u64, at_unix_ms: u64, revision: u64) -> anyhow::Result<()> {
            if self.armed.swap(false, Ordering::SeqCst) {
                let _ = self.entered.send(());
                let _ = self.release.lock().recv();
            }
            self.inner.record_poll(session_id, polls, at_unix_ms, revision)
        }
        fn enqueue(&self, assignment: &StoredAssignment, at_front: bool) -> anyhow::Result<()> {
            self.inner.enqueue(assignment, at_front)
        }
        fn move_to_queue(
            &self,
            assignment_id: &str,
            queue: Queue,
            deliveries: u32,
            to_front: bool,
            revision: u64,
        ) -> anyhow::Result<()> {
            self.inner
                .move_to_queue(assignment_id, queue, deliveries, to_front, revision)
        }
        fn complete_assignment(&self, assignment_id: &str, result: &StoredResult) -> anyhow::Result<()> {
            self.inner.complete_assignment(assignment_id, result)
        }
        fn cascade_session(&self, session_id: &str, results: &[StoredResult]) -> anyhow::Result<()> {
            self.inner.cascade_session(session_id, results)
        }
    }

    let dir = tempfile::tempdir().expect("test: tempdir");
    let db = dir.path().join("state").join("chat-mailbox.db");
    let (entered_tx, entered_rx) = sync_channel::<()>(1);
    let (release_tx, release_rx) = sync_channel::<()>(1);
    let store = Arc::new(GatedStore {
        inner: SqliteMailboxStore::open(&db).expect("test: open the mailbox store"),
        armed: std::sync::atomic::AtomicBool::new(true),
        entered: entered_tx,
        release: Mutex::new(release_rx),
    });
    let sessions = Arc::new(ChatSessions::new());
    sessions.attach_store(Arc::clone(&store) as Arc<dyn MailboxStore>);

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

    let delayed = {
        let sessions = Arc::clone(&sessions);
        let session_id = registration.session_id.clone();
        let token = registration.token.clone();
        std::thread::spawn(move || sessions.pull(&session_id, &token, &[], Some(1)))
    };
    entered_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("test: the first pull must reach the store");

    let retry = sessions
        .pull(&registration.session_id, &registration.token, &[], Some(1))
        .expect("test: the retry pull");
    assert_eq!(
        retry.assignments.first().map(|entry| entry.assignment_id.clone()),
        Some(receipt.assignment_id.clone()),
        "the retry must reclaim and redeliver the same assignment"
    );
    let acked = sessions
        .pull(
            &registration.session_id,
            &registration.token,
            std::slice::from_ref(&receipt.assignment_id),
            Some(1),
        )
        .expect("test: the acknowledging pull");
    assert_eq!(acked.acked, 1);

    let _ = release_tx.send(());
    delayed
        .join()
        .expect("test: the delayed pulling thread")
        .expect("test: the delayed pull still answers");

    let listed = sessions.list();
    let live = listed.first().expect("test: the session is registered");
    assert_eq!(live.accepted, 1, "memory holds the acknowledgement");
    assert_eq!(live.polls, 3);

    let disk = store.hydrate().expect("test: read the mailbox file back");
    assert_eq!(
        disk.assignments.first().map(|entry| entry.queue),
        Some(Queue::Accepted),
        "a flush planned before the acknowledgement must not put the assignment back on disk as delivered"
    );
    assert_eq!(
        disk.sessions.first().map(|entry| entry.polls),
        Some(3),
        "the stored poll count may not run backwards either"
    );

    drop(sessions);
    drop(store);

    let after = mailbox_at(&db);
    let listed = after.list();
    let restored = listed.first().expect("test: the session survives the restart");
    assert_eq!(
        (restored.queued, restored.delivered, restored.accepted),
        (0, 0, 1),
        "a fresh process must not hand acknowledged work back out"
    );
}

/// Attaching the same store again — which the gateway supervisor does every
/// time it restarts the gateway inside one daemon process — must not
/// duplicate the result feed.
///
/// MUTATION GUARD: replace `ResultLog::insert` with a plain `push_back` and
/// the sequences read `[1, 1, 1]`, which is what the audit reproduced.
#[tokio::test]
async fn reattaching_the_store_never_duplicates_the_result_feed() {
    let dir = tempfile::tempdir().expect("test: tempdir");
    let db = dir.path().join("state").join("chat-mailbox.db");
    let store: Arc<dyn MailboxStore> = Arc::new(SqliteMailboxStore::open(&db).expect("test: open the mailbox store"));
    let sessions = Arc::new(ChatSessions::new());
    sessions.attach_store(Arc::clone(&store));

    let registration = sessions.register(LABEL, None).expect("test: registration");
    let finish = |task: &str| {
        let receipt = sessions
            .assign(
                &operator_policy(),
                &AssignPrincipal::operator_plane(),
                &registration.session_id,
                task,
                Disposition::Queue,
            )
            .expect("test: assignment accepted");
        sessions
            .pull(&registration.session_id, &registration.token, &[], Some(1))
            .expect("test: pull");
        sessions
            .report(
                &registration.session_id,
                &registration.token,
                &receipt.assignment_id,
                ResultStatus::Completed,
                "done",
            )
            .expect("test: report")
    };
    let seqs = || {
        sessions
            .results_after(0, RESULT_LOG_CAPACITY)
            .results
            .iter()
            .map(|result| result.seq)
            .collect::<Vec<_>>()
    };

    let first = finish("count the crates");
    assert_eq!(seqs(), vec![first]);

    sessions.attach_store(Arc::clone(&store));
    assert_eq!(seqs(), vec![first], "a second attachment replays the same result once");
    sessions.attach_store(Arc::clone(&store));
    assert_eq!(seqs(), vec![first], "and a third changes nothing either");

    let second = finish("count them again");
    assert_eq!(seqs(), vec![first, second]);
    sessions.attach_store(Arc::clone(&store));
    assert_eq!(
        seqs(),
        vec![first, second],
        "replaying old and new results together must keep one ordered entry each"
    );

    let page = sessions.results_after(first, RESULT_LOG_CAPACITY);
    assert_eq!(
        page.results.iter().map(|result| result.seq).collect::<Vec<_>>(),
        vec![second],
        "a consumer cursor must still mean what it meant"
    );
    assert_eq!(
        page.oldest_seq, first,
        "nothing was trimmed, so nothing may be reported missed"
    );
}

/// The feed is a bounded, ordered, duplicate-free log whatever order
/// entries arrive in — a replay may hand it sequences it already has, and
/// sequences it trimmed long ago.
#[test]
fn the_result_log_merges_by_sequence_and_keeps_its_retention_floor() {
    fn entry(seq: u64) -> AssignmentResult {
        AssignmentResult {
            seq,
            assignment_id: format!("assignment-{seq}"),
            session_id: "session".to_string(),
            session_label: LABEL.to_string(),
            disposition: Disposition::Queue,
            status: ResultStatus::Completed,
            summary: "done".to_string(),
            completed_at_unix_ms: 0,
            origin: AssignPrincipal::operator_plane(),
        }
    }

    let mut log = ResultLog::new();
    let overflow = u64::try_from(RESULT_LOG_CAPACITY).unwrap_or(u64::MAX) + 2;
    for seq in 1..=overflow {
        assert_eq!(log.insert(entry(seq)), Admission::Added);
    }
    assert_eq!(log.entries.len(), RESULT_LOG_CAPACITY);
    assert_eq!(log.oldest_seq, 3, "the two oldest entries were trimmed");

    assert_eq!(log.insert(entry(overflow)), Admission::Duplicate);
    assert_eq!(
        log.entries.len(),
        RESULT_LOG_CAPACITY,
        "a duplicate sequence is merged, not appended"
    );

    assert_eq!(
        log.insert(entry(1)),
        Admission::BelowFloor,
        "a refusal below the floor is reported, so a live one can be logged"
    );
    assert_eq!(
        log.oldest_seq, 3,
        "a sequence the feed already trimmed must not come back below its floor"
    );
    assert_eq!(log.entries.front().map(|first| first.seq), Some(3));

    assert_eq!(log.insert(entry(overflow + 5)), Admission::Added);
    assert!(
        log.entries.iter().map(|held| held.seq).is_sorted(),
        "the feed stays ordered by sequence"
    );
    assert!(
        log.next_seq > overflow + 5,
        "minting must never reuse a sequence it replayed"
    );
}

/// Every result is on the feed before a later sequence can be minted.
///
/// Two reports finishing at once used to publish in whatever order their
/// store writes returned. When a later sequence landed first, the feed's
/// floor jumped past the earlier one, the earlier result was refused as
/// "already trimmed" although its report had succeeded, and its assignment
/// row retired anyway: the `chat_assignment` return trip for it ended
/// `ResultEvicted` instead of `Delivered` and the correspondent was told
/// the answer was lost. A cursor that had read the later entry skipped the
/// earlier one for good.
///
/// The store write is where the interleaving happened, so this store
/// records, from inside each write that carries a result, whether another
/// thread could mint a sequence at that moment. It covers all three
/// places that mint: a report, an operator kill, and a deregistration.
///
/// What this test pins at run time is that the turn is held *during* the
/// write. That publishing happens before the turn ends is pinned at
/// compile time: a [`Minted`] borrows the [`PublicationTurn`] that minted
/// it and only [`PublicationTurn::publish`] consumes it, so carrying a
/// result out of its turn and publishing it afterwards does not build.
///
/// MUTATION GUARD: write outside the turn on any of the three paths and
/// this test goes red; publish after the turn is dropped and the crate
/// does not compile (E0505).
#[tokio::test]
async fn a_result_is_on_the_feed_before_a_later_sequence_can_be_minted() {
    use std::sync::{OnceLock, Weak};

    #[derive(Default)]
    struct ObservingStore {
        sessions: OnceLock<Weak<ChatSessions>>,
        minting_open: Mutex<Vec<(&'static str, bool)>>,
    }

    impl ObservingStore {
        fn observe(&self, path: &'static str) {
            let open = self
                .sessions
                .get()
                .and_then(Weak::upgrade)
                .is_some_and(|sessions| sessions.publication.try_lock().is_some());
            self.minting_open.lock().push((path, open));
        }
    }

    impl MailboxStore for ObservingStore {
        fn hydrate(&self) -> anyhow::Result<StoredState> {
            Ok(StoredState::default())
        }
        fn insert_session(&self, _session: &StoredSession) -> anyhow::Result<()> {
            Ok(())
        }
        fn record_poll(&self, _: &str, _: u64, _: u64, _: u64) -> anyhow::Result<()> {
            Ok(())
        }
        fn enqueue(&self, _assignment: &StoredAssignment, _at_front: bool) -> anyhow::Result<()> {
            Ok(())
        }
        fn move_to_queue(&self, _: &str, _: Queue, _: u32, _: bool, _: u64) -> anyhow::Result<()> {
            Ok(())
        }
        fn complete_assignment(&self, _assignment_id: &str, _result: &StoredResult) -> anyhow::Result<()> {
            self.observe("complete_assignment");
            Ok(())
        }
        fn cascade_session(&self, _session_id: &str, results: &[StoredResult]) -> anyhow::Result<()> {
            if !results.is_empty() {
                self.observe("cascade_session");
            }
            Ok(())
        }
    }

    let store = Arc::new(ObservingStore::default());
    let sessions = Arc::new(ChatSessions::new());
    store
        .sessions
        .set(Arc::downgrade(&sessions))
        .expect("test: the store is observed once");
    sessions.attach_store(Arc::clone(&store) as Arc<dyn MailboxStore>);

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
    let reported = assign("report on this one");
    let killed = assign("this one is killed");
    let _cascaded = assign("this one goes with the session");
    sessions
        .pull(&registration.session_id, &registration.token, &[], Some(3))
        .expect("test: delivery");

    sessions
        .report(
            &registration.session_id,
            &registration.token,
            &reported.assignment_id,
            ResultStatus::Completed,
            "done",
        )
        .expect("test: report accepted");
    let session = sessions
        .find(&registration.session_id)
        .expect("test: the session is registered");
    sessions.discard(&session, &killed.assignment_id);
    drop(session);
    sessions.deregister(&registration.session_id);

    let observed = store.minting_open.lock().clone();
    assert_eq!(
        observed,
        vec![
            ("complete_assignment", false),
            ("complete_assignment", false),
            ("cascade_session", false),
        ],
        "while a result is being written, no later sequence may be minted (true = another thread could have minted)"
    );
    assert_eq!(
        sessions
            .results_after(0, RESULT_LOG_CAPACITY)
            .results
            .iter()
            .map(|result| result.seq)
            .collect::<Vec<_>>(),
        vec![1, 2, 3],
        "all three results are on the feed, in sequence order"
    );
}

/// A store write that sits out its whole contention budget, the way one
/// does while a foreign process holds the mailbox file lock.
struct StuckStore;

impl MailboxStore for StuckStore {
    fn hydrate(&self) -> anyhow::Result<StoredState> {
        Ok(StoredState::default())
    }
    fn insert_session(&self, _session: &StoredSession) -> anyhow::Result<()> {
        Ok(())
    }
    fn record_poll(&self, _: &str, _: u64, _: u64, _: u64) -> anyhow::Result<()> {
        Ok(())
    }
    fn enqueue(&self, _assignment: &StoredAssignment, _at_front: bool) -> anyhow::Result<()> {
        Ok(())
    }
    fn move_to_queue(&self, _: &str, _: Queue, _: u32, _: bool, _: u64) -> anyhow::Result<()> {
        Ok(())
    }
    fn complete_assignment(&self, _assignment_id: &str, _result: &StoredResult) -> anyhow::Result<()> {
        std::thread::sleep(crate::runtime::sqlite_pool::bounded_busy_remaining());
        anyhow::bail!("database is locked")
    }
    fn cascade_session(&self, _session_id: &str, _results: &[StoredResult]) -> anyhow::Result<()> {
        std::thread::sleep(crate::runtime::sqlite_pool::bounded_busy_remaining());
        anyhow::bail!("database is locked")
    }
}

/// Reports queued behind a stuck database give up together, within about
/// one contention budget, instead of one budget each.
///
/// The publication lock serializes result writers. With the budget opened
/// only inside the store write, each queued report started a fresh
/// [`crate::runtime::sqlite_pool::BOUNDED_BUSY_WAIT`] once it got the
/// lock, so the K-th report answered after K budgets. The budget is now
/// opened before the lock is taken and bounds the wait for it too: the
/// first report spends it on the database, the rest lose durability for
/// their result, as the store's own lock timeout would make them, and
/// still publish in order.
///
/// Four reports: about four budgets before, about one after. The bound
/// asserted is two, so only the serial pile-up can cross it.
///
/// MUTATION GUARD: open the budget after taking `publication`, or wait
/// for `publication` without a bound, and this test goes red.
#[test]
fn reports_queued_behind_a_stuck_database_give_up_within_one_budget() {
    use crate::runtime::sqlite_pool::BOUNDED_BUSY_WAIT;
    const REPORTS: usize = 4;

    let sessions = Arc::new(ChatSessions::new());
    sessions.attach_store(Arc::new(StuckStore));
    let registration = sessions.register(LABEL, None).expect("test: registration");
    let receipts = (0..REPORTS)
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
        })
        .collect::<Vec<_>>();
    sessions
        .pull(&registration.session_id, &registration.token, &[], Some(REPORTS))
        .expect("test: delivery");

    let started = Instant::now();
    std::thread::scope(|scope| {
        for receipt in &receipts {
            let sessions = &sessions;
            let registration = &registration;
            scope.spawn(move || {
                sessions
                    .report(
                        &registration.session_id,
                        &registration.token,
                        &receipt.assignment_id,
                        ResultStatus::Completed,
                        "done",
                    )
                    .expect("test: a report is accepted even when it cannot be made durable")
            });
        }
    });
    let elapsed = started.elapsed();

    assert!(
        elapsed < BOUNDED_BUSY_WAIT * 2,
        "{REPORTS} reports behind a stuck database took {elapsed:?}; the budget is {BOUNDED_BUSY_WAIT:?}"
    );
    assert_eq!(
        sessions
            .results_after(0, RESULT_LOG_CAPACITY)
            .results
            .iter()
            .map(|result| result.seq)
            .collect::<Vec<_>>(),
        (1..=u64::try_from(REPORTS).unwrap_or(u64::MAX)).collect::<Vec<_>>(),
        "every result still reaches the feed, in sequence order"
    );
}
