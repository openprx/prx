//! Runtime localization of `clap::Command` help text for non-English locales.
//!
//! Keeps `#[derive(Parser)]` clean and preserves exact English CLI flags,
//! subcommand names, and `--json` output contracts.

use super::locale::LocaleId;
use super::{active_locale, tr};

struct SubcommandHelpSpec {
    name: &'static str,
    about_key: &'static str,
    args: &'static [(&'static str, &'static str)],
    subcommands: &'static [Self],
}

const fn leaf(name: &'static str, about_key: &'static str) -> SubcommandHelpSpec {
    SubcommandHelpSpec {
        name,
        about_key,
        args: &[],
        subcommands: &[],
    }
}

const fn with_args(
    name: &'static str,
    about_key: &'static str,
    args: &'static [(&'static str, &'static str)],
) -> SubcommandHelpSpec {
    SubcommandHelpSpec {
        name,
        about_key,
        args,
        subcommands: &[],
    }
}

const fn with_subs(
    name: &'static str,
    about_key: &'static str,
    args: &'static [(&'static str, &'static str)],
    subcommands: &'static [SubcommandHelpSpec],
) -> SubcommandHelpSpec {
    SubcommandHelpSpec {
        name,
        about_key,
        args,
        subcommands,
    }
}

const APPLY_ARGS: &[(&str, &str)] = &[
    ("dry_run", "cli.common.dry_run"),
    ("_yes", "cli.common.yes"),
    ("confirm_high_risk", "cli.common.confirm_high_risk"),
];

const JSON_ARG: &[(&str, &str)] = &[("json", "cli.common.json")];

const TASK_REMOTE_ARGS: &[(&str, &str)] = &[
    ("json", "cli.common.json"),
    ("url", "cli.tasks.url"),
    ("token", "cli.tasks.token"),
];

const INIT_ARGS: &[(&str, &str)] = &[
    ("spec", "cli.init.spec"),
    ("dir", "cli.init.dir"),
    ("force", "cli.init.force"),
    ("interactive", "cli.init.interactive"),
    ("channels_only", "cli.init.channels_only"),
    ("api_key", "cli.init.api_key"),
    ("from_stdin", "cli.init.from_stdin"),
    ("from_env", "cli.init.from_env"),
    ("provider", "cli.init.provider"),
    ("model", "cli.init.model"),
    ("native_tools", "cli.init.native_tools"),
    ("no_native_tools", "cli.init.no_native_tools"),
    ("memory", "cli.init.memory"),
    ("decision_backend", "cli.init.decision_backend"),
    ("decision_endpoint", "cli.init.decision_endpoint"),
    ("decision_model", "cli.init.decision_model"),
    ("decision_enable", "cli.init.decision_enable"),
    ("decision_credential_stdin", "cli.init.decision_credential_stdin"),
];

const GO_ARGS: &[(&str, &str)] = &[
    ("api_key", "cli.go.api_key"),
    ("from_env", "cli.go.from_env"),
    ("from_stdin", "cli.go.from_stdin"),
    ("provider", "cli.go.provider"),
    ("model", "cli.go.model"),
    ("message", "cli.go.message"),
];

const CHAT_ARGS: &[(&str, &str)] = &[
    ("h2_limits", "cli.chat.h2_limits"),
    ("h2_authority_seconds", "cli.chat.h2_authority_seconds"),
    ("provider", "cli.chat.provider"),
    ("model", "cli.chat.model"),
    ("temperature", "cli.chat.temperature"),
    ("plain", "cli.chat.plain"),
    ("session", "cli.chat.session"),
    ("continue_last", "cli.chat.continue_last"),
    ("list_sessions", "cli.chat.list_sessions"),
    ("transcript", "cli.chat.transcript"),
    ("last_run", "cli.chat.last_run"),
    ("message", "cli.chat.message"),
    ("save", "cli.chat.save"),
    ("detach", "cli.chat.detach"),
    ("workdir", "cli.chat.workdir"),
];

const DAEMON_ARGS: &[(&str, &str)] = &[("port", "cli.daemon.port"), ("host", "cli.daemon.host")];

const GATEWAY_ARGS: &[(&str, &str)] = &[
    ("h2_principal", "cli.gateway.h2_principal"),
    ("h2_limits", "cli.gateway.h2_limits"),
    ("h2_authority_seconds", "cli.gateway.h2_authority_seconds"),
    ("port", "cli.daemon.port"),
    ("host", "cli.daemon.host"),
];

const DOCTOR_SUBCOMMANDS: &[SubcommandHelpSpec] = &[
    with_args(
        "models",
        "cli.doctor.models",
        &[
            ("provider", "cli.doctor.models_provider"),
            ("all_providers", "cli.doctor.models_all"),
            ("use_cache", "cli.doctor.models_cache"),
        ],
    ),
    leaf("memory", "cli.doctor.memory"),
    leaf("runtime", "cli.doctor.runtime"),
    leaf("ingress", "cli.doctor.ingress"),
];

