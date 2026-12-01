use super::{
    HistoryEntry, PROCESS_TERMINATION_REQUEST_TIMEOUT_SECS, SpawnDelegationStatus, SpawnLineage, SubAgentRun,
    SubAgentStatus,
};
use chrono::Utc;
use std::sync::Arc;
use tokio::sync::{RwLock, watch};

/// Everything the registry row for a process-mode run is built from.
pub(super) struct ProcessModeRunSeed<'a> {
    pub(super) id: String,
    pub(super) task: String,
    pub(super) lineage: &'a SpawnLineage,
    pub(super) recipient: Option<String>,
    pub(super) channel_name: Option<String>,
    pub(super) process_control: Arc<ProcessRunControl>,
    pub(super) history: Arc<RwLock<Vec<HistoryEntry>>>,
    pub(super) steer_tx: tokio::sync::mpsc::Sender<String>,
    pub(super) parent_run_id: Option<String>,
    pub(super) session_scope_key: String,
    pub(super) spawn_depth: usize,
    pub(super) delegation: Option<SpawnDelegationStatus>,
    pub(super) progress: Arc<crate::agent::idle::ProgressBeat>,
    pub(super) batch_id: Option<String>,
}

/// Build the registry row for a process-mode run.
///
/// Split out from the spawn path so the steering wiring is testable: the row a
/// process-mode spawn publishes must always carry a live `steer_tx`, otherwise
/// `sessions_send` rejects the run as a "legacy run without steer support".
pub(super) fn new_process_mode_run(seed: ProcessModeRunSeed<'_>) -> SubAgentRun {
    SubAgentRun {
        agent_partition: None,
        id: seed.id,
        task: seed.task,
        owner_id: seed.lineage.owner_id.clone(),
        topic_id: seed.lineage.topic_id.clone(),
        source_message_event_id: seed.lineage.source_message_event_id.clone(),
        started_at: Utc::now(),
        finished_at: None,
        status: SubAgentStatus::Running,
        recipient: seed.recipient,
        channel_name: seed.channel_name,
        abort_handle: None,
        process_control: Some(seed.process_control),
        task_control: None,
        history: seed.history,
        steer_tx: Some(seed.steer_tx),
        parent_run_id: seed.parent_run_id,
        session_scope_key: seed.session_scope_key,
        spawn_depth: seed.spawn_depth,
        delegation: seed.delegation,
        token_usage_records: Vec::new(),
        progress: seed.progress,
        batch_id: seed.batch_id,
    }
}

/// Why a process worker ended without its own result because its owner went
/// away. A closed set: each code is the exact text of the durable terminal row
/// and of the run's termination reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OwnerLossReason {
    /// The owning process exited and stopped the worker first.
    OwnerExited,
    /// The owning process is gone; a later start found the retained snapshot.
    OwnerGone,
}

impl OwnerLossReason {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::OwnerExited => "owner_exited",
            Self::OwnerGone => "owner_gone",
        }
    }

    /// The reason whose [`Self::code`] is `code`, read back from a stored
    /// owner-loss marker; `None` for any other text.
    pub(crate) fn from_code(code: &str) -> Option<Self> {
        [Self::OwnerExited, Self::OwnerGone]
            .into_iter()
            .find(|reason| reason.code() == code)
    }
}

/// Process-mode runs owned by this process, so an exiting owner can stop
/// them. Entries are weak: a finished run is pruned on the next registration
/// or stop, so the list never outgrows the live runs.
static OWNED_PROCESS_RUNS: parking_lot::Mutex<Vec<std::sync::Weak<ProcessRunControl>>> =
    parking_lot::const_mutex(Vec::new());

fn owned_run_is_live(control: &ProcessRunControl) -> bool {
    !control.recovery_only && control.finalization().is_none()
}

/// Record a process-mode run this process owns.
pub(super) fn track_owned_process_run(control: &Arc<ProcessRunControl>) {
    let mut runs = OWNED_PROCESS_RUNS.lock();
    runs.retain(|run| run.upgrade().is_some_and(|run| owned_run_is_live(&run)));
    runs.push(Arc::downgrade(control));
}

/// What an exiting owner did to its running process-mode children.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OwnerExitSummary {
    /// Running children asked to stop.
    pub requested: usize,
    /// Children whose owner published a finalization within the bound.
    pub finalized: usize,
}

