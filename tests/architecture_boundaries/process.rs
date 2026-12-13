use super::helpers::{
    assert_inventory, enclosing_function, function_body, normalize_line, production_part, production_source_files,
    read_source, relative_path, repository_root, rust_source_files,
};
use std::fs;
const ALLOWED_RAW_CHILD_PROCESS_SPAWNS: &[&str] = &[
    // Exact environment probe: bounded output, deadline, owned child and reap.
    "src/tools/shell_parity_tests.rs::run_exact_environment_probe::let mut child = command.spawn().expect(\"test: isolated environment probe\");",
    // Test-only: re-execute exactly one library test to isolate process umask
    // and tracing, with a child deadline, kill-on-drop, and bounded output read.
    "src/util/test_helpers.rs::run_in_isolated_process::.spawn()",
    // Oversized terminal restart fixture: real HTTP, acknowledged child, kill and reap.
    "src/gateway/tests/oversized_restart.rs::spawn_webhook_child::.spawn()",
    // Linux-only opt-in regression: a real setsid descendant proves the cgroup
    // contains session escape. The test joins the shell and removes its group.
    "src/runtime/shell_cgroup.rs::setsid_descendant_is_killed_and_the_managed_group_is_removed::let mut child = command.spawn().unwrap();",
    // Fresh-process fixture: exact current test executable, owned acknowledgement and reap.
    "src/runtime/ingress_recovery/tests.rs::start::.spawn()",
    // Terminal durability fixture: current test executable, acknowledged commit, kill and reap, fresh repair process.
    "src/runtime/ingress_recovery/auth_02_3_tests.rs::spawn_recovery_child::.spawn()",
    "src/channels/signal_native.rs::health_check::let Ok(_child) = cmd.spawn() else {",
    "src/channels/signal_native.rs::listen::.spawn()",
    "src/chat/views.rs::run_git_diff_bounded::.spawn()",
    // Hardened read-only Git inspection tool (GIT-ENV): stripped env, neutralized repo hooks,
    // bounded pipe reads, timeout + kill_on_drop(true).
    "src/tools/git_inspect.rs::run_git_inspect_bounded::.spawn()",
    "src/chat/sessions/shell.rs::spawn_shell_with_origin::.spawn()",
    "src/chat/terminal_proto.rs::copy_to_command::.spawn()?;",
    "src/media/mod.rs::run_command_bounded::.spawn()",
    // Read-only cross-OS permission probe and whitelisted static settings opener:
    // zero shell interpolation, stripped secret env, 64 KiB pipe bound, hard deadline + kill + reap.
    "src/platform/permissions/mod.rs::run_probe_command::.spawn()",
    // Persistent Chromium/Chrome child for native browser live view: loopback-only CDP,
    // sanitized profile directory, kill_on_drop(true), and explicit single-PID teardown on close.
    "src/browser_live/launcher.rs::launch_chromium_child::let mut child = command.spawn().map_err(|err| {",
    // Test-only (b1): process-mode liveness is only proved against a real
    // child. One is externally SIGKILLed so the parent sees nothing but a
    // closed pipe (the OOM-kill shape); the other emits output in instalments
    // so the drain can be observed refreshing the run's progress beat while the
    // child is still alive. A managed spawn would hide both.
    "src/tools/sessions_spawn/tests/liveness.rs::a_sigkilled_worker_is_classified_as_exited_without_result::let mut child = command.spawn().expect(\"stand-in worker spawns\");",
    // b2: a join must survive a member that is a real OS process emitting
    // nothing at all; only a real child can prove the silence is real.
    "src/tools/sessions_spawn/tests/join.rs::a_join_survives_a_real_child_process_that_never_writes_anything::let mut child = command.spawn().expect(\"stand-in worker spawns\");",
    // Test-only (b3): the wording that separates `no_result` from `failed` must
    // be derived from a genuinely SIGKILLed child through the production
    // classifier, not typed into the test — a managed spawn would supply an
    // exit status the classifier never sees in the fault this models.
    "src/tools/sessions_spawn/tests/join_verdicts.rs::silent_death_reason_from_a_real_sigkill::.spawn()",
    "src/tools/sessions_spawn/tests/liveness.rs::worker_output_refreshes_the_run_beat_while_it_is_still_arriving::let mut child = command.spawn().expect(\"stand-in worker spawns\");",
    "src/tools/sessions_spawn/tests/owned_child.rs::assert_explicit_cleanup_signals_once::let mut child = command.spawn().unwrap();",
    "src/tools/sessions_spawn/tests/owned_child.rs::injected_panic_cleanup_try_wait_error_keeps_owner_pending::let child = command.spawn().unwrap();",
    "src/tools/sessions_spawn/tests/owned_child.rs::injected_termination_wait_error_keeps_owner_pending::let child = command.spawn().unwrap();",
    "src/tools/sessions_spawn/tests/owned_child.rs::injected_wait_error_keeps_child_finalization_and_slot_pending::let child = command.spawn().unwrap();",
    "src/tools/sessions_spawn/tests/owned_child.rs::owned_child_panic_cleanup_signals_once_and_reaps_before_return::let mut child = command.spawn().unwrap();",
    "src/tools/sessions_spawn/tests/owned_child.rs::owner_keeps_child_after_requester_timeout_until_reap::let child = command.spawn().unwrap();",
    "src/tools/sessions_spawn/tests/owned_child.rs::owner_mediated_process_kill_reaps_leader_and_terminates_group::let child = command.spawn().expect(\"test child should spawn\");",
    "src/tools/sessions_spawn/tests/owned_child.rs::process_mode_waits_for_natural_completion_without_a_deadline::let mut child = command.spawn().unwrap();",
    "src/tools/sessions_spawn/process_mode.rs::run_sub_agent_process::.spawn()",
    // Test-only: the steer wire is only proved by a real pipe to a real child,
    // so these two stand in for a session-worker (one echoes stdin, one never
    // reads it) rather than mocking the very pipe under test.
    "src/tools/sessions_spawn/tests/actions.rs::steer_frames_reach_worker_stdin_and_land_in_history::let mut child = command.spawn().expect(\"stand-in worker spawns\");",
    "src/tools/sessions_spawn/tests/actions.rs::steer_pump_backpressures_when_the_worker_never_reads_stdin::let mut child = command.spawn().expect(\"stand-in worker spawns\");",
    "src/tools/sessions_spawn/tests/owned_child.rs::termination_after_leader_exit_does_not_wait_forever_on_inherited_pipe::let mut child = command.spawn().expect(\"test leader should spawn\");",
    // Test-only: the orphan-reclaim test must create a child that deliberately
    // bypasses the managed path, otherwise there is no orphan to detect.
    "src/runtime/registry/tests.rs::unreaped_child_is_reported_as_an_orphan_then_reclaimed::let mut child = command.spawn().expect(\"test: spawn detached child\");",
    // Test-only: proving the hang detector cleans up through `killpg` requires a
    // child that no RAII path can reclaim, so the managed spawn (which kills on
    // drop) would hide the very thing under test.
    "src/agent/idle.rs::hung_turn_is_terminated_and_its_child_process_group_is_killed::let child = command.spawn().unwrap();",
    "src/runtime/shell_process.rs::spawn_managed_shell_child::let child = cmd.spawn()?;",
    // MCP stdio transports must hand the raw child pipes to rmcp. Both sites
    // create a process group and register the child in the shared runtime
    // ledger; discovery closes immediately and call sessions close on reset.
    "src/tools/mcp.rs::call_stdio::let (transport, _stderr) = TokioChildProcess::builder(cmd).stderr(Stdio::null()).spawn()?;",
    "src/tools/mcp.rs::discover_server_tools_stdio::let (transport, _stderr) = TokioChildProcess::builder(cmd).stderr(Stdio::null()).spawn()?;",
    // Test-only: proving the skill publication generation CAS is process-safe
    // needs real competing processes (the test binary re-executed), and proving
    // the lock is released when its holder dies needs a child that is SIGKILLed.
    "src/skills/lifecycle/tests/publish.rs::a_killed_lock_holder_releases_the_lock_and_publication_continues::.spawn()",
    "src/skills/lifecycle/tests/publish.rs::processes_racing_on_one_generation_have_exactly_one_winner::.spawn()",
    "src/tunnel/custom.rs::start::let mut proc_handle = cmd.spawn()?;",
    "src/tunnel/mod.rs::supervisor_slot_tracks_lifecycle_and_reaps_process::let sleeper = sleep_cmd.spawn().expect(\"test: spawn sleep fixture\");",
    "src/tunnel/tailscale.rs::start::let child_proc = runner.spawn()?;",
];