const CONFIG_HISTORY_SUBCOMMANDS: &[SubcommandHelpSpec] = &[
    leaf("list", "cli.config.history_list"),
    leaf("show", "cli.config.history_show"),
    with_args(
        "purge",
        "cli.config.history_purge",
        &[("dry_run", "cli.common.dry_run"), ("_yes", "cli.common.yes")],
    ),
];

const CONFIG_AGENTS_SUBCOMMANDS: &[SubcommandHelpSpec] = &[
    with_args("new", "cli.config.agents_new", APPLY_ARGS),
    leaf("list", "cli.config.agents_list"),
    with_args("set", "cli.config.agents_set", APPLY_ARGS),
];

const CONFIG_SUBCOMMANDS: &[SubcommandHelpSpec] = &[
    with_args("autonomy", "cli.config.autonomy", APPLY_ARGS),
    with_args(
        "brave-key",
        "cli.config.brave_key",
        &[
            ("from_stdin", "cli.common.from_stdin"),
            ("dry_run", "cli.common.dry_run"),
            ("_yes", "cli.common.yes"),
            ("confirm_high_risk", "cli.common.confirm_high_risk"),
        ],
    ),
    with_args("show", "cli.config.show", &[("format", "cli.config.format")]),
    leaf("schema", "cli.config.schema"),
    with_args("split", "cli.config.split", &[("dry_run", "cli.common.dry_run")]),
    leaf("merge", "cli.config.merge"),
    with_args(
        "plan",
        "cli.config.plan",
        &[
            ("file", "cli.config.file"),
            ("target", "cli.config.target"),
            ("allow_credential_clear", "cli.config.allow_credential_clear"),
        ],
    ),
    with_args(
        "apply",
        "cli.config.apply",
        &[
            ("file", "cli.config.file"),
            ("target", "cli.config.target"),
            ("allow_credential_clear", "cli.config.allow_credential_clear"),
            ("dry_run", "cli.common.dry_run"),
            ("_yes", "cli.common.yes"),
            ("confirm_high_risk", "cli.common.confirm_high_risk"),
        ],
    ),
    with_subs("history", "cli.config.history", &[], CONFIG_HISTORY_SUBCOMMANDS),
    with_args(
        "rollback",
        "cli.config.rollback",
        &[
            ("id", "cli.config.rollback_id"),
            ("last", "cli.config.rollback_last"),
            ("dry_run", "cli.common.dry_run"),
            ("_yes", "cli.common.yes"),
            ("restore_credentials", "cli.config.rollback_restore_credentials"),
            ("disable_encryption", "cli.config.rollback_disable_encryption"),
        ],
    ),
    leaf("status", "cli.config.status"),
    with_subs("agents", "cli.config.agents", &[], CONFIG_AGENTS_SUBCOMMANDS),
];

const AUTH_SUBCOMMANDS: &[SubcommandHelpSpec] = &[
    with_args(
        "login",
        "cli.auth.login",
        &[
            ("provider", "cli.common.provider"),
            ("profile", "cli.auth.profile"),
            ("device_code", "cli.auth.device_code"),
        ],
    ),
    with_args(
        "paste-redirect",
        "cli.auth.paste_redirect",
        &[
            ("provider", "cli.common.provider"),
            ("profile", "cli.auth.profile"),
            ("input", "cli.auth.input"),
        ],
    ),
    with_args(
        "paste-token",
        "cli.auth.paste_token",
        &[
            ("provider", "cli.common.provider"),
            ("profile", "cli.auth.profile"),
            ("token", "cli.auth.token"),
            ("from_stdin", "cli.common.from_stdin"),
            ("auth_kind", "cli.auth.auth_kind"),
        ],
    ),
    with_args(
        "setup-token",
        "cli.auth.setup_token",
        &[("provider", "cli.common.provider"), ("profile", "cli.auth.profile")],
    ),
    with_args(
        "refresh",
        "cli.auth.refresh",
        &[("provider", "cli.common.provider"), ("profile", "cli.auth.profile")],
    ),
    with_args(
        "logout",
        "cli.auth.logout",
        &[("provider", "cli.common.provider"), ("profile", "cli.auth.profile")],
    ),
    with_args(
        "use",
        "cli.auth.use",
        &[("provider", "cli.common.provider"), ("profile", "cli.auth.profile")],
    ),
    leaf("list", "cli.auth.list"),
    leaf("status", "cli.auth.status"),
];

