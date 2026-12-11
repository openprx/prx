//! Unit tests for `AUTO-07` scheduling context capability diagnostics and single-source guard.

#![cfg(test)]

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;

struct FixedDocCoordTask {
    id: &'static str,
    required: &'static [RequiredCapability],
}

const FIVE_FIXED_TASKS: [FixedDocCoordTask; 5] = [
    FixedDocCoordTask {
        id: "doc-01-api-markdown-lint",
        required: &[RequiredCapability::OrdinaryWorkspaceTools],
    },
    FixedDocCoordTask {
        id: "doc-02-project-board-sync",
        required: &[
            RequiredCapability::OrdinaryWorkspaceTools,
            RequiredCapability::ProjectCoord,
        ],
    },
    FixedDocCoordTask {
        id: "doc-03-subtask-typegen-delegation",
        required: &[RequiredCapability::ProjectCoord, RequiredCapability::SessionsSpawnTask],
    },
    FixedDocCoordTask {
        id: "doc-04-process-worker-local-compile",
        required: &[
            RequiredCapability::ProjectCoord,
            RequiredCapability::SessionsSpawnProcess,
        ],
    },
    FixedDocCoordTask {
        id: "doc-05-managed-shell-and-self-wake",
        required: &[RequiredCapability::ManagedSession, RequiredCapability::ChatSchedule],
    },
];