#[test]
fn raw_child_process_spawns_are_explicitly_allowlisted() {
    let mut actual = Vec::new();
    for path in rust_source_files() {
        let relative = relative_path(&path);
        let source = read_source(&path);
        let lines = source.lines().collect::<Vec<_>>();
        for (index, line) in lines.iter().enumerate() {
            if !line.contains(".spawn(") {
                continue;
            }
            let function_start = (0..=index)
                .rev()
                .find(|candidate| lines[*candidate].contains("fn "))
                .unwrap_or(0);
            let prefix = lines[function_start..=index].join("\n");
            let is_process_spawn = prefix.contains("Command::new")
                || prefix.contains("process::Command")
                // The hardened git launch (GIT-ENV) hands back a command.
                || prefix.contains("git_launch::git_command(")
                || prefix.contains(".build_command()")
                || line.contains("cmd.spawn(")
                || line.contains("command.spawn(")
                // An rmcp child-process transport spawns whatever command it
                // is handed, wherever that command was built.
                || line.contains("TokioChildProcess::builder(");
            let is_thread_spawn = prefix.contains("std::thread::Builder::new") && !prefix.contains("process::Command");
            if is_process_spawn && !is_thread_spawn {
                actual.push(format!(
                    "{relative}::{}::{}",
                    enclosing_function(&lines, index),
                    normalize_line(line)
                ));
            }
        }
    }
    assert_inventory(
        "raw child-process spawn sites",
        actual,
        ALLOWED_RAW_CHILD_PROCESS_SPAWNS,
    );
}

