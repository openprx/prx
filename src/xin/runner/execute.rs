//! The execution backends of a Xin run: built-in handler, agent turn, shell.
use super::{CONFIG_GENERATION, CONFIG_MANAGER, XinRuntimeAuthority};
use crate::config::Config;
use crate::runtime::shell_process::{ShellProcessAdapter, ShellProcessError, ShellProcessRequest};
use crate::security::SecurityPolicy;
use crate::xin::builtin::BuiltinRegistry;
use crate::xin::run_envelope::{scheduled_origin, xin_task_runtime_envelope};
use crate::xin::store;
use crate::xin::types::{XinGoal, XinStep, XinTask};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(super) async fn run_internal(config: &Config, registry: &BuiltinRegistry, task: &XinTask) -> (bool, String) {
    match registry.execute(&task.payload, config.clone()).await {
        Ok(output) => (true, output),
        Err(e) => (false, format!("internal handler error: {e}")),
    }
}

/// Run an agent turn for `task`, or for the goal step `step` bridged into it.
///
/// The model follows the child sessions' order: a step's own requested model
/// (with its provider, else its goal's default provider); else the named
/// agent that created the work runs on its own model; else the model of the
/// turn that created it (a plain task's recorded `origin_model`, a step's goal
/// defaults); else the configured default model.
pub(super) async fn run_agent(
    config: &Config,
    security: &SecurityPolicy,
    task: &XinTask,
    step: Option<(&XinStep, &XinGoal)>,
    authority: XinRuntimeAuthority,
) -> (bool, String) {
    let named_creator = crate::xin::store::task_creator(config, &task.id)
        .is_ok_and(|(_, creator)| creator.agent.as_deref().is_some_and(|agent| agent.starts_with("n:")));
    if !security.can_act() && !named_creator {
        return (false, "blocked by security policy: autonomy is read-only".into());
    }
    let level = match task_run_level(config, task) {
        Ok(level) => level,
        Err(output) => return (false, output),
    };
    if let Some(refusal) = crate::security::agent_level::scheduled_agent_refusal(
        level,
        task.origin.is_local_operator(),
        config.autonomy.level,
    ) {
        return (false, format!("blocked by security policy: {refusal}"));
    }

    let prompt = task.payload.clone();
    // The model is resolved once, by the agent entry
    // (`agent_provider_selection`): a model that cannot chat fails the task
    // there, before any provider exists, and nothing is sent.
    // `None` lets the agent entry pick the named agent's model, else the
    // configured default (`resolve_agent_model_choice`).
    let explicit = step.and_then(|(step, goal)| {
        step.model.clone().map(|model| {
            (
                step.provider.clone().or_else(|| goal.default_provider.clone()),
                Some(model),
            )
        })
    });
    let (provider_override, model_override) = match explicit {
        Some(explicit) => explicit,
        None if named_creator => (None, None),
        None => step.map_or_else(
            || (task.origin_provider.clone(), task.origin_model.clone()),
            |(_, goal)| (goal.default_provider.clone(), goal.default_model.clone()),
        ),
    };

    // Background xin run: no cooperative shutdown signal of its own; the run
    // is dropped when its lease is lost or its dispatcher stops.
    let runtime_envelope = xin_task_runtime_envelope(config, task, authority, step.map(|(s, _)| s.goal_id.as_str()));
    // CRON-ORIGIN: the run's tool calls act as whoever created the task (or
    // goal). Only a task the local operator created keeps the local-operator CLI
    // context.
    let scheduled_tool_scope = task
        .origin
        .scheduled_tool_scope(runtime_envelope.clone(), config, level);
    // An agent task can run from a tool call deep inside another turn (a
    // delegate calling `xin run`): build the whole turn in a helper frame and
    // keep only its box in this one.
    let run = boxed_agent_run(move || {
        scheduled_origin(config, task, step).scope(crate::agent::run_with_runtime_envelope(
            match (
                CONFIG_GENERATION.try_with(Arc::clone),
                CONFIG_MANAGER.try_with(Arc::clone),
            ) {
                (Ok(generation), Ok(manager)) => {
                    crate::runtime::bootstrap::AgentRuntimeConfig::Pinned { generation, manager }
                }
                _ => config.clone().into(),
            },
            prompt,
            provider_override,
            model_override,
            config.default_temperature,
            crate::runtime::shutdown::never_cancelled_shutdown(),
            Some(runtime_envelope),
            scheduled_tool_scope,
        ))
    });
    match run.await {
        Ok(response) => (
            true,
            if response.trim().is_empty() {
                "agent task executed".into()
            } else {
                response
            },
        ),
        Err(e) if e.is::<crate::runtime::agent_admission::AdmissionError>() => (false, e.to_string()),
        Err(e) => (false, format!("agent task failed: {e}")),
    }
}

/// Box `make()`'s future in this helper's frame, so a caller's frame holds
/// only the pointer while the run is polled.
#[inline(never)]
fn boxed_agent_run<'a, F>(
    make: impl FnOnce() -> F,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = F::Output> + Send + 'a>>
where
    F: std::future::Future + Send + 'a,
{
    Box::pin(make())
}

#[cfg(test)]
pub(super) async fn run_shell(config: &Config, task: &XinTask) -> (bool, String) {
    run_shell_with_cancellation(config, task, None).await
}