const MODELS_SUBCOMMANDS: &[SubcommandHelpSpec] = &[
    leaf("catalog", "cli.models.catalog"),
    with_args("migrate-retired", "cli.models.migrate_retired", APPLY_ARGS),
    leaf("levels", "cli.models.levels"),
    with_args("settings", "cli.models.settings", APPLY_ARGS),
    with_args(
        "list",
        "cli.models.list",
        &[
            ("provider", "cli.models.provider"),
            ("operation", "cli.models.operation"),
            ("executable", "cli.models.executable"),
        ],
    ),
    with_args(
        "show",
        "cli.models.show",
        &[("provider", "cli.common.provider"), ("model", "cli.common.model")],
    ),
    with_args(
        "refresh",
        "cli.models.refresh",
        &[("provider", "cli.models.provider"), ("force", "cli.models.force")],
    ),
    leaf("add", "cli.models.add"),
    leaf("update", "cli.models.update"),
    leaf("remove", "cli.models.remove"),
    leaf("default", "cli.models.default"),
];

const PROVIDERS_SUBCOMMANDS: &[SubcommandHelpSpec] = &[
    leaf("list", "cli.providers.list"),
    leaf("show", "cli.providers.show"),
    with_args("add", "cli.providers.add", APPLY_ARGS),
    with_args("update", "cli.providers.update", APPLY_ARGS),
    with_args("remove", "cli.providers.remove", APPLY_ARGS),
    with_args(
        "test",
        "cli.providers.test",
        &[
            ("provider", "cli.common.provider"),
            ("model", "cli.common.model"),
            ("live", "cli.providers.live"),
        ],
    ),
    leaf("credential", "cli.providers.credential"),
    with_args("migrate", "cli.providers.migrate", APPLY_ARGS),
];

const CHANNEL_SUBCOMMANDS: &[SubcommandHelpSpec] = &[
    leaf("list", "cli.channel.list"),
    leaf("start", "cli.channel.start"),
    leaf("doctor", "cli.channel.doctor"),
    leaf("add", "cli.channel.add"),
    leaf("remove", "cli.channel.remove"),
    leaf("bind-telegram", "cli.channel.bind_telegram"),
];

const SKILLS_SUBCOMMANDS: &[SubcommandHelpSpec] = &[
    leaf("list", "cli.skills.list"),
    leaf("sync", "cli.skills.sync"),
    leaf("install", "cli.skills.install"),
    leaf("update", "cli.skills.update"),
    leaf("repair", "cli.skills.repair"),
    leaf("enable", "cli.skills.enable"),
    leaf("disable", "cli.skills.disable"),
    leaf("remove", "cli.skills.remove"),
    leaf("lifecycle", "cli.skills.lifecycle"),
];

const CRON_SUBCOMMANDS: &[SubcommandHelpSpec] = &[
    leaf("list", "cli.cron.list"),
    leaf("add", "cli.cron.add"),
    leaf("add-at", "cli.cron.add_at"),
    leaf("add-every", "cli.cron.add_every"),
    leaf("once", "cli.cron.once"),
    leaf("remove", "cli.cron.remove"),
    leaf("update", "cli.cron.update"),
    leaf("mark-operator", "cli.cron.mark_operator"),
    leaf("pause", "cli.cron.pause"),
    leaf("resume", "cli.cron.resume"),
];

const SERVICE_SUBCOMMANDS: &[SubcommandHelpSpec] = &[
    with_args(
        "install",
        "cli.service.install",
        &[
            ("user", "cli.service.user"),
            ("yes", "cli.service.yes"),
            ("dry_run", "cli.common.dry_run"),
        ],
    ),
    leaf("start", "cli.service.start"),
    leaf("stop", "cli.service.stop"),
    leaf("restart", "cli.service.restart"),
    leaf("status", "cli.service.status"),
    leaf("uninstall", "cli.service.uninstall"),
];

const TASKS_SUBCOMMANDS: &[SubcommandHelpSpec] = &[
    with_args("list", "cli.tasks.list", TASK_REMOTE_ARGS),
    with_args(
        "kill",
        "cli.tasks.kill",
        &[
            ("no_cascade", "cli.tasks.no_cascade"),
            ("json", "cli.common.json"),
            ("url", "cli.tasks.url"),
            ("token", "cli.tasks.token"),
        ],
    ),
    with_args("send", "cli.tasks.send", TASK_REMOTE_ARGS),
    with_args("pools", "cli.tasks.pools", TASK_REMOTE_ARGS),
];

const MEMORY_SUBCOMMANDS: &[SubcommandHelpSpec] = &[with_args("reindex", "cli.memory.reindex", JSON_ARG)];

const APPROVAL_SUBCOMMANDS: &[SubcommandHelpSpec] = &[
    leaf("list", "cli.approval.list"),
    leaf("verify", "cli.approval.verify"),
    leaf("revoke", "cli.approval.revoke"),
];