#[test]
fn shell_entrypoints_delegate_process_execution_to_shared_adapter() {
    for (relative, entrypoint, execution_helper, adapter_method) in [
        (
            "src/tools/shell.rs",
            "execute_inner",
            "execute_inner",
            ".execute_observed(",
        ),
        (
            "src/cron/scheduler.rs",
            "run_job_command",
            "run_job_command_with_adapter",
            ".execute(",
        ),
        (
            "src/xin/runner/execute.rs",
            "run_shell_with_cancellation",
            "run_shell_with_adapter",
            ".execute(",
        ),
    ] {
        let source = fs::read_to_string(repository_root().join(relative))
            .unwrap_or_else(|error| panic!("read {relative}: {error}"));
        let entrypoint_body = function_body(&source, entrypoint);
        let helper_body = function_body(&source, execution_helper);
        if entrypoint != execution_helper {
            let helper_call_marker = format!("{execution_helper}(");
            assert!(
                entrypoint_body.contains(&helper_call_marker),
                "{relative}::{entrypoint} must call the inspected helper {execution_helper}"
            );
        }
        assert!(
            helper_body.contains(adapter_method) && helper_body.contains("ShellProcessRequest"),
            "{relative}::{execution_helper} must execute a ShellProcessRequest through ShellProcessAdapter"
        );
        let inspected_chain = format!("{entrypoint_body}\n{helper_body}");
        for forbidden in [
            "tokio::process::Command",
            "std::process::Command",
            "Command::new",
            ".spawn(",
            ".output(",
            ".status(",
        ] {
            assert!(
                !inspected_chain.contains(forbidden),
                "{relative}::{entrypoint}->{execution_helper} reintroduced raw process execution via {forbidden}"
            );
        }
    }
}

/// Every workspace command hook starts from the cleared launch environment
/// in its dedicated directory (HOOKS-ENV): the one runner clears the
/// environment, builds it through the shared launch builder and pins the
/// working directory, and delivery checks the workspace policy.
#[test]
fn workspace_hooks_launch_through_the_shared_builder() {
    let source = fs::read_to_string(repository_root().join("src/hooks/launch.rs"))
        .unwrap_or_else(|error| panic!("read src/hooks/launch.rs: {error}"));
    let production = production_part(&source);
    let runner = function_body(&production, "run_action");
    for required in [
        "cmd.env_clear();",
        "mcp_launch::hook_launch_environment(",
        "cmd.current_dir(&working_dir);",
        "mcp_launch::prepare_launch_directory(",
    ] {
        assert!(runner.contains(required), "run_action must call {required}");
    }
    assert_eq!(
        production.matches("Command::new(").count(),
        1,
        "src/hooks/launch.rs builds a process command outside run_action"
    );
    // `emit` only queues; the background `deliver` runs the hooks and checks
    // the workspace policy at delivery time.
    let core_source = fs::read_to_string(repository_root().join("src/hooks/hook_core.rs"))
        .unwrap_or_else(|error| panic!("read src/hooks/hook_core.rs: {error}"));
    let deliver = function_body(&production_part(&core_source), "deliver");
    assert!(
        deliver.contains("self.workspace_policy()"),
        "deliver must check the workspace policy"
    );
}

/// Finding 96: hook events are queued, so every owner of a live
/// `HookManager` drains it on its exit path or loses the last events.
#[test]
fn every_live_hook_manager_owner_drains_at_shutdown() {
    for path in [
        "src/gateway/implementation/server.rs",
        "src/channels/startup.rs",
        "src/chat/run.rs",
        "src/agent/entry/execution.rs",
        "src/session_worker/runner/run.rs",
    ] {
        let source =
            fs::read_to_string(repository_root().join(path)).unwrap_or_else(|error| panic!("read {path}: {error}"));
        assert!(
            production_part(&source).contains("drain_for_shutdown()"),
            "{path} owns a live HookManager and must call drain_for_shutdown() on its exit path"
        );
    }
}

/// GIT-ENV F-6 (D-103): the production places that name the `git`
/// program (`"git"`, `"git.exe"`, or a path ending in one), as
/// `file::function::literal`. Only the hardened launch starts git; the rest
/// name it without starting it (a shell-command classifier, the intent
/// catalogue, the doctor's `git --version` probe, a protocol name).
const ALLOWED_GIT_PROGRAM_LITERALS: &[&str] = &[
    "src/doctor/mod.rs::check_environment::git",
    "src/security/git_launch.rs::command_fallback::git",
    "src/security/git_launch.rs::git_command_with_parent::git",
    "src/security/git_launch.rs::read_git::git",
    "src/security/policy.rs::command_risk_level::git",
    "src/security/policy.rs::is_args_safe::git",
];

