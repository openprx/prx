//! A manual Xin run ("run now") on a task of its own.
//!
//! A tool call `xin run` sits deep inside the calling turn (a delegate turn
//! calling it nests one agent turn in another), so its run gets a fresh task
//! and stack, as a delegate child does; the caller awaits the result. Tokio
//! task-locals do not cross `tokio::spawn`, so the ones the run reads are
//! captured here and installed again inside the task:
//!
//! - Xin's pinned config generation and manager (`CONFIG_GENERATION`,
//!   `CONFIG_MANAGER`), when the caller runs under a dispatcher;
//! - the caller's effective autonomy level, which caps the run's level
//!   (`scheduled_level`);
//! - the turn-cleanup owner: the run gets its own cleanup scope registered
//!   with the caller's tracker, so the caller's cleanup waits for it;
//! - the spawn lineage (`SPAWN_EXECUTION_CONTEXT`, seeded as a delegate seeds
//!   it: lineage and restrictions, never the caller's collectors or
//!   authority), the progress beat and the current work id;
//! - the installed channel approvals and the active memory view
//!   (`channel_approval::spawn`), and the tracing subscriber.
//!
//! Dropping the caller cancels the run through its cleanup scope.
use super::{CONFIG_GENERATION, CONFIG_MANAGER};
use std::future::Future;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tracing::instrument::WithSubscriber as _;

/// Cancels the run's cleanup scope when the awaiting caller is dropped.
struct CancelOnDrop(CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Run `run` on a task of its own with the caller's task-locals, and return
/// its result.
pub(super) async fn run_on_own_task<T>(run: impl Future<Output = T> + Send + 'static) -> anyhow::Result<T>
where
    T: Send + 'static,
{
    let cancel = CancellationToken::new();
    let parent_cleanup = crate::runtime::turn_cleanup::current_tracker();
    let cleanup = crate::runtime::turn_cleanup::CleanupScope::new(parent_cleanup.as_ref(), cancel.clone())?;
    let _cancel_on_drop = CancelOnDrop(cancel);
    let generation = CONFIG_GENERATION.try_with(Arc::clone).ok();
    let manager = CONFIG_MANAGER.try_with(Arc::clone).ok();
    let level = crate::tools::effective_autonomy::current();
    let spawn_metadata = crate::tools::sessions_spawn::SPAWN_EXECUTION_CONTEXT
        .try_with(|parent| {
            let mut metadata = crate::tools::sessions_spawn::SpawnExecutionContext::seed_turn_context(
                parent.run_id.clone(),
                parent.session_scope_key.clone(),
            )
            .with_channel_excluded_tools(parent.channel_excluded_tools.clone());
            metadata.task_input = parent.task_input.clone();
            metadata.spawn_depth = parent.spawn_depth;
            metadata.is_turn_root = parent.is_turn_root;
            metadata.owner_id = parent.owner_id.clone();
            metadata.topic_id = parent.topic_id.clone();
            metadata.source_message_event_id = parent.source_message_event_id.clone();
            metadata
        })
        .ok();
    let progress = crate::agent::idle::current_beat();
    let parent_work = crate::runtime::registry::current_work_id();

    // Each wrapper is boxed, so the task's frames move pointers, not the run.
    let run: std::pin::Pin<Box<dyn Future<Output = T> + Send>> = Box::pin(run);
    let run: std::pin::Pin<Box<dyn Future<Output = T> + Send>> = match level {
        Some(level) => Box::pin(crate::tools::effective_autonomy::scope(level, run)),
        None => run,
    };
    let run: std::pin::Pin<Box<dyn Future<Output = T> + Send>> = match generation {
        Some(generation) => Box::pin(CONFIG_GENERATION.scope(generation, run)),
        None => run,
    };
    let run: std::pin::Pin<Box<dyn Future<Output = T> + Send>> = match manager {
        Some(manager) => Box::pin(CONFIG_MANAGER.scope(manager, run)),
        None => run,
    };
    let run: std::pin::Pin<Box<dyn Future<Output = T> + Send>> = match spawn_metadata {
        Some(metadata) => Box::pin(crate::tools::sessions_spawn::SPAWN_EXECUTION_CONTEXT.scope(metadata, run)),
        None => run,
    };
    let run: std::pin::Pin<Box<dyn Future<Output = T> + Send>> =
        Box::pin(crate::agent::idle::scope_beat(progress, run));
    let run: std::pin::Pin<Box<dyn Future<Output = T> + Send>> = match parent_work {
        Some(id) => Box::pin(crate::runtime::registry::scope_current(id, run)),
        None => run,
    };
    let owned = Box::pin(async move { cleanup.run(async move { Ok(run.await) }).await });
    let task = crate::agent::channel_approval::spawn(owned.with_current_subscriber());
    match task.await {
        Ok(result) => result,
        Err(error) => Err(anyhow::anyhow!("xin run task ended abnormally: {error}")),
    }
}
