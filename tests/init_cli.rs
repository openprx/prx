//! Initialization contracts through the built CLI, using isolated targets.
#![cfg(test)]
use std::process::{Command, Output, Stdio};

fn invoke(args: &[&str]) -> Output {
    let home = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_prx"))
        .args(args)
        .env("HOME", home.path())
        .env_remove("OPENPRX_WORKSPACE")
        .stdin(Stdio::null())
        .output()
        .expect("CLI process")
}

#[test]
fn init_exposes_full_setup_and_removes_the_old_command() {
    let help = invoke(&["init", "--help"]);
    assert!(help.status.success());
    let help = String::from_utf8_lossy(&help.stdout);
    for flag in [
        "--interactive",
        "--channels-only",
        "--provider",
        "--model",
        "--from-env",
        "--decision-credential-stdin",
    ] {
        assert!(help.contains(flag), "missing {flag}");
    }
    assert!(!invoke(&["onboard", "--help"]).status.success());
}

#[test]
fn incompatible_setup_modes_fail_without_creating_configuration() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("configuration");
    let path = path.to_str().unwrap();
    for flags in [
        vec!["--interactive", "--provider", "openai"],
        vec!["--channels-only", "--force"],
        vec!["--channels-only"],
    ] {
        let mut args = vec!["init", "--dir", path];
        args.extend(flags);
        let output = invoke(&args);
        assert!(!output.status.success());
        assert!(!std::path::Path::new(path).join("config.toml").exists());
    }
}

#[test]
fn failed_quick_setup_does_not_select_an_uncommitted_workspace() {
    let home = tempfile::tempdir().unwrap();
    let target = home.path().join("candidate");
    let output = Command::new(env!("CARGO_BIN_EXE_prx"))
        .args(["init", "--dir"])
        .arg(&target)
        .args(["--from-env", "PRX_MISSING_INIT_CREDENTIAL"])
        .env("HOME", home.path())
        .env_remove("OPENPRX_WORKSPACE")
        .env_remove("PRX_MISSING_INIT_CREDENTIAL")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!target.join("config.toml").exists());
    assert!(!home.path().join(".openprx/active_workspace.toml").exists());
}

#[test]
fn explicit_target_and_force_preserve_custom_identity_and_agents() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("configuration");
    let target = path.to_str().unwrap();
    let first = invoke(&["init", "--dir", target]);
    assert!(first.status.success(), "{}", String::from_utf8_lossy(&first.stderr));
    let soul = path.join("workspace/identities/main/SOUL.md");
    std::fs::write(&soul, "Operator identity sentinel").unwrap();
    let agent_file = path.join("config.d/agent.toml");
    let mut agent = std::fs::read_to_string(&agent_file).unwrap();
    agent.push_str("\n[agents.retained]\nprovider = \"openrouter\"\nmodel = \"openai/gpt-5-mini\"\nidentity_dir = \"identities/retained\"\n");
    std::fs::write(&agent_file, agent).unwrap();
    let refused = invoke(&["init", "--dir", target, "--provider", "openrouter"]);
    assert!(!refused.status.success());
    let repaired = invoke(&[
        "init",
        "--dir",
        target,
        "--force",
        "--provider",
        "openrouter",
        "--model",
        "openai/gpt-5-mini",
    ]);
    assert!(
        repaired.status.success(),
        "{}",
        String::from_utf8_lossy(&repaired.stderr)
    );
    assert_eq!(std::fs::read_to_string(soul).unwrap(), "Operator identity sentinel");
    let agent = std::fs::read_to_string(agent_file).unwrap();
    assert!(agent.contains("[agents.retained]"));
    assert!(agent.contains("identities/retained"));
}

#[test]
fn explicit_dir_init_leaves_global_active_workspace_untouched_unless_activated() {
    let home = tempfile::tempdir().unwrap();
    let isolated = home.path().join("isolated-cfg");
    let marker = home.path().join(".openprx/active_workspace.toml");

    let first = Command::new(env!("CARGO_BIN_EXE_prx"))
        .args(["init", "--dir"])
        .arg(&isolated)
        .env("HOME", home.path())
        .env_remove("OPENPRX_CONFIG_DIR")
        .env_remove("OPENPRX_WORKSPACE")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(first.status.success(), "{}", String::from_utf8_lossy(&first.stderr));
    assert!(isolated.join("config.toml").is_file());
    assert!(
        !marker.exists(),
        "prx init --dir without --activate must not write global active_workspace.toml"
    );

    let activated = Command::new(env!("CARGO_BIN_EXE_prx"))
        .args(["init", "--dir"])
        .arg(&isolated)
        .args(["--force", "--activate"])
        .env("HOME", home.path())
        .env_remove("OPENPRX_CONFIG_DIR")
        .env_remove("OPENPRX_WORKSPACE")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        activated.status.success(),
        "{}",
        String::from_utf8_lossy(&activated.stderr)
    );
    assert!(
        marker.is_file(),
        "prx init --dir --activate must persist active_workspace.toml"
    );
}