/// GIT-ENV F-6 (D-103): every production site that builds a process
/// command, as `file::function::line`. A new one, whatever the program
/// expression (a constant, a variable, a path, `sh -c`), is reviewed here:
/// git must go through `security::git_launch::git_command`.
const ALLOWED_PROCESS_COMMANDS: &[&str] = &[
    // Root architecture review 2026-10-30: Splash tokenizer identity only.
    // Closed Listener/Owner(NonZeroU32) probes, fixed absolute binaries/argv,
    // cleared env, null stdin, managed process group, 500ms/32KiB bounds and reap.
    // No generic program/argument input, shell, model call or module wildcard.
    "src/skills/lifecycle/adoption/profile.rs::listener_command::let mut command = Command::new(\"/usr/sbin/lsof\");",
    "src/skills/lifecycle/adoption/profile.rs::owner_command::let mut command = Command::new(\"/bin/ps\");",
    // Persistent Chromium/Chrome child for native browser live view: loopback-only CDP,
    // sanitized profile directory, kill_on_drop(true), and explicit single-PID teardown on close.
    "src/browser_live/launcher.rs::launch_chromium_child::let mut command = Command::new(binary);",
    "src/channels/imessage/applescript.rs::dispatch_imessage_applescript::let proc_out = tokio::process::Command::new(\"osascript\")",
    "src/channels/service.rs::maybe_restart_managed_daemon_service::if let Ok(status_output) = Command::new(\"rc-service\")",
    "src/channels/service.rs::maybe_restart_managed_daemon_service::let _ = Command::new(\"launchctl\")",
    "src/channels/service.rs::maybe_restart_managed_daemon_service::let active_output = Command::new(\"systemctl\")",
    "src/channels/service.rs::maybe_restart_managed_daemon_service::let list_output = Command::new(\"launchctl\")",
    "src/channels/service.rs::maybe_restart_managed_daemon_service::let restart_output = Command::new(\"rc-service\")",
    "src/channels/service.rs::maybe_restart_managed_daemon_service::let restart_output = Command::new(\"systemctl\")",
    "src/channels/service.rs::maybe_restart_managed_daemon_service::let start_output = Command::new(\"launchctl\")",
    "src/channels/signal/documents.rs::run_command::let output = tokio::process::Command::new(cmd)",
    "src/channels/signal_native.rs::build_command::let mut cmd = Command::new(&self.cli_path);",
    "src/channels/wacli.rs::health_check::let mut cmd = tokio::process::Command::new(self.cli_binary());",
    "src/channels/wacli.rs::send_prepared_media::let mut cmd = tokio::process::Command::new(self.cli_binary());",
    "src/channels/wacli.rs::send_text::let mut cmd = tokio::process::Command::new(self.cli_binary());",
    "src/channels/wacli.rs::set_presence::let mut cmd = tokio::process::Command::new(self.cli_binary());",
    "src/chat/external_editor.rs::run_external_editor_command::std::process::Command::new(\"cmd\")",
    "src/chat/external_editor.rs::run_external_editor_command::std::process::Command::new(\"sh\")",
    "src/chat/sessions/shell.rs::spawn_shell_with_origin::let mut cmd = tokio::process::Command::new(\"sh\");",
    "src/chat/terminal_proto.rs::copy_to_command::let mut child = Command::new(program)",
    "src/doctor/mod.rs::check_command_available::match std::process::Command::new(cmd)",
    "src/doctor/mod.rs::disk_available_mb::let output = std::process::Command::new(\"df\").arg(\"-m\").arg(path).output().ok()?;",
    "src/hooks/launch.rs::run_action::let mut cmd = Command::new(&program);",
    "src/media/mod.rs::run_command_bounded::let mut child = tokio::process::Command::new(command)",
    "src/memory/lucid.rs::run_lucid_command_raw::let mut subproc = Command::new(lucid_cmd);",
    "src/nodes/server.rs::execute_shell_command::let mut cmd = Command::new(&parsed_command.program);",
    // Read-only cross-OS permission probe and whitelisted static settings opener:
    // fixed OS utilities/URIs only, zero shell interpolation, stripped secrets, bounded output/timeout.
    "src/platform/permissions/mod.rs::run_probe_command::let mut command = std::process::Command::new(program);",
    // Non-Linux Unix process table: one read-only `ps -ax -o pid=,ppid=,pgid=` to find a shell command's descendants.
    "src/runtime/descendant_groups.rs::process_table::let Ok(output) = std::process::Command::new(\"ps\")",
    "src/runtime/docker.rs::build_command::let mut container_cmd = tokio::process::Command::new(\"docker\");",
    "src/runtime/native.rs::build_shell_command::let mut shell_proc = tokio::process::Command::new(\"sh\");",
    // Runtime-owned, bounded ls/rm of UUID-labelled containers. The cleanup
    // command preserves the original client transport and uses managed spawn.
    "src/runtime/shell_container.rs::run::let mut command = tokio::process::Command::new(\"docker\");",
    "src/security/git_launch.rs::git_command_with_parent::let mut command = tokio::process::Command::new(\"git\");",
    "src/security/git_launch.rs::read_git::let mut command = tokio::process::Command::new(\"git\");",
    "src/security/secrets/store.rs::ensure_key_material::match std::process::Command::new(\"icacls\")",
    "src/service/linux.rs::assign_prx_owner::let out = Command::new(\"chown\")",
    "src/service/linux.rs::assign_prx_owner_tree::let out = Command::new(\"chown\")",
    "src/service/linux.rs::install_openrc_system::exec_checked(Command::new(\"rc-update\").args([\"add\", \"prx\", \"default\"])).await?;",
    "src/service/linux.rs::install_systemd_user::exec_checked(Command::new(\"systemctl\").args([\"--user\", \"daemon-reload\"])).await?;",
    "src/service/linux.rs::install_systemd_user::exec_checked(Command::new(\"systemctl\").args([\"--user\", \"enable\", SYSTEMD_UNIT_NAME])).await?;",
    "src/service/linux.rs::invoking_user_state_dir::&& let Ok(passwd_out) = Command::new(\"getent\")",
    "src/service/linux.rs::provision_prx_system_account::let existing = Command::new(\"getent\")",
    "src/service/linux.rs::provision_prx_system_account::let group_create = Command::new(\"addgroup\")",
    "src/service/linux.rs::provision_prx_system_account::let group_probe = Command::new(\"getent\")",
    "src/service/linux.rs::provision_prx_system_account::let user_create = Command::new(\"adduser\")",
    "src/service/linux.rs::provision_prx_system_account::let user_create = Command::new(\"useradd\")",
    "src/service/linux.rs::restart_linux_service::exec_checked(Command::new(\"rc-service\").args([\"prx\", \"restart\"])).await?;",
    "src/service/linux.rs::restart_linux_service::exec_checked(Command::new(\"systemctl\").args([\"--user\", \"daemon-reload\"])).await?;",
    "src/service/linux.rs::restart_linux_service::exec_checked(Command::new(\"systemctl\").args([\"--user\", \"restart\", SYSTEMD_UNIT_NAME])).await?;",
    "src/service/linux.rs::start_linux_service::exec_checked(Command::new(\"rc-service\").args([\"prx\", \"start\"])).await?;",
    "src/service/linux.rs::start_linux_service::exec_checked(Command::new(\"systemctl\").args([\"--user\", \"daemon-reload\"])).await?;",
    "src/service/linux.rs::start_linux_service::exec_checked(Command::new(\"systemctl\").args([\"--user\", \"start\", SYSTEMD_UNIT_NAME])).await?;",
    "src/service/linux.rs::status_linux_service::exec_captured(Command::new(\"systemctl\").args([\"--user\", \"is-active\", SYSTEMD_UNIT_NAME])).await?;",
    "src/service/linux.rs::status_linux_service::let result = exec_captured(Command::new(\"rc-service\").args([\"prx\", \"status\"])).await?;",
    "src/service/linux.rs::stop_linux_service::exec_checked(Command::new(\"rc-service\").args([\"prx\", \"stop\"])).await?;",
    "src/service/linux.rs::stop_linux_service::exec_checked(Command::new(\"systemctl\").args([\"--user\", \"stop\", SYSTEMD_UNIT_NAME])).await?;",
    "src/service/linux.rs::uninstall_linux_service::exec_checked(Command::new(\"rc-update\").args([\"del\", \"prx\", \"default\"])).await?;",
    "src/service/linux.rs::uninstall_linux_service::exec_checked(Command::new(\"systemctl\").args([\"--user\", \"daemon-reload\"])).await?;",
    "src/service/linux.rs::validate_prx_system_account::let probe = Command::new(\"getent\")",
    "src/service/linux.rs::verify_openrc_dir_writable::let out = Command::new(&binary)",
    "src/service/macos.rs::start_launchd::exec_checked(Command::new(\"launchctl\").arg(\"load\").arg(\"-w\").arg(&plist_file)).await?;",
    "src/service/macos.rs::start_launchd::exec_checked(Command::new(\"launchctl\").arg(\"start\").arg(LAUNCHD_LABEL)).await?;",
    "src/service/macos.rs::status_launchd::let result = exec_captured(Command::new(\"launchctl\").arg(\"list\").arg(LAUNCHD_LABEL)).await?;",
    "src/service/macos.rs::stop_launchd::exec_checked(Command::new(\"launchctl\").arg(\"stop\").arg(LAUNCHD_LABEL)).await?;",
    "src/service/macos.rs::stop_launchd::exec_checked(Command::new(\"launchctl\").arg(\"unload\").arg(\"-w\").arg(&plist_file)).await?;",
    "src/service/windows.rs::install_windows_task::exec_checked(Command::new(\"schtasks\").args([",
    "src/service/windows.rs::start_windows_task::exec_checked(Command::new(\"schtasks\").args([\"/Run\", \"/TN\", WINDOWS_TASK_LABEL])).await?;",
    "src/service/windows.rs::status_windows_task::exec_captured(Command::new(\"schtasks\").args([\"/Query\", \"/TN\", WINDOWS_TASK_LABEL, \"/FO\", \"LIST\"])).await?;",
    "src/service/windows.rs::stop_windows_task::exec_checked(Command::new(\"schtasks\").args([\"/End\", \"/TN\", WINDOWS_TASK_LABEL])).await?;",
    "src/service/windows.rs::uninstall_windows_task::exec_checked(Command::new(\"schtasks\").args([\"/Delete\", \"/TN\", WINDOWS_TASK_LABEL, \"/F\"])).await?;",
    "src/skills/mod.rs::install_skill_from_source::let mut junction_cmd = tokio::process::Command::new(\"cmd\");",
    "src/tools/mcp.rs::stdio_command::let mut cmd = Command::new(command);",
    "src/tools/message_send.rs::auto_generate_voice::let mut ffmpeg_cmd = tokio::process::Command::new(\"ffmpeg\");",
    "src/tools/message_send.rs::auto_generate_voice::let mut node_cmd = tokio::process::Command::new(\"node\");",
    "src/tools/message_send.rs::auto_generate_voice::let mut npm_cmd = tokio::process::Command::new(\"npm\");",
    "src/tools/sessions_spawn/process_mode.rs::run_sub_agent_process::let mut command = tokio::process::Command::new(executable);",
    "src/tunnel/cloudflare.rs::prepare_command::let mut cmd = Command::new(\"cloudflared\");",
    "src/tunnel/custom.rs::start::let mut cmd = Command::new(&binary);",
    "src/tunnel/ngrok.rs::prepare_command::let mut cmd = Command::new(\"ngrok\");",
    "src/tunnel/tailscale.rs::resolve_dns_host::let mut query = Command::new(\"tailscale\");",
    "src/tunnel/tailscale.rs::start::let mut runner = Command::new(\"tailscale\");",
    "src/tunnel/tailscale.rs::stop::let mut reset_cmd = Command::new(\"tailscale\");",
];

