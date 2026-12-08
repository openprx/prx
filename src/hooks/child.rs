//! `child_started`, `child_finished` and `child_failed`: what the parent
//! session's owner is told about a child run (a delegate or a task-mode
//! `sessions_spawn` run). They are emitted under the parent turn's identity,
//! so a script ties the child to the turn that launched it.

use super::event::HookEvent;
use super::identity::notify;

/// Characters of a failure text the failed event carries.
const ERROR_EXCERPT_CHARS: usize = 200;

/// One child run the parent turn launched.
pub struct ChildRun {
    session: String,
    run: Option<String>,
    agent: Option<String>,
    mode: &'static str,
    started: std::time::Instant,
}

impl ChildRun {
    /// Queue `child_started` for the child `session` (and `run`) opened in
    /// `mode` (`delegate` or `sessions_spawn`) for `agent`.
    #[must_use]
    pub fn started(
        session: &str,
        run: Option<&str>,
        mode: &'static str,
        agent: Option<&str>,
        brief_chars: usize,
    ) -> Self {
        notify(
            HookEvent::ChildStarted,
            serde_json::json!({
                "child_session": session,
                "child_run": run,
                "mode": mode,
                "agent": agent,
                "brief_chars": brief_chars,
            }),
        );
        let child = Self {
            session: session.to_string(),
            run: run.map(str::to_string),
            agent: agent.map(str::to_string),
            mode,
            started: std::time::Instant::now(),
        };
        child.publish_awareness(crate::observability::awareness::WorkerLifecycleStatus::Running, None);
        child
    }

    fn duration_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn publish_awareness(
        &self,
        status: crate::observability::awareness::WorkerLifecycleStatus,
        detail: Option<String>,
    ) {
        use crate::observability::awareness::{
            AwarenessEntityScope, AwarenessHub, AwarenessPublishInput, ErasureTag, RedactedOperationalState,
            WorkerStateSnapshot,
        };
        use std::sync::Arc;

        let target_key = self.run.as_deref().unwrap_or(&self.session);
        if target_key.is_empty() {
            return;
        }
        let session_arc: Arc<str> = Arc::from(self.session.as_str());
        let mut scope = AwarenessEntityScope::system_global(None)
            .with_session(Arc::clone(&session_arc))
            .with_erasure_tag(ErasureTag::Session(session_arc));
        if let Some(run_id) = self.run.as_deref() {
            scope = scope.with_erasure_tag(ErasureTag::Run(Arc::from(run_id)));
        }
        if let Some(agent_id) = self.agent.as_deref() {
            let agent_arc: Arc<str> = Arc::from(agent_id);
            scope = scope
                .with_agent(Arc::clone(&agent_arc))
                .with_erasure_tag(ErasureTag::Agent(agent_arc));
        }
        let snap = WorkerStateSnapshot {
            work_kind: Arc::from(self.mode),
            status,
            run_id: self.run.as_deref().map(Arc::from),
            parent_run_id: None,
            agent_id: self.agent.as_deref().map(Arc::from),
            origin: Arc::from("model"),
            elapsed_ms: self.duration_ms(),
            detail,
        };
        let mut input = AwarenessPublishInput::new(
            "hooks_child",
            format!("work:child:{target_key}"),
            scope,
            RedactedOperationalState::Worker(snap),
        )
        .without_coalesce();
        if let Some(run_id) = self.run.as_deref() {
            input = input.with_correlation_id(run_id.to_owned());
        }
        AwarenessHub::global().publish(input);
    }

    /// Queue `child_finished`: the child committed a result of `result_chars`
    /// characters.
    pub fn finished(&self, result_chars: usize) {
        if let Some(run_id) = self.run.as_deref() {
            crate::runtime::registry::mark_run_terminal_status(
                run_id,
                crate::observability::awareness::WorkerLifecycleStatus::Completed,
            );
        }
        self.publish_awareness(crate::observability::awareness::WorkerLifecycleStatus::Completed, None);
        notify(
            HookEvent::ChildFinished,
            serde_json::json!({
                "child_session": self.session,
                "child_run": self.run,
                "mode": self.mode,
                "status": "completed",
                "duration_ms": self.duration_ms(),
                "result_chars": result_chars,
            }),
        );
    }

    /// Queue `child_failed`: the child failed, or was cancelled when
    /// `cancelled`. `error` is masked and cut before it is carried.
    pub fn failed(&self, cancelled: bool, error: &str) {
        let masked = crate::security::redaction::redact_secrets(error);
        let excerpt: String = masked.chars().take(ERROR_EXCERPT_CHARS).collect();
        let status = if cancelled {
            crate::observability::awareness::WorkerLifecycleStatus::Cancelled
        } else {
            crate::observability::awareness::WorkerLifecycleStatus::Failed
        };
        if let Some(run_id) = self.run.as_deref() {
            crate::runtime::registry::mark_run_terminal_status(run_id, status);
        }
        self.publish_awareness(status, Some(excerpt.clone()));
        notify(
            HookEvent::ChildFailed,
            serde_json::json!({
                "child_session": self.session,
                "child_run": self.run,
                "mode": self.mode,
                "status": if cancelled { "cancelled" } else { "failed" },
                "duration_ms": self.duration_ms(),
                "error": excerpt,
            }),
        );
    }
}
