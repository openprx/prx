//! Cron subsystem facade, CLI command handlers, trusted-scope lineage extraction, and delay parsing.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use crate::config::Config;
use anyhow::{Result, bail};

pub(crate) mod agent_jobs;
pub mod chat_host;
pub(crate) mod delivery_log;
#[cfg(test)] // origin-test-helpers
pub(crate) mod origin_test_support;
mod postgres; // pg-backend
mod schedule; // expr-schedule
mod store; // job-persistence
mod types; // domain-types

pub mod scheduler;

pub use self::chat_host::CronChatHost;
#[cfg(feature = "wasm-plugins")]
pub use self::schedule::normalize_expression;
pub use self::schedule::{next_run_for_schedule, schedule_cron_expression, validate_schedule};
#[cfg(test)] // test-only-add-job
pub use self::store::add_job;
pub use self::store::{
    abandon_job_claim, add_agent_job, add_agent_job_with_lineage, add_shell_job, add_shell_job_with_approval_grant,
    add_shell_job_with_lineage_and_approval_grant, add_shell_job_with_lineage_approval_and_delete,
    claim_job_if_current, claim_job_if_current_for_manual_run, claim_terminal_job_for_manual_rerun, due_jobs,
    finish_claimed_run, get_job, job_claim_is_current, job_creator, job_revision, list_job_events, list_jobs,
    list_runs, mark_job_operator, record_claim_lost, record_delivery_withheld, record_terminal_manual_run, remove_job,
    renew_job_claim, store_keeps_only_note_deliver, unmarked_shell_jobs, update_job,
};
pub(crate) use self::store::{finish_claimed_run_preserving_schedule, mark_run_finalizing};
pub use self::types::{
    CronClaim, CronJob, CronJobEvent, CronJobLineage, CronJobPatch, CronJobTerminalState, CronRun, DeliveryConfig,
    DeliveryPrincipal, JobCreator, JobOrigin, JobType, Schedule, ScheduledContext, ScheduledDeliver, SessionTarget,
};

/// Execute a `prx cron` CLI subcommand against the configured cron store.
#[cfg_attr(all(), allow(clippy::needless_pass_by_value))]
pub fn handle_command(cli_cmd: crate::CronCommands, cfg: &'_ Config) -> Result<()> {
    use crate::CronCommands as Cmd;
    match cli_cmd {
        Cmd::List => render_job_list(cfg),
        Cmd::Add {
            expression: cron_expr,
            tz: zone_opt,
            command: payload,
            agent: is_agent,
        } => handle_cli_add(cfg, cron_expr, zone_opt, &payload, is_agent),
        Cmd::AddAt {
            at: rfc3339_at,
            command: shell_cmd,
        } => {
            let parsed_at = chrono::DateTime::parse_from_rfc3339(&rfc3339_at)
                .map_err(|parse_err| anyhow::anyhow!("Invalid RFC3339 timestamp for --at: {parse_err}"))?
                .with_timezone(&chrono::Utc);
            let target_sched = Schedule::At { at: parsed_at };
            let created = add_shell_job_with_lineage_and_approval_grant(
                cfg,
                Option::None,
                target_sched,
                &shell_cmd,
                Option::None,
                cli_lineage(),
            )?;
            print_created_job_summary(
                "Added one-shot cron job",
                &created.id,
                &[("At  ", created.next_run.to_rfc3339()), ("Cmd ", created.command)],
            );
            print_no_scheduler_note();
            Ok(())
        }
        Cmd::AddEvery {
            every_ms: interval_ms,
            command: shell_cmd,
        } => {
            let interval_sched = Schedule::Every { every_ms: interval_ms };
            let created = add_shell_job_with_lineage_and_approval_grant(
                cfg,
                Option::None,
                interval_sched,
                &shell_cmd,
                Option::None,
                cli_lineage(),
            )?;
            print_created_job_summary(
                "Added interval cron job",
                &created.id,
                &[
                    ("Every(ms)", interval_ms.to_string()),
                    ("Next     ", created.next_run.to_rfc3339()),
                    ("Cmd      ", created.command),
                ],
            );
            print_no_scheduler_note();
            Ok(())
        }
        Cmd::Once {
            delay: delay_spec,
            command: shell_cmd,
        } => {
            let created =
                add_once_with_lineage_and_approval_grant(cfg, &delay_spec, &shell_cmd, Option::None, cli_lineage())?;
            print_created_job_summary(
                "Added one-shot cron job",
                &created.id,
                &[("At  ", created.next_run.to_rfc3339()), ("Cmd ", created.command)],
            );
            print_no_scheduler_note();
            Ok(())
        }
        Cmd::Update {
            id: job_id,
            expression: expr_opt,
            tz: zone_opt,
            command: cmd_opt,
            name: label_opt,
        } => handle_cli_update(cfg, &job_id, expr_opt, zone_opt, cmd_opt, label_opt),
        Cmd::Remove { id: job_id } => {
            remove_job(cfg, &job_id)?;
            println!("\u{2705} Removed cron job {job_id}");
            Ok(())
        }
        Cmd::MarkOperator { id: job_id } => {
            // Reachable exclusively from the local operator CLI (CRON-ORIGIN).
            let existing = get_job(cfg, &job_id)?;
            mark_job_operator(cfg, &job_id)?;
            println!(
                "\u{2705} Marked cron job {job_id} as the operator's own: its runs now run as operator work at Main's autonomy level (a named agent's own level when a named agent created the job), capped by the caller's level if lower"
            );
            println!("  Command: {}", existing.command);
            Ok(())
        }
        Cmd::Pause { id: job_id } => {
            let _paused = pause_job(cfg, &job_id)?;
            println!("\u{23f8}\u{fe0f}  Paused cron job {job_id}");
            Ok(())
        }
        Cmd::Resume { id: job_id } => {
            let _resumed = resume_job(cfg, &job_id)?;
            println!("\u{25b6}\u{fe0f}  Resumed cron job {job_id}");
            Ok(())
        }
    }
}