/// The string literals of one source line, before any `//` comment.
fn line_string_literals(line: &str) -> Vec<String> {
    let characters = line.chars().collect::<Vec<_>>();
    let mut literals = Vec::new();
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        if character == '/' && characters.get(index + 1) == Some(&'/') {
            break;
        }
        if character == '\'' {
            // `'"'` and `'\"'` are characters, not string delimiters.
            if characters.get(index + 1) == Some(&'"') && characters.get(index + 2) == Some(&'\'') {
                index += 3;
                continue;
            }
            if characters.get(index + 1) == Some(&'\\')
                && characters.get(index + 2) == Some(&'"')
                && characters.get(index + 3) == Some(&'\'')
            {
                index += 4;
                continue;
            }
        }
        if character == '"' {
            let mut literal = String::new();
            index += 1;
            while index < characters.len() && characters[index] != '"' {
                if characters[index] == '\\' {
                    literal.push(characters[index]);
                    index += 1;
                }
                if let Some(next) = characters.get(index) {
                    literal.push(*next);
                }
                index += 1;
            }
            literals.push(literal);
        }
        index += 1;
    }
    literals
}

/// Whether a string literal names the git program.
fn names_git_program(literal: &str) -> bool {
    let literal = literal.to_ascii_lowercase();
    matches!(literal.as_str(), "git" | "git.exe")
        || literal.ends_with("/git")
        || literal.ends_with("/git.exe")
        || literal.ends_with("\\\\git.exe")
}