pub(super) async fn run_shell_with_cancellation(
    config: &Config,
    task: &XinTask,
    cancellation: Option<CancellationToken>,
) -> (bool, String) {
    let process = match ShellProcessAdapter::from_config_filtered(config) {
        Ok(process) => process,
        Err(error) => return (false, format!("runtime error: {error}")),
    };
    let level = match task_run_level(config, task) {
        Ok(level) => level,
        Err(output) => return (false, output),
    };
    crate::tools::effective_autonomy::scope(level, run_shell_with_adapter(config, task, cancellation, &process)).await
}

/// The level a run of `task` (or of a goal step) runs at
/// (`security::agent_level`), or the refusal recorded on the run. An
/// unreadable creator reads as empty, so the run uses Main's level.
fn task_run_level(config: &Config, task: &XinTask) -> Result<crate::security::AutonomyLevel, String> {
    // Operator work is decided by the operator-class `created_via` (and the
    // built-in system tasks), never by the origin's channel or sender.
    let (created_via, creator) = store::task_creator(config, &task.id).unwrap_or_else(|error| {
        tracing::warn!(target: "xin", task_id = %task.id, "xin task creator unreadable; the run uses Main's level: {error}");
        Default::default()
    });
    let operator =
        task.kind == crate::xin::types::TaskKind::System || created_via == crate::cron::JobCreator::OperatorCli;
    crate::security::agent_level::scheduled_level(
        operator,
        &creator,
        config,
        crate::tools::effective_autonomy::current(),
    )
    .map_err(|error| format!("blocked by security policy: {error}"))
}

/// Sysexits temporary failure exit code (`EX_TEMPFAIL` / `QA_BUSY`), classified as `not_executed`
/// rather than a functional test pass or real test failure (`AUTO-04`).
const SHELL_EXIT_TEMPFAIL: i32 = 75;

pub(super) async fn run_shell_with_adapter(
    config: &Config,
    task: &XinTask,
    cancellation: Option<CancellationToken>,
    process: &ShellProcessAdapter,
) -> (bool, String) {
    match process
        .execute(ShellProcessRequest {
            command: &task.payload,
            workspace_dir: &config.workspace_dir,
            timeout: None,
            cancellation,
        })
        .await
    {
        Ok(output) => {
            let code_opt = output.status.code();
            let meta_prefix = match code_opt {
                Some(SHELL_EXIT_TEMPFAIL) => {
                    format!("status={}\nexit_code=75\nclassification=not_executed", output.status)
                }
                Some(code) => format!("status={}\nexit_code={code}", output.status),
                None => format!("status={}", output.status),
            };
            let combined = format!(
                "{meta_prefix}\nstdout:\n{}\nstderr:\n{}",
                output.stdout.trim(),
                output.stderr.trim()
            );
            (output.status.success(), combined)
        }
        Err(ShellProcessError::Timeout(timeout)) => (false, format!("task timed out after {timeout:?}")),
        Err(ShellProcessError::Cancelled) => (false, "task cancelled after lease loss".into()),
        Err(error) => (false, format!("spawn error: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::{boxed_agent_run, run_shell};
    use crate::config::Config;
    use crate::xin::store::coord::blockers::TaskOutcomeClassification;
    use crate::xin::store::{self, BlockerClass, classify_task_outcome};
    use crate::xin::types::{ExecutionMode, NewXinTask, TaskKind, TaskPriority};
    use tempfile::TempDir;

    #[tokio::test]
    async fn a_boxed_agent_run_leaves_a_pointer_in_the_caller_frame() {
        let payload = [3_u8; 64 * 1024];
        let run = boxed_agent_run(|| async move {
            tokio::task::yield_now().await;
            payload.iter().map(|byte| usize::from(*byte)).sum::<usize>()
        });
        assert!(std::mem::size_of_val(&run) <= 2 * std::mem::size_of::<usize>());
        assert_eq!(run.await, 3 * 64 * 1024);
    }

    #[tokio::test]
    async fn shell_exit_75_preserves_tempfail_not_executed_classification() {
        let tmp = TempDir::new().expect("tempdir");
        let mut cfg = Config::default();
        cfg.workspace_dir = tmp.path().to_path_buf();
        cfg.config_path = tmp.path().join("config.toml");
        cfg.autonomy.level = crate::security::AutonomyLevel::Full;
        let task = store::add_task(
            &cfg,
            &NewXinTask {
                owner_id: None,
                topic_id: None,
                parent_task_id: None,
                source_message_event_id: None,
                name: "qa_busy_probe".into(),
                description: None,
                kind: TaskKind::User,
                priority: TaskPriority::Normal,
                execution_mode: ExecutionMode::Shell,
                payload: "exit 75".into(),
                recurring: false,
                interval_secs: 0,
                approval_grant_json: None,
            },
        )
        .expect("add_task");
        let (success, output) = run_shell(&cfg, &task).await;
        assert!(!success, "exit 75 must not be counted as a test pass");
        assert!(output.contains("exit_code=75"), "unexpected output: {output}");
        assert!(
            output.contains("classification=not_executed"),
            "unexpected output: {output}"
        );
        assert_eq!(
            classify_task_outcome(None, None, &output),
            TaskOutcomeClassification::Blocked(BlockerClass::NotExecuted)
        );
    }
}