/// Stop every running process-mode child this process owns before it exits.
///
/// Each child gets the existing termination request with the closed reason
/// [`OwnerLossReason::OwnerExited`]; its sole owner then signals, reaps and
/// records a durable terminal row before it publishes finalization. A child
/// that already finished keeps its real outcome. All requests run at once and
/// the whole stop is bounded by `bound`; a child still pending after it is
/// left to the start-up sweep of the next process.
pub async fn stop_owned_process_runs(bound: std::time::Duration) -> OwnerExitSummary {
    let controls: Vec<Arc<ProcessRunControl>> = {
        let mut runs = OWNED_PROCESS_RUNS.lock();
        runs.retain(|run| run.upgrade().is_some_and(|run| owned_run_is_live(&run)));
        runs.iter().filter_map(std::sync::Weak::upgrade).collect()
    };
    if controls.is_empty() {
        return OwnerExitSummary::default();
    }
    let reason = OwnerLossReason::OwnerExited.code();
    let requests = futures_util::future::join_all(
        controls
            .iter()
            .map(|control| control.request_termination_with_timeout(reason, bound)),
    );
    let finalized = tokio::time::timeout(bound, requests).await.map_or(0, |results| {
        results
            .iter()
            .filter(|result| matches!(result, ProcessTerminationRequestResult::Finalized(_)))
            .count()
    });
    let summary = OwnerExitSummary {
        requested: controls.len(),
        finalized,
    };
    tracing::info!(
        requested = summary.requested,
        finalized = summary.finalized,
        "exiting owner stopped its process-mode children"
    );
    summary
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessFinalization {
    Natural,
    Terminated,
    TerminationFailed,
    Unconfirmed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessTerminationRequestResult {
    Finalized(ProcessFinalization),
    Pending,
}

/// Answer to a kill request for a run that has already finished.
///
/// Ends the process groups the run's workers recorded that still run, such as
/// a job a command put in the background with `nohup ... &`, and says how many.
/// `label` names the run ("Run `<id>`"); `fallback` is the answer when nothing
/// was running.
pub(crate) async fn kill_finished_run(
    control: Option<Arc<ProcessRunControl>>,
    label: &str,
    fallback: crate::tools::traits::ToolResult,
) -> crate::tools::traits::ToolResult {
    let ended = match control {
        Some(control) => control.end_recorded_groups().await,
        None => 0,
    };
    if ended == 0 {
        return fallback;
    }
    let groups = if ended == 1 { "group" } else { "groups" };
    crate::tools::traits::ToolResult {
        success: true,
        output: format!("{label} had already finished; ended {ended} background process {groups} it left running."),
        error: None,
    }
}

/// Per-run process lifecycle control. The first termination reason wins and
/// every requester waits for the sole process owner to publish finalization.
#[derive(Debug)]
pub(crate) struct ProcessRunControl {
    /// A recovery projection has no live process owner and cannot signal it.
    pub(super) recovery_only: bool,
    termination_tx: watch::Sender<Option<String>>,
    pub(super) finalized_tx: watch::Sender<Option<ProcessFinalization>>,
    request_timeout: std::time::Duration,
    /// Process groups each worker of this run reported starting. Kept for as
    /// long as this control lives, that is as long as the run's row, so a kill
    /// of the finished run still reaches background jobs its commands left
    /// running (`nohup sleep 300 &`). A normal exit does not end them.
    worker_groups: parking_lot::Mutex<Vec<Arc<crate::runtime::descendant_groups::WorkerGroups>>>,
    #[cfg(test)]
    timeout_barrier: Option<Arc<tokio::sync::Barrier>>,
}

impl ProcessRunControl {
    pub(super) fn new() -> Arc<Self> {
        Self::new_with_request_timeout(std::time::Duration::from_secs(PROCESS_TERMINATION_REQUEST_TIMEOUT_SECS))
    }

    pub(super) fn new_with_request_timeout(request_timeout: std::time::Duration) -> Arc<Self> {
        let (termination_tx, _) = watch::channel(None);
        let (finalized_tx, _) = watch::channel(None);
        Arc::new(Self {
            recovery_only: false,
            termination_tx,
            finalized_tx,
            request_timeout,
            worker_groups: parking_lot::Mutex::new(Vec::new()),
            #[cfg(test)]
            timeout_barrier: None,
        })
    }

    pub(super) fn recovered_unconfirmed() -> Arc<Self> {
        let (termination_tx, _) = watch::channel(None);
        let (finalized_tx, _) = watch::channel(Some(ProcessFinalization::Unconfirmed));
        Arc::new(Self {
            recovery_only: true,
            termination_tx,
            finalized_tx,
            request_timeout: std::time::Duration::from_secs(PROCESS_TERMINATION_REQUEST_TIMEOUT_SECS),
            worker_groups: parking_lot::Mutex::new(Vec::new()),
            #[cfg(test)]
            timeout_barrier: None,
        })
    }

    pub(super) async fn termination_requested(&self) -> String {
        let mut receiver = self.termination_tx.subscribe();
        loop {
            let reason = receiver.borrow_and_update().clone();
            if let Some(reason) = reason {
                return reason;
            }
            if receiver.changed().await.is_err() {
                return "process owner stopped".to_string();
            }
        }
    }

    pub(crate) async fn request_termination(&self, reason: &str) -> ProcessTerminationRequestResult {
        self.request_termination_with_timeout(reason, self.request_timeout)
            .await
    }

    pub(super) async fn request_termination_with_timeout(
        &self,
        reason: &str,
        wait_timeout: std::time::Duration,
    ) -> ProcessTerminationRequestResult {
        let reason = reason.to_string();
        self.termination_tx.send_if_modified(|current| {
            if current.is_some() {
                false
            } else {
                *current = Some(reason);
                true
            }
        });

        let wait_for_owner = async {
            let mut receiver = self.finalized_tx.subscribe();
            loop {
                let finalization = *receiver.borrow_and_update();
                if let Some(finalization) = finalization {
                    return ProcessTerminationRequestResult::Finalized(finalization);
                }
                if receiver.changed().await.is_err() {
                    return ProcessTerminationRequestResult::Pending;
                }
            }
        };
        // The test-only timeout barrier must be awaited before the final state
        // read, so this branch cannot use Clippy's synchronous map_or_else form.
        #[allow(clippy::option_if_let_else)]
        match tokio::time::timeout(wait_timeout, wait_for_owner).await {
            Ok(result) => result,
            Err(_) => {
                #[cfg(test)]
                if let Some(barrier) = &self.timeout_barrier {
                    barrier.wait().await;
                    barrier.wait().await;
                }
                self.finalization().map_or_else(
                    || ProcessTerminationRequestResult::Pending,
                    ProcessTerminationRequestResult::Finalized,
                )
            }
        }
    }

    pub(super) fn finalize(&self, finalization: ProcessFinalization) {
        self.finalized_tx.send_if_modified(|current| {
            if current.is_some() {
                false
            } else {
                *current = Some(finalization);
                true
            }
        });
    }

    pub(crate) fn finalization(&self) -> Option<ProcessFinalization> {
        *self.finalized_tx.borrow()
    }

    /// Resolve once the sole owner has published a finalization — or once it is
    /// gone without publishing one, which is the same thing for a waiter that
    /// only needs to know the run is over.
    pub(crate) async fn finalized(&self) {
        let mut receiver = self.finalized_tx.subscribe();
        while receiver.borrow_and_update().is_none() {
            if receiver.changed().await.is_err() {
                return;
            }
        }
    }

    /// Keep the process groups a worker of this run reports.
    pub(super) fn record_worker_groups(&self, groups: Arc<crate::runtime::descendant_groups::WorkerGroups>) {
        self.worker_groups.lock().push(groups);
    }

    /// End the recorded groups that still have a live member in their
    /// worker's session; returns how many were signalled. Reads the process
    /// table, so it runs off the async workers.
    pub(crate) async fn end_recorded_groups(self: Arc<Self>) -> usize {
        let groups = self.worker_groups.lock().clone();
        if groups.is_empty() {
            return 0;
        }
        #[cfg(unix)]
        {
            match tokio::task::spawn_blocking(move || {
                groups.iter().map(|recorded| recorded.kill_recorded()).sum::<usize>()
            })
            .await
            {
                Ok(ended) => ended,
                Err(_) => {
                    tracing::warn!("ending a finished run's recorded process groups did not complete");
                    0
                }
            }
        }
        #[cfg(not(unix))]
        {
            drop(groups);
            0
        }
    }

    pub(super) fn termination_reason(&self) -> Option<String> {
        self.termination_tx.borrow().clone()
    }

    #[cfg(test)]
    pub(crate) fn new_for_test() -> Arc<Self> {
        Self::new()
    }

    #[cfg(test)]
    pub(crate) fn new_pending_for_test() -> Arc<Self> {
        Self::new_with_request_timeout(std::time::Duration::from_millis(20))
    }

    #[cfg(test)]
    pub(super) fn new_timeout_boundary_for_test(barrier: Arc<tokio::sync::Barrier>) -> Arc<Self> {
        let (termination_tx, _) = watch::channel(None);
        let (finalized_tx, _) = watch::channel(None);
        Arc::new(Self {
            recovery_only: false,
            termination_tx,
            finalized_tx,
            request_timeout: std::time::Duration::from_millis(20),
            worker_groups: parking_lot::Mutex::new(Vec::new()),
            timeout_barrier: Some(barrier),
        })
    }

    #[cfg(test)]
    pub(crate) async fn wait_for_termination_for_test(&self) -> String {
        self.termination_requested().await
    }

    #[cfg(test)]
    pub(crate) fn finalize_for_test(&self, finalization: ProcessFinalization) {
        self.finalize(finalization);
    }
}