fn render_job_list(cfg: &'_ Config) -> Result<()> {
    let entries = list_jobs(cfg)?;
    if entries.is_empty() {
        println!(
            "No scheduled jobs configured.\n\nExample:\n  prx cron add '0 9 * * *' 'prx chat --message \"Daily summary\"'"
        );
    } else {
        println!("Scheduled cron jobs ({} total):", entries.len());
        for entry in entries {
            let last_ts = entry
                .last_run
                .map_or_else(|| String::from("never"), |ts| ts.to_rfc3339());
            let status_label = entry.last_status.as_deref().unwrap_or("n/a");
            let terminal_label = entry.terminal_state.map_or("none", CronJobTerminalState::as_str);
            let lease_desc = entry.claim.as_ref().map_or_else(
                || String::from("unclaimed"),
                |lease| {
                    format!(
                        "owner={} attempt={} expires={}",
                        lease.worker_id,
                        lease.attempt_id,
                        lease.expires_at.to_rfc3339()
                    )
                },
            );
            let next_ts = entry.next_run.to_rfc3339();
            let summary_row = format!(
                "- {id} | {sched:?} | next={next_ts} | last={last_ts} ({status_label}) | terminal={terminal_label} | claim={lease_desc}",
                id = entry.id,
                sched = entry.schedule,
            );
            println!("{summary_row}");
            if !entry.command.is_empty() {
                println!("    shell : {}", entry.command);
            }
            if let Some(agent_prompt) = entry.prompt.as_deref() {
                println!("    prompt: {agent_prompt}");
            }
        }
    }
    Ok(())
}

fn handle_cli_add(
    cfg: &'_ Config,
    cron_expr: String,
    zone_opt: Option<String>,
    payload: &'_ str,
    is_agent: bool,
) -> Result<()> {
    let cron_sched = Schedule::Cron {
        expr: cron_expr,
        tz: zone_opt,
    };
    if is_agent {
        anyhow::ensure!(!payload.trim().is_empty(), "Missing prompt for agent job");
        let created = add_agent_job_with_lineage(
            cfg,
            Option::None,
            cron_sched,
            payload,
            SessionTarget::Isolated,
            Option::None,
            Option::None,
            false,
            cli_lineage(),
        )?;
        print_created_job_summary(
            "Added agent cron job",
            &created.id,
            &[
                ("Expr  ", created.expression),
                ("Next  ", created.next_run.to_rfc3339()),
                ("Prompt", String::from(payload)),
            ],
        );
        print_no_scheduler_note();
        return Ok(());
    }

    let created = add_shell_job_with_lineage_and_approval_grant(
        cfg,
        Option::None,
        cron_sched,
        payload,
        Option::None,
        cli_lineage(),
    )?;
    print_created_job_summary(
        "Added cron job",
        &created.id,
        &[
            ("Expr", created.expression),
            ("Next", created.next_run.to_rfc3339()),
            ("Cmd ", created.command),
        ],
    );
    print_no_scheduler_note();
    Ok(())
}