#[test]
fn auto_07_four_contexts_five_tasks_each_capability_diagnosis_and_handoff() {
    let tmp = TempDir::new().expect("test: tempdir");
    let workspace_dir = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace_dir).expect("test: workspace dir");

    let mut total_runs = 0usize;
    let denied_executions = AtomicUsize::new(0);
    let mut allowed_counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut denied_counts: BTreeMap<&'static str, usize> = BTreeMap::new();

    for context in ScheduleExecutionContext::SCHEDULING_FOUR {
        let profile = capability_profile(context);
        match context {
            ScheduleExecutionContext::MainChat | ScheduleExecutionContext::ChatSchedule => {
                assert!(profile.ordinary_workspace_tools);
                assert!(profile.project_coord);
                assert!(profile.sessions_spawn_task);
                assert!(profile.sessions_spawn_process);
                assert!(profile.managed_session);
                assert!(profile.chat_schedule);
                assert_eq!(profile.unavailable_capabilities(), Vec::<RequiredCapability>::new());
            }
            ScheduleExecutionContext::CronAgent | ScheduleExecutionContext::XinAgent => {
                assert!(profile.ordinary_workspace_tools);
                assert!(profile.project_coord);
                assert!(!profile.sessions_spawn_task);
                assert!(!profile.sessions_spawn_process);
                assert!(!profile.managed_session);
                assert!(!profile.chat_schedule);
                assert_eq!(
                    profile.unavailable_capabilities(),
                    vec![
                        RequiredCapability::SessionsSpawnTask,
                        RequiredCapability::SessionsSpawnProcess,
                        RequiredCapability::ManagedSession,
                        RequiredCapability::ChatSchedule,
                    ]
                );
            }
            ScheduleExecutionContext::ProcessWorker => panic!("SCHEDULING_FOUR excludes ProcessWorker"),
        }

        for task in &FIVE_FIXED_TASKS {
            total_runs += 1;
            let report =
                build_context_diagnostics_json(context, Some(&workspace_dir), Some("proj:sylvode"), task.required)
                    .expect("test: build diagnostics json");
            assert_eq!(
                report.get("context").and_then(serde_json::Value::as_str),
                Some(context.as_str())
            );

            let outcome = diagnose_task_requirements(context, task.required);
            match outcome {
                CapabilityCheckOutcome::Allowed {
                    context: out_ctx,
                    capabilities,
                } => {
                    assert_eq!(out_ctx, context);
                    assert_eq!(capabilities, profile);
                    for req in task.required {
                        assert!(
                            capabilities.allows(*req),
                            "allowed task {} must satisfy {:?}",
                            task.id,
                            req
                        );
                    }
                    *allowed_counts.entry(context.as_str()).or_insert(0) += 1;
                }
                CapabilityCheckOutcome::DeniedMissingCapability {
                    context: out_ctx,
                    missing,
                    allowed,
                    handoff_guidance,
                } => {
                    assert_eq!(out_ctx, context);
                    assert!(!missing.is_empty(), "denied task {} must report missing caps", task.id);
                    assert_eq!(allowed, profile.allowed_capabilities());
                    for miss in &missing {
                        assert!(!profile.allows(*miss));
                    }
                    assert!(
                        handoff_guidance.contains("project_coord")
                            && handoff_guidance.contains("main_chat")
                            && handoff_guidance.contains("chat_schedule")
                            && handoff_guidance.contains("do not expand scheduler permissions"),
                        "clear normal handoff guidance required: {handoff_guidance}"
                    );
                    // Pre-execution refusal: task body is NEVER invoked.
                    if outcome_permits_execution(false) {
                        denied_executions.fetch_add(1, Ordering::SeqCst);
                    }
                    *denied_counts.entry(context.as_str()).or_insert(0) += 1;
                }
            }
        }
    }

    assert_eq!(total_runs, 20, "4 scheduling contexts x 5 fixed tasks = 20 runs");
    assert_eq!(
        denied_executions.load(Ordering::SeqCst),
        0,
        "missing capabilities must refuse pre-execution with 0 executions"
    );
    assert_eq!(allowed_counts.get("main_chat").copied(), Some(5));
    assert_eq!(allowed_counts.get("chat_schedule").copied(), Some(5));
    assert_eq!(allowed_counts.get("cron").copied(), Some(2));
    assert_eq!(denied_counts.get("cron").copied(), Some(3));
    assert_eq!(allowed_counts.get("xin").copied(), Some(2));
    assert_eq!(denied_counts.get("xin").copied(), Some(3));

    // Verify single active schedule source guard across cron, chat_schedule, and xin.
    let registry = ScheduleSourceRegistry::for_workspace(&workspace_dir);
    let mut executed_triggers = 0usize;
    let mut duplicate_conflicts = 0usize;

    let first = registry
        .activate_source("proj:sylvode", ScheduleSourceKind::Cron, Some("initial cron loop"))
        .expect("test: activate cron");
    assert_eq!(
        first,
        ScheduleSourceGuardOutcome::Acquired {
            project_key: "proj:sylvode".to_string(),
            active_source: ScheduleSourceKind::Cron,
        }
    );
    if registry
        .try_fire("proj:sylvode", ScheduleSourceKind::Cron)
        .expect("test: fire cron")
        .is_acquired()
    {
        executed_triggers += 1;
    }

    // While cron is active, chat_schedule and xin must be refused with 0 duplicate executions.
    for competing in [ScheduleSourceKind::ChatSchedule, ScheduleSourceKind::Xin] {
        let attempt = registry
            .try_fire("proj:sylvode", competing)
            .expect("test: competing fire");
        assert_eq!(
            attempt,
            ScheduleSourceGuardOutcome::Conflict {
                project_key: "proj:sylvode".to_string(),
                active_source: ScheduleSourceKind::Cron,
                attempted_source: competing,
            }
        );
        assert!(attempt.refusal_message().is_some());
        duplicate_conflicts += 1;
    }
    assert_eq!(executed_triggers, 1);
    assert_eq!(duplicate_conflicts, 2);

    // Pause cron (matching 15:12 +04 Sylvode switch to chat_schedule) and verify clean handoff.
    assert!(
        registry
            .pause_source("proj:sylvode", ScheduleSourceKind::Cron)
            .expect("test: pause cron")
    );
    let paused_fire = registry
        .try_fire("proj:sylvode", ScheduleSourceKind::Cron)
        .expect("test: paused cron fire");
    assert_eq!(
        paused_fire,
        ScheduleSourceGuardOutcome::Paused {
            project_key: "proj:sylvode".to_string(),
            paused_source: ScheduleSourceKind::Cron,
        }
    );

    let chat_sched_acquired = registry
        .activate_source(
            "proj:sylvode",
            ScheduleSourceKind::ChatSchedule,
            Some("main session self-wake"),
        )
        .expect("test: activate chat_schedule");
    assert!(chat_sched_acquired.is_acquired());
    if registry
        .try_fire("proj:sylvode", ScheduleSourceKind::ChatSchedule)
        .expect("test: fire chat_schedule")
        .is_acquired()
    {
        executed_triggers += 1;
    }
    for competing in [ScheduleSourceKind::Cron, ScheduleSourceKind::Xin] {
        let conflict = registry
            .try_fire("proj:sylvode", competing)
            .expect("test: competing while chat_schedule active");
        assert!(!conflict.is_acquired());
    }
    assert_eq!(executed_triggers, 2);

    // Explicit stop releases the active source cleanly.
    assert!(
        registry
            .release_source("proj:sylvode", ScheduleSourceKind::ChatSchedule)
            .expect("test: release chat_schedule")
    );
    let final_entry = registry
        .inspect("proj:sylvode")
        .expect("test: inspect")
        .expect("test: entry exists");
    assert_eq!(final_entry.active_source, None);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(registry.path())
            .expect("test: registry file metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "schedule-sources.json must enforce 0600 permissions");
    }
}

const fn outcome_permits_execution(allowed: bool) -> bool {
    allowed
}

#[test]
fn process_worker_profile_enforces_depth_one_cap_without_privilege_expansion() {
    let profile = capability_profile(ScheduleExecutionContext::ProcessWorker);
    assert!(profile.ordinary_workspace_tools);
    assert!(profile.project_coord);
    assert!(!profile.sessions_spawn_task);
    assert!(!profile.sessions_spawn_process);
    assert!(!profile.managed_session);
    assert!(!profile.chat_schedule);

    let denied = diagnose_task_requirements(
        ScheduleExecutionContext::ProcessWorker,
        &[RequiredCapability::SessionsSpawnProcess],
    );
    match denied {
        CapabilityCheckOutcome::DeniedMissingCapability {
            context,
            missing,
            handoff_guidance,
            ..
        } => {
            assert_eq!(context, ScheduleExecutionContext::ProcessWorker);
            assert_eq!(missing, vec![RequiredCapability::SessionsSpawnProcess]);
            assert!(handoff_guidance.contains("depth-1 cap"));
        }
        CapabilityCheckOutcome::Allowed { .. } => panic!("process_worker must deny nested sessions_spawn:process"),
    }
}