/// GIT-ENV F-6: the `git` program is named only in reviewed places, so a
/// constant, a path or a variable holding it cannot start git outside the
/// hardened launch unnoticed.
#[test]
pub(super) fn git_is_named_only_in_the_reviewed_places() {
    let mut actual = Vec::new();
    for path in production_source_files() {
        let relative = relative_path(&path);
        let production = production_part(&read_source(&path));
        let lines = production.lines().collect::<Vec<_>>();
        for (index, line) in lines.iter().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            for literal in line_string_literals(line) {
                if names_git_program(&literal) {
                    actual.push(format!("{relative}::{}::{literal}", enclosing_function(&lines, index)));
                }
            }
        }
    }
    assert_inventory("production literals naming git", actual, ALLOWED_GIT_PROGRAM_LITERALS);
}

/// GIT-ENV F-6: every production process command is inventoried, whatever
/// runs it (`.spawn()`, `.output()`, `.status()`, `run_managed_output`).
#[test]
pub(super) fn every_production_process_command_is_inventoried() {
    let mut actual = Vec::new();
    for path in production_source_files() {
        let relative = relative_path(&path);
        let production = production_part(&read_source(&path));
        let lines = production.lines().collect::<Vec<_>>();
        for (index, line) in lines.iter().enumerate() {
            // `Command::new` as a call or as a function value (`.map(Command::new)`).
            let builds_command = line.match_indices("Command::new").any(|(offset, _)| {
                offset == 0
                    || line[..offset]
                        .chars()
                        .next_back()
                        .is_none_or(|before| !(before.is_ascii_alphanumeric() || before == '_'))
            });
            if builds_command {
                actual.push(format!(
                    "{relative}::{}::{}",
                    enclosing_function(&lines, index),
                    normalize_line(line)
                ));
            }
        }
    }
    assert_inventory("production process commands", actual, ALLOWED_PROCESS_COMMANDS);
}