const TOKEN_SUBCOMMANDS: &[SubcommandHelpSpec] = &[with_args(
    "issue",
    "cli.token.issue",
    &[("out", "cli.token.out"), ("force", "cli.token.force")],
)];

const TOP_SUBCOMMANDS: &[SubcommandHelpSpec] = &[
    with_args("init", "cli.subcommand.init", INIT_ARGS),
    with_args("go", "cli.subcommand.go", GO_ARGS),
    with_args("chat", "cli.subcommand.chat", CHAT_ARGS),
    leaf("agent", "cli.subcommand.agent"),
    with_args("daemon", "cli.subcommand.daemon", DAEMON_ARGS),
    with_args("gateway", "cli.subcommand.gateway", GATEWAY_ARGS),
    with_args("status", "cli.subcommand.status", JSON_ARG),
    with_subs("doctor", "cli.subcommand.doctor", &[], DOCTOR_SUBCOMMANDS),
    with_subs("config", "cli.subcommand.config", &[], CONFIG_SUBCOMMANDS),
    with_subs("auth", "cli.subcommand.auth", &[], AUTH_SUBCOMMANDS),
    with_subs("models", "cli.subcommand.models", &[], MODELS_SUBCOMMANDS),
    with_subs("providers", "cli.subcommand.providers", &[], PROVIDERS_SUBCOMMANDS),
    with_subs("channel", "cli.subcommand.channel", &[], CHANNEL_SUBCOMMANDS),
    with_subs("skills", "cli.subcommand.skills", &[], SKILLS_SUBCOMMANDS),
    leaf("mcp", "cli.subcommand.mcp"),
    with_subs("cron", "cli.subcommand.cron", &[], CRON_SUBCOMMANDS),
    leaf("xin", "cli.subcommand.xin"),
    with_subs("memory", "cli.subcommand.memory", &[], MEMORY_SUBCOMMANDS),
    leaf("sessions", "cli.subcommand.sessions"),
    with_subs(
        "service",
        "cli.subcommand.service",
        &[("service_init", "cli.service.init")],
        SERVICE_SUBCOMMANDS,
    ),
    with_subs("approval", "cli.subcommand.approval", &[], APPROVAL_SUBCOMMANDS),
    with_subs("token", "cli.subcommand.token", &[], TOKEN_SUBCOMMANDS),
    with_args("decision-engine", "cli.subcommand.decision_engine", JSON_ARG),
    with_subs("tasks", "cli.subcommand.tasks", &[], TASKS_SUBCOMMANDS),
    leaf("a2a", "cli.subcommand.a2a"),
    with_args("evolution", "cli.subcommand.evolution", JSON_ARG),
    leaf("plugin", "cli.subcommand.plugin"),
    with_args("cost", "cli.subcommand.cost", JSON_ARG),
    with_args("fitness", "cli.subcommand.fitness", JSON_ARG),
    leaf("routes", "cli.subcommand.routes"),
    leaf("integrations", "cli.subcommand.integrations"),
    leaf("migrate", "cli.subcommand.migrate"),
    leaf("audit", "cli.subcommand.audit"),
    leaf("session-worker", "cli.subcommand.session_worker"),
    with_args(
        "completions",
        "cli.subcommand.completions",
        &[("shell", "cli.completions.shell")],
    ),
];

fn localize_arg(cmd: clap::Command, arg_id: &str, key: &str) -> clap::Command {
    if cmd.get_arguments().any(|arg| arg.get_id() == arg_id) {
        let help = tr(key);
        cmd.mut_arg(arg_id, |arg| arg.help(help).long_help(None))
    } else {
        cmd
    }
}

fn apply_subcommand_spec(cmd: clap::Command, spec: &SubcommandHelpSpec) -> clap::Command {
    if cmd.find_subcommand(spec.name).is_none() {
        return cmd;
    }
    let about = tr(spec.about_key);
    cmd.mut_subcommand(spec.name, |mut sub| {
        sub = sub.about(about).long_about(None);
        for &(arg_id, arg_key) in spec.args {
            sub = localize_arg(sub, arg_id, arg_key);
        }
        for child in spec.subcommands {
            sub = apply_subcommand_spec(sub, child);
        }
        sub
    })
}

/// Localize top-level and subcommand `about` strings and argument help text
/// when the active locale is not English.
#[must_use]
pub fn localize_clap_command(mut cmd: clap::Command) -> clap::Command {
    if active_locale() == LocaleId::En {
        return cmd;
    }

    cmd = cmd.about(tr("cli.about"));
    cmd = localize_arg(cmd, "config_dir", "cli.arg.config_dir");
    cmd = localize_arg(cmd, "lang", "cli.arg.lang");

    for spec in TOP_SUBCOMMANDS {
        cmd = apply_subcommand_spec(cmd, spec);
    }

    cmd
}