fn handle_cli_update(
    cfg: &'_ Config,
    job_id: &'_ str,
    expr_opt: Option<String>,
    zone_opt: Option<String>,
    cmd_opt: Option<String>,
    label_opt: Option<String>,
) -> Result<()> {
    if expr_opt.is_none() && zone_opt.is_none() && cmd_opt.is_none() && label_opt.is_none() {
        bail!("At least one of --expression, --tz, --command, or --name is required");
    }

    let merged_schedule = if expr_opt.is_some() || zone_opt.is_some() {
        let current = get_job(cfg, job_id)?;
        let Schedule::Cron {
            expr: prev_expr,
            tz: prev_zone,
        } = current.schedule
        else {
            bail!("--expression and --tz only apply to cron-expression schedules");
        };
        let next_cron = Schedule::Cron {
            expr: expr_opt.unwrap_or(prev_expr),
            tz: zone_opt.or(prev_zone),
        };
        Some(next_cron)
    } else {
        Option::None
    };

    let mut mutation = CronJobPatch::default();
    mutation.schedule = merged_schedule;
    mutation.command = cmd_opt;
    mutation.name = label_opt;
    mutation.created_via = Some(JobCreator::OperatorCli);

    let updated = update_job(cfg, job_id, mutation)?;
    print_created_job_summary(
        "Updated cron job",
        &updated.id,
        &[
            ("Expr", updated.expression),
            ("Next", updated.next_run.to_rfc3339()),
            ("Cmd ", updated.command),
        ],
    );
    Ok(())
}

fn print_created_job_summary(heading: &'_ str, job_id: &'_ str, details: &'_ [(&'_ str, String)]) {
    println!("\u{2705} {heading} {job_id}");
    for (field_label, field_val) in details {
        println!("  {field_label}: {field_val}");
    }
}

/// Lineage stamped on jobs authored through the local `prx cron` CLI.
fn cli_lineage() -> CronJobLineage {
    let mut stamp = CronJobLineage::default();
    stamp.origin = JobOrigin::LocalOperator;
    stamp.created_via = JobCreator::OperatorCli;
    stamp
}

/// Schedule a one-shot shell job firing after `delay_spec` relative to `Utc::now()`.
pub fn add_once(cfg: &'_ Config, delay_spec: &'_ str, shell_cmd: &'_ str) -> Result<CronJob> {
    let offset = parse_delay(delay_spec)?;
    let target_instant = chrono::Utc::now() + offset;
    add_once_at(cfg, target_instant, shell_cmd)
}

/// Schedule a one-shot shell job with an optional serialized approval grant.
pub fn add_once_with_approval_grant(
    cfg: &'_ Config,
    delay_spec: &'_ str,
    shell_cmd: &'_ str,
    grant_json: Option<String>,
) -> Result<CronJob> {
    let offset = parse_delay(delay_spec)?;
    let target_instant = chrono::Utc::now() + offset;
    add_once_at_with_approval_grant(cfg, target_instant, shell_cmd, grant_json)
}

/// Schedule a one-shot shell job carrying explicit lineage and an optional approval grant.
pub fn add_once_with_lineage_and_approval_grant(
    cfg: &'_ Config,
    delay_spec: &'_ str,
    shell_cmd: &'_ str,
    grant_json: Option<String>,
    job_lineage: CronJobLineage,
) -> Result<CronJob> {
    let offset = parse_delay(delay_spec)?;
    let target_instant = chrono::Utc::now() + offset;
    add_once_at_with_lineage_and_approval_grant(cfg, target_instant, shell_cmd, grant_json, job_lineage)
}

/// Schedule a one-shot shell job firing at a fixed UTC instant.
pub fn add_once_at(
    cfg: &'_ Config,
    target_instant: chrono::DateTime<chrono::Utc>,
    shell_cmd: &'_ str,
) -> Result<CronJob> {
    add_once_at_with_approval_grant(cfg, target_instant, shell_cmd, Option::None)
}

/// Schedule a one-shot shell job at `target_instant` with an optional approval grant.
pub fn add_once_at_with_approval_grant(
    cfg: &'_ Config,
    target_instant: chrono::DateTime<chrono::Utc>,
    shell_cmd: &'_ str,
    grant_json: Option<String>,
) -> Result<CronJob> {
    add_once_at_with_lineage_and_approval_grant(cfg, target_instant, shell_cmd, grant_json, CronJobLineage::default())
}