/// GIT-ENV F-6 (D-106): no production code renames a process `Command`
/// type (`use tokio::process::Command as Proc;`), which would hide its
/// launch sites from the inventory above.
#[test]
pub(super) fn process_command_types_are_never_aliased() {
    let mut actual = Vec::new();
    for path in production_source_files() {
        let relative = relative_path(&path);
        let production = production_part(&read_source(&path));
        let lines = production.lines().collect::<Vec<_>>();
        for (index, line) in lines.iter().enumerate() {
            let normalized = normalize_line(line);
            if normalized.contains("Command as ") {
                actual.push(format!(
                    "{relative}::{}::{normalized}",
                    enclosing_function(&lines, index)
                ));
            }
        }
    }
    assert_inventory("aliased process command types", actual, &[]);
}

/// The shell and native file tools read the per-call effective level, never
/// the global autonomy setting.
#[test]
fn native_tools_read_the_per_call_level() {
    for relative in [
        "src/tools/shell.rs",
        "src/tools/file_read.rs",
        "src/tools/file_write.rs",
        "src/tools/file_edit.rs",
        "src/runtime/shell_process.rs",
    ] {
        let source = fs::read_to_string(repository_root().join(relative)).expect("test: effective-level source");
        let source = production_part(&source);
        assert!(
            source.contains("effective_autonomy::current()"),
            "test: {relative} must read the per-call level"
        );
        assert!(
            !source.contains("self.security.autonomy") && !source.contains("config.autonomy.level"),
            "test: {relative} must not widen from global autonomy"
        );
    }
}

/// Every production `git` process is built by the one hardened launch
/// (GIT-ENV, D-098): `src/security/git_launch.rs` is the only production file
/// that names the `git` program, and its builder clears the environment,
/// reads the repository's configuration to neutralise the programs it names
/// (D-100, D-103), sets the fixed program settings on every launch, and
/// points `core.hooksPath` nowhere.
#[test]
pub(super) fn git_runs_only_through_the_hardened_launch() {
    const LAUNCH: &str = "src/security/git_launch.rs";
    let mut outside = Vec::new();
    for path in production_source_files() {
        let relative = relative_path(&path);
        let production = production_part(&read_source(&path));
        let count = production.matches("Command::new(\"git\")").count();
        if relative == LAUNCH {
            assert_eq!(count, 2, "{LAUNCH}: the launch and the configuration read");
            let entry = function_body(&production, "git_command");
            assert!(
                entry.contains("std::env::vars_os()") && entry.contains("git_command_with_parent(scope, parent)"),
                "git_command must launch with PRX's own environment"
            );
            let builder = function_body(&production, "git_command_with_parent");
            for required in [
                "command.env_clear()",
                "git_environment(parent)",
                "inspect_repository(dir, &environment).await?",
                "fixed_overrides(&entries, &paths)",
                "repository_overrides(&entries, &paths, &submodules)?",
                "ALWAYS_OVERRIDES",
                "\"core.hooksPath\"",
                "hooks_path()?",
            ] {
                assert!(
                    builder.contains(required),
                    "git_command_with_parent must use {required}"
                );
            }
            let reader = function_body(&production, "read_git");
            assert!(reader.contains(".env_clear()"), "read_git must clear the environment");
            let environment = function_body(&production, "git_environment");
            assert!(environment.contains("mcp_launch::launch_environment("), "{environment}");
        } else if count > 0 {
            outside.push(relative);
        }
    }
    assert!(
        outside.is_empty(),
        "these files start `git` outside the hardened launch (use security::git_launch::git_command): {outside:?}"
    );
}

/// Every stdio MCP launch starts from a cleared environment (D-045): the
/// one command builder clears it and adds only the launch allowlist and the
/// server's own `env`, and both launch paths (discovery, call sessions) use
/// it.
#[test]
fn stdio_mcp_launches_start_from_a_cleared_environment() {
    let source = fs::read_to_string(repository_root().join("src/tools/mcp.rs"))
        .unwrap_or_else(|error| panic!("read src/tools/mcp.rs: {error}"));
    let production = production_part(&source);
    let builder = function_body(&production, "stdio_command");
    assert!(builder.contains("cmd.env_clear();"), "{builder}");
    // D-088 C-3: never PRX's own working directory.
    assert!(builder.contains("cmd.current_dir(working_dir);"), "{builder}");
    assert!(builder.contains("mcp_launch::launch_environment("), "{builder}");
    assert_eq!(
        production.matches("Command::new(").count(),
        1,
        "src/tools/mcp.rs builds a process command outside `stdio_command`"
    );
    for launch in ["discover_server_tools_stdio", "call_stdio"] {
        let body = function_body(&production, launch);
        assert!(body.contains("TokioChildProcess::builder(cmd)"), "{launch}");
        assert!(
            body.contains("Self::stdio_command(server, command, &working_dir)"),
            "{launch}"
        );
    }
}