#[test]
fn config_dir_channels_only_and_stale_marker_recovery_respect_active_workspace_contract() {
    let home = tempfile::tempdir().unwrap();
    let marker = home.path().join(".openprx/active_workspace.toml");
    let cfg_via_global = home.path().join("global-cfg");

    // 1. `--config-dir <DIR> init` without `--activate` leaves global marker absent.
    let global_isolated = Command::new(env!("CARGO_BIN_EXE_prx"))
        .arg("--config-dir")
        .arg(&cfg_via_global)
        .arg("init")
        .env("HOME", home.path())
        .env_remove("OPENPRX_CONFIG_DIR")
        .env_remove("OPENPRX_WORKSPACE")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        global_isolated.status.success(),
        "{}",
        String::from_utf8_lossy(&global_isolated.stderr)
    );
    assert!(!marker.exists(), "--config-dir init must not write global marker");

    // 2. `prx init --channels-only --dir <DIR>` without `--activate` fails cleanly on non-TTY
    // without creating or mutating `~/.openprx/active_workspace.toml`.
    let channels_non_tty = Command::new(env!("CARGO_BIN_EXE_prx"))
        .args(["init", "--channels-only", "--dir"])
        .arg(&cfg_via_global)
        .env("HOME", home.path())
        .env_remove("OPENPRX_CONFIG_DIR")
        .env_remove("OPENPRX_WORKSPACE")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!channels_non_tty.status.success());
    assert!(
        !marker.exists(),
        "--channels-only --dir without --activate must not write global marker"
    );

    // 3. Stale uncreatable `active_workspace.toml` (`/dev/null/stale-target`) surfaces explicit
    // marker path + `--dir` reset remediation (`W2-R11-N1`), and `prx init --dir ~/.openprx --activate`
    // clears the stale marker so bare `prx init --force --activate` is idempotent.
    std::fs::create_dir_all(home.path().join(".openprx")).unwrap();
    std::fs::write(&marker, "config_dir = \"/dev/null/stale-prx-target\"\n").unwrap();
    let stale_bare = Command::new(env!("CARGO_BIN_EXE_prx"))
        .arg("init")
        .env("HOME", home.path())
        .env_remove("OPENPRX_CONFIG_DIR")
        .env_remove("OPENPRX_WORKSPACE")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!stale_bare.status.success());
    let stale_stderr = String::from_utf8_lossy(&stale_bare.stderr);
    assert!(
        stale_stderr.contains("active_workspace.toml") && stale_stderr.contains("--activate"),
        "expected stale marker remediation guidance on stderr, got: {stale_stderr}"
    );

    let default_dir = home.path().join(".openprx");
    let reset_default = Command::new(env!("CARGO_BIN_EXE_prx"))
        .args(["init", "--dir"])
        .arg(&default_dir)
        .args(["--force", "--activate"])
        .env("HOME", home.path())
        .env_remove("OPENPRX_CONFIG_DIR")
        .env_remove("OPENPRX_WORKSPACE")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        reset_default.status.success(),
        "{}",
        String::from_utf8_lossy(&reset_default.stderr)
    );
    assert!(
        !marker.exists(),
        "activating default ~/.openprx directory must clear stale active_workspace.toml"
    );

    // 4. Bare `prx init --force --activate` on default directory remains idempotent and marker-free.
    let bare_idempotent = Command::new(env!("CARGO_BIN_EXE_prx"))
        .args(["init", "--force", "--activate"])
        .env("HOME", home.path())
        .env_remove("OPENPRX_CONFIG_DIR")
        .env_remove("OPENPRX_WORKSPACE")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        bare_idempotent.status.success(),
        "{}",
        String::from_utf8_lossy(&bare_idempotent.stderr)
    );
    assert!(!marker.exists());
}

#[test]
fn stale_marker_recovery_quotes_whitespace_home_for_direct_copy_paste() {
    let root = tempfile::TempDir::new().unwrap();
    let home_dir = root.path().join("home with spaces");
    let default_dir = home_dir.join(".openprx");
    std::fs::create_dir_all(&default_dir).unwrap();
    let marker = default_dir.join("active_workspace.toml");
    std::fs::write(&marker, "config_dir = \"/dev/null/stale-prx-target\"\n").unwrap();

    let stale_bare = Command::new(env!("CARGO_BIN_EXE_prx"))
        .arg("init")
        .env("HOME", &home_dir)
        .env_remove("OPENPRX_CONFIG_DIR")
        .env_remove("OPENPRX_WORKSPACE")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!stale_bare.status.success());

    let stderr = String::from_utf8_lossy(&stale_bare.stderr);
    let quoted_default = format!("'{}'", default_dir.display());
    let expected_cmd = format!("prx init --dir {quoted_default} --force --activate");
    let occurrences = stderr.matches(&expected_cmd).count();
    assert_eq!(
        occurrences, 2,
        "expected quoted reset command in both redirect notice and error context (`{expected_cmd}`), got:\n{stderr}"
    );

    #[cfg(unix)]
    {
        // Execute the exact copy-pasted remediation command via POSIX sh.
        let prx_bin = env!("CARGO_BIN_EXE_prx");
        let shell_cmd = expected_cmd.replacen("prx ", &format!("'{}' ", prx_bin.replace('\'', r"'\''")), 1);
        let reset = Command::new("/bin/sh")
            .args(["-c", &shell_cmd])
            .env("HOME", &home_dir)
            .env_remove("OPENPRX_CONFIG_DIR")
            .env_remove("OPENPRX_WORKSPACE")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            reset.status.success(),
            "copy-pasted reset command failed (`{shell_cmd}`): {}",
            String::from_utf8_lossy(&reset.stderr)
        );
        assert!(
            !marker.exists(),
            "copy-pasted reset command must clear stale active_workspace.toml"
        );
    }
}