/// Schedule a CLI/API one-shot shell job at `target_instant` (`delete_after_run = true`).
pub fn add_once_at_with_lineage_and_approval_grant(
    cfg: &'_ Config,
    target_instant: chrono::DateTime<chrono::Utc>,
    shell_cmd: &'_ str,
    grant_json: Option<String>,
    job_lineage: CronJobLineage,
) -> Result<CronJob> {
    let target_sched = Schedule::At { at: target_instant };
    add_shell_job_with_lineage_approval_and_delete(
        cfg,
        Option::None,
        target_sched,
        shell_cmd,
        grant_json,
        true,
        job_lineage,
    )
}

/// Disable future scheduled firings of job `job_id`.
pub fn pause_job(cfg: &'_ Config, job_id: &'_ str) -> Result<CronJob> {
    let mut patch = CronJobPatch::default();
    patch.enabled = Some(false);
    update_job(cfg, job_id, patch)
}

/// Re-enable future scheduled firings of job `job_id`.
pub fn resume_job(cfg: &'_ Config, job_id: &'_ str) -> Result<CronJob> {
    let mut patch = CronJobPatch::default();
    patch.enabled = Some(true);
    update_job(cfg, job_id, patch)
}

/// Extract the outbound [`DeliveryPrincipal`] vouched for by runtime-trusted tool arguments.
#[must_use]
pub fn delivery_principal_from_trusted_scope(args: &'_ serde_json::Value) -> DeliveryPrincipal {
    trusted_scope(args).map_or_else(DeliveryPrincipal::default, |scope| {
        let extract = |key: &str| {
            scope
                .get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        };
        DeliveryPrincipal::new(extract("sender"), extract("channel"), extract("chat_type"))
    })
}