/// Root inputs and selection belong to one helper and its reviewed consumers.
#[test]
pub(super) fn native_working_root_selection_sites_are_explicit() {
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for path in production_source_files() {
        let relative = relative_path(&path);
        if !["src/tools/", "src/security/", "src/runtime/turn_context/"]
            .iter()
            .any(|prefix| relative.starts_with(*prefix))
        {
            continue;
        }
        let production = production_part(&read_source(&path));
        let lines: Vec<_> = production.lines().collect();
        for (index, line) in lines.iter().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            for needle in ["effective_root", ".workdir", ".working_root", "workdir.unwrap_or"] {
                if line.contains(needle) {
                    *counts
                        .entry(format!("{relative}::{}::{needle}", enclosing_function(&lines, index)))
                        .or_default() += 1;
                }
            }
        }
    }
    let actual = counts
        .into_iter()
        .map(|(site, count)| format!("{site}={count}"))
        .collect();
    assert_inventory(
        "native working-root selection",
        actual,
        &[
            "src/tools/file_read.rs::with_workdir::.working_root=1",
            "src/tools/file_read.rs::execute_operation::.working_root=1",
            "src/tools/file_read.rs::confine::.working_root=1",
            "src/tools/file_write.rs::with_workdir::.working_root=1",
            "src/tools/file_write.rs::execute_operation::.working_root=3",
            "src/tools/file_write.rs::path_precheck::.working_root=1",
            "src/tools/file_write.rs::resolve_approval_operation::.working_root=1",
            "src/tools/file_edit.rs::with_workdir::.working_root=1",
            "src/tools/file_edit.rs::execute_operation::.working_root=2",
            "src/tools/file_edit.rs::path_precheck::.working_root=1",
            "src/tools/file_edit.rs::resolve_approval_operation::.working_root=1",
            "src/security/path_policy.rs::effective_root::effective_root=1",
            "src/security/path_policy.rs::effective_root::workdir.unwrap_or=1",
            "src/security/policy.rs::validate_command_execution_at::effective_root=1",
            "src/tools/file_read.rs::working_root::effective_root=1",
            "src/tools/file_read.rs::working_root::.working_root=1",
            "src/tools/file_write.rs::working_root::effective_root=1",
            "src/tools/file_write.rs::working_root::.working_root=1",
            "src/tools/file_edit.rs::working_root::effective_root=1",
            "src/tools/file_edit.rs::working_root::.working_root=1",
            // code_search and find_files resolve their roots exactly as file_read does.
            "src/tools/code_search.rs::with_workdir::.working_root=1",
            "src/tools/code_search.rs::working_root::effective_root=1",
            "src/tools/code_search.rs::working_root::.working_root=1",
            "src/tools/code_search.rs::resolve_search_root::.working_root=1",
            "src/tools/code_search.rs::execute::.working_root=2",
            "src/tools/find_files.rs::with_workdir::.working_root=1",
            "src/tools/find_files.rs::working_root::effective_root=1",
            "src/tools/find_files.rs::working_root::.working_root=1",
            "src/tools/find_files.rs::resolve_root::.working_root=1",
            "src/tools/find_files.rs::execute::.working_root=2",
            "src/tools/code_outline.rs::execute::.working_root=1",
            "src/tools/code_outline.rs::with_workdir::.working_root=1",
            "src/tools/code_outline.rs::working_root::effective_root=1",
            "src/tools/code_outline.rs::working_root::.working_root=1",
            "src/tools/git_inspect.rs::execute::.working_root=1",
            "src/tools/git_inspect.rs::with_workdir::.working_root=1",
            "src/tools/git_inspect.rs::working_root::effective_root=1",
            "src/tools/git_inspect.rs::working_root::.working_root=1",
            "src/tools/build_diagnostics.rs::execute::.working_root=1",
            "src/tools/build_diagnostics.rs::with_workdir::.working_root=1",
            "src/tools/build_diagnostics.rs::working_root::effective_root=1",
            "src/tools/build_diagnostics.rs::working_root::.working_root=1",
            // reply_attach resolves its path exactly as file_read does.
            "src/tools/reply_attach.rs::with_workdir::.working_root=1",
            "src/tools/reply_attach.rs::working_root::effective_root=1",
            "src/tools/reply_attach.rs::working_root::.working_root=1",
            "src/tools/reply_attach.rs::confine::.working_root=1",
            "src/tools/reply_attach.rs::resolve::.working_root=1",
            "src/tools/mod.rs::default_tools_with_runtime::effective_root=1",
            "src/tools/mod.rs::all_tools_with_runtime_ext_and_extensions::effective_root=1",
            "src/tools/mod.rs::all_tools_with_runtime_ext_and_extensions::.workdir=1",
            "src/runtime/turn_context/opening.rs::call_context::effective_root=1",
            "src/runtime/turn_context/opening.rs::call_context::.workdir=1",
        ],
    );
}