/// Return `_prx_scope` only when `_prx_scope_vouched == true`.
fn trusted_scope(args: &'_ serde_json::Value) -> Option<&'_ serde_json::Map<String, serde_json::Value>> {
    let vouched = args
        .get("_prx_scope_vouched")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if !vouched {
        return Option::None;
    }
    args.get("_prx_scope").and_then(serde_json::Value::as_object)
}

/// Build [`CronJobLineage`] from runtime-vouched `_prx_scope` metadata on a tool call.
pub fn lineage_from_trusted_scope(cfg: &'_ Config, args: &'_ serde_json::Value) -> CronJobLineage {
    let Some(scope) = trusted_scope(args) else {
        return CronJobLineage::default();
    };
    let read_trimmed = |key: &str| {
        scope
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
    };
    let channel = read_trimmed("channel");
    let sender = read_trimmed("sender");
    let chat_id = read_trimmed("chat_id").unwrap_or("cron");
    let explicit_owner = read_trimmed("owner_id").map(str::to_string);
    let resolved_owner = explicit_owner.or_else(|| match (channel, sender) {
        (Some(ch), Some(snd)) => Some(
            crate::memory::principal::OwnerPrincipal::new(
                cfg.workspace_id().into_owned(),
                ch,
                snd,
                chat_id,
                vec![crate::memory::principal::Role::Anonymous],
            )
            .owner_id,
        ),
        _ => Option::None,
    });

    let origin = JobOrigin::from_trusted_args(args, resolved_owner.as_deref());
    let mut built = CronJobLineage::default();
    built.owner_id = resolved_owner;
    built.origin = origin;
    built.created_via = JobCreator::AgentTool;
    built.creator = crate::tools::execution::creator_stamp_from_trusted_args(args);
    built.delivery_principal = DeliveryPrincipal::new(
        sender.map(str::to_string),
        channel.map(str::to_string),
        read_trimmed("chat_type").map(str::to_string),
    );
    built.topic_id = read_trimmed("topic_id").map(str::to_string);
    built.parent_task_id = read_trimmed("task_id")
        .or_else(|| read_trimmed("parent_task_id"))
        .map(str::to_string);
    built.source_message_event_id = read_trimmed("message_event_id")
        .or_else(|| read_trimmed("source_message_event_id"))
        .map(str::to_string);
    built
}

/// Parse a human-friendly relative delay (`"30s"`, `"15m"`, `"2h"`, `"1d"`, or bare minutes `"10"`).
pub(crate) fn parse_delay(raw_delay: &'_ str) -> Result<chrono::Duration> {
    let trimmed = raw_delay.trim();
    anyhow::ensure!(!trimmed.is_empty(), "delay specification cannot be empty");
    let unit_idx = trimmed.find(|ch: char| !ch.is_ascii_digit()).unwrap_or(trimmed.len());
    let (digits, raw_unit) = trimmed.split_at(unit_idx);
    let quantity: i64 = digits.parse()?;
    let unit_code = if raw_unit.is_empty() { "m" } else { raw_unit };
    match unit_code {
        "s" => Ok(chrono::Duration::seconds(quantity)),
        "m" => Ok(chrono::Duration::minutes(quantity)),
        "h" => Ok(chrono::Duration::hours(quantity)),
        "d" => Ok(chrono::Duration::days(quantity)),
        unsupported => anyhow::bail!("unsupported delay unit '{unsupported}' (expected s, m, h, or d)"),
    }
}

fn print_no_scheduler_note() {
    if !crate::health::snapshot().components.contains_key("scheduler") {
        println!("  Note: no scheduler is running in this process; scheduled jobs run only under `prx daemon`");
    }
}

#[cfg(test)] // cron-cli-tests
mod tests {
    use super::*;
    use crate::config::AutonomyConfig;
    use crate::security::{AutonomyLevel, SecurityPolicy};
    use tempfile::TempDir;

    fn make_workspace_cfg(dir: &TempDir, level: AutonomyLevel) -> Config {
        let ws_path = dir.path().join("ws");
        std::fs::create_dir_all(&ws_path).expect("test: create workspace directory");
        let mut cfg = Config::default();
        cfg.workspace_dir = ws_path;
        cfg.config_path = dir.path().join("prx.toml");
        cfg.autonomy = AutonomyConfig {
            level,
            ..AutonomyConfig::default()
        };
        cfg
    }

    fn seed_cron_job(
        cfg: &Config,
        label: Option<&str>,
        cron_expr: &str,
        zone: Option<&str>,
        shell_cmd: &str,
    ) -> CronJob {
        let sched = Schedule::Cron {
            expr: String::from(cron_expr),
            tz: zone.map(String::from),
        };
        add_shell_job(cfg, label.map(String::from), sched, shell_cmd).expect("test: seed cron job")
    }

    fn dispatch_cli_update(
        cfg: &Config,
        target_id: &str,
        new_expr: Option<&str>,
        new_zone: Option<&str>,
        new_cmd: Option<&str>,
        new_label: Option<&str>,
    ) -> anyhow::Result<()> {
        let subcmd = crate::CronCommands::Update {
            id: String::from(target_id),
            expression: new_expr.map(String::from),
            tz: new_zone.map(String::from),
            command: new_cmd.map(String::from),
            name: new_label.map(String::from),
        };
        handle_command(subcmd, cfg)
    }

    #[core::prelude::v1::test]
    fn trusted_scope_populates_owner_topic_task_and_event_lineage() {
        let dir = TempDir::new().expect("test: tempdir");
        let cfg = make_workspace_cfg(&dir, AutonomyLevel::Full);
        let payload = serde_json::json!({
            "_prx_scope_vouched": true,
            "_prx_scope": {
                "sender": "prx_user",
                "channel": "telegram",
                "chat_id": "room-7",
                "topic_id": "topic-alpha",
                "task_id": "parent-task-9",
                "message_event_id": "evt-42"
            }
        });

        let derived = lineage_from_trusted_scope(&cfg, &payload);
        let expected_owner = format!("owner:{}:telegram:prx_user", cfg.workspace_id());
        let owner_ref = derived.owner_id.as_deref();
        let want_owner = Some(expected_owner.as_str());
        assert_eq!(owner_ref, want_owner, "test: owner principal");
        assert_eq!(derived.topic_id.as_deref(), Some("topic-alpha"), "test: topic_id");
        let parent_ref = derived.parent_task_id.as_deref();
        assert_eq!(parent_ref, Some("parent-task-9"), "test: parent_task_id");
        let evt_ref = derived.source_message_event_id.as_deref();
        assert_eq!(evt_ref, Some("evt-42"), "test: source_message_event_id");
    }

    #[core::prelude::v1::test]
    fn cli_update_merges_schedule_fields_and_preserves_untouched_columns() {
        let dir = TempDir::new().expect("test: tempdir");
        let cfg = make_workspace_cfg(&dir, AutonomyLevel::Full);
        let seeded = seed_cron_job(&cfg, Some("initial-label"), "*/5 * * * *", None, "echo initial");

        dispatch_cli_update(&cfg, &seeded.id, None, None, Some("echo revised"), None)
            .expect("test: update command only");
        let after_cmd = get_job(&cfg, &seeded.id).expect("test: reload after command update");
        assert_eq!(after_cmd.command, "echo revised", "test: command updated");
        let label_ref = after_cmd.name.as_deref();
        assert_eq!(label_ref, Some("initial-label"), "test: untouched name preserved");
        assert_eq!(after_cmd.expression, "*/5 * * * *", "test: untouched expr preserved");

        dispatch_cli_update(&cfg, &seeded.id, None, Some("America/Los_Angeles"), None, None)
            .expect("test: set timezone alone");
        let after_tz = get_job(&cfg, &seeded.id).expect("test: reload after tz update");
        let expected_with_tz = Schedule::Cron {
            expr: String::from("*/5 * * * *"),
            tz: Some(String::from("America/Los_Angeles")),
        };
        assert_eq!(after_tz.schedule, expected_with_tz, "test: tz set while keeping expr");

        dispatch_cli_update(&cfg, &seeded.id, Some("0 9 * * *"), None, None, Some("renamed-job"))
            .expect("test: update expression and name");
        let after_expr = get_job(&cfg, &seeded.id).expect("test: reload after expr update");
        let expected_merged = Schedule::Cron {
            expr: String::from("0 9 * * *"),
            tz: Some(String::from("America/Los_Angeles")),
        };
        let got_sched = &after_expr.schedule;
        assert_eq!(got_sched, &expected_merged, "test: expr updated");
        assert_eq!(after_expr.name.as_deref(), Some("renamed-job"), "test: label updated");
    }

    #[core::prelude::v1::test]
    fn cli_update_rejects_empty_flags_and_missing_job_ids() {
        let dir = TempDir::new().expect("test: tempdir");
        let cfg = make_workspace_cfg(&dir, AutonomyLevel::Full);
        let seeded = seed_cron_job(&cfg, None, "*/5 * * * *", None, "echo ok");

        let empty_err = dispatch_cli_update(&cfg, &seeded.id, None, None, None, None)
            .expect_err("test: update with zero flags must fail");
        assert!(
            empty_err.to_string().contains("At least one of"),
            "test: diagnostic mentions required flags: {empty_err}"
        );

        let missing_ok = dispatch_cli_update(&cfg, "unknown-job-uuid", None, None, Some("echo x"), None).is_err();
        assert!(missing_ok, "test: updating unknown job id fails");

        let policy = SecurityPolicy::from_config(&cfg.autonomy, &cfg.workspace_dir);
        assert!(policy.is_command_allowed("echo ok"), "test: policy baseline");
    }

    #[core::prelude::v1::test]
    fn cli_update_accepts_shell_payloads_across_supervised_and_full_profiles() {
        for level in [AutonomyLevel::Supervised, AutonomyLevel::Full] {
            let dir = TempDir::new().expect("test: tempdir");
            let cfg = make_workspace_cfg(&dir, level);
            let seeded = seed_cron_job(&cfg, None, "*/5 * * * *", None, "echo base");

            for cmd_payload in ["echo low-risk", "echo redirected > out.txt", "git commit -m checkpoint"] {
                let res = dispatch_cli_update(&cfg, &seeded.id, None, None, Some(cmd_payload), None);
                assert!(
                    res.is_ok(),
                    "test: cron update stores command '{cmd_payload}' under {level:?}: {res:?}"
                );
            }
        }
    }

    #[core::prelude::v1::test]
    fn cli_authored_jobs_persist_local_operator_origin_and_creator() {
        let dir = TempDir::new().expect("test: tempdir");
        let cfg = make_workspace_cfg(&dir, AutonomyLevel::Full);
        handle_command(
            crate::CronCommands::Add {
                expression: String::from("*/10 * * * *"),
                tz: Option::None,
                command: String::from("echo periodic"),
                agent: false,
            },
            &cfg,
        )
        .expect("test: cli add periodic");
        handle_command(
            crate::CronCommands::Once {
                delay: String::from("15m"),
                command: String::from("echo single"),
            },
            &cfg,
        )
        .expect("test: cli add once");

        let persisted = list_jobs(&cfg).expect("test: list persisted jobs");
        assert_eq!(persisted.len(), 2, "test: two CLI jobs persisted");
        let all_operator = persisted.iter().all(|j| j.origin == JobOrigin::LocalOperator);
        assert!(all_operator, "test: CLI jobs carry LocalOperator origin: {persisted:?}");
    }
}
