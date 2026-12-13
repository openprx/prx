//! One bridge instance per Ramflux account.
//!
//! Every enabled named agent whose record carries an `rf_account_id` gets its
//! own channel instance, its own Unix socket
//! `<workspace>/ramflux/run/<id_hash(account)>.sock` and its own registry name
//! `ramflux:<id_hash(account)>`, so turns, queue, replay, waiting rows, erase
//! and health are per account and a frame of one account is only ever written
//! to that account's socket. The set is reconciled at every start of the
//! channels component (see `registry`), so the config generation swap that
//! follows an agent write starts and stops only the instances whose inputs
//! changed, without a daemon restart. An instance built without an account
//! (library and test use) is named `ramflux` and binds to the account of its
//! first hello, as before.

use super::{
    ApprovalGate, Authority, DoctorReport, Inner, RamfluxChannel, RpcHub, authorization, crypto, outbox, socket,
    storage, turn_queue,
};
use crate::channels::traits::ChannelMessage;
use crate::config::{Config, DelegateAgentConfig, RamfluxConfig};
use crate::security::AutonomyLevel;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

/// Registry name of an instance without a configured account.
const BRIDGE_NAME: &str = "ramflux";

/// Registry and routing name of the instance of `account_id`.
#[must_use]
pub fn channel_name(account_id: &str) -> String {
    format!("{BRIDGE_NAME}:{}", crypto::id_hash(account_id))
}

/// Whether `name` is the name of a bridge instance (any account).
#[must_use]
pub fn is_bridge_channel(name: &str) -> bool {
    name == BRIDGE_NAME || name.strip_prefix(BRIDGE_NAME).is_some_and(|rest| rest.starts_with(':'))
}

/// Directory of the per-account sockets.
pub(super) fn run_dir(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join("ramflux").join("run")
}

/// Hex characters of the account hash in the socket file name. A Unix
/// socket path has a hard length limit, so the file name carries a prefix of
/// the hash; everything else (instance name, stored rows) keeps the full hash.
const SOCKET_HASH_CHARS: usize = 16;

/// The socket file name of `account_id`: the first 16 lowercase hex
/// characters of its SHA-256, then `.sock` (`a1` gives `f55ff16f66f43360.sock`).
fn socket_file_stem(account_id: &str) -> String {
    let mut hash = crypto::id_hash(account_id);
    hash.truncate(SOCKET_HASH_CHARS);
    hash
}

/// Socket of the instance of `account_id`:
/// `<workspace>/ramflux/run/<first 16 hex of sha256(account)>.sock`.
#[must_use]
pub fn account_socket_path(workspace_dir: &Path, account_id: &str) -> PathBuf {
    run_dir(workspace_dir).join(format!("{}.sock", socket_file_stem(account_id)))
}

/// The secret-store root whose file key wraps the account data keys: the
/// config directory, or the workspace when the config has no path.
#[must_use]
pub fn secrets_dir(config: &Config) -> PathBuf {
    config
        .config_path
        .parent()
        .map_or_else(|| config.workspace_dir.clone(), Path::to_path_buf)
}

/// What an account instance takes from its agent record.
pub(super) struct Binding<'a> {
    pub agent: &'a str,
    pub account_id: &'a str,
    pub persona: super::accounts::Persona,
    /// The record's level (unset: the main agent's) is below full.
    pub agent_supervised: bool,
}

/// The binding of an enabled agent carrying an rf account id.
pub(super) fn binding<'a>(config: &Config, name: &'a str, agent: &'a DelegateAgentConfig) -> Option<Binding<'a>> {
    let account_id = agent
        .rf_account_id
        .as_deref()
        .filter(|account| !account.trim().is_empty())?;
    if !agent.enabled {
        return None;
    }
    let level = crate::security::agent_level::agent_level(agent.autonomy, config.autonomy.level);
    Some(Binding {
        agent: name,
        account_id,
        persona: super::accounts::Persona::of_agent(agent),
        agent_supervised: level != AutonomyLevel::Full,
    })
}

/// The enabled agent of `config` whose rf account is served by the instance
/// `channel`: the same rule as [`binding`], matched on the full instance name
/// (never the socket prefix). `None` for the unbound instance `ramflux` and
/// for an agent disabled or removed in `config`. The record is never logged.
pub(crate) fn bound_agent<'a>(config: &'a Config, channel: &str) -> Option<(&'a str, &'a DelegateAgentConfig)> {
    if !is_bridge_channel(channel) || channel == BRIDGE_NAME {
        return None;
    }
    // At most one agent holds an account, so the first match is the only one.
    config.agents.iter().find_map(|(name, agent)| {
        let account = agent
            .rf_account_id
            .as_deref()
            .filter(|account| agent.enabled && !account.trim().is_empty())?;
        (channel_name(account) == channel).then_some((name.as_str(), agent))
    })
}

/// The creator spelling (`n:<name>:<incarnation>`) of the agent bound to the
/// instance `channel`, its incarnation resolved for `owner_id` as a targeted
/// turn's is, so scheduled work the turn creates belongs to that agent and a
/// later named run of it finds the same incarnation. `None` when no enabled
/// agent is bound (the turn runs as the main agent), when the backend keeps no
/// agent registry, or when the agent's incarnation is retiring.
pub(crate) fn serving_agent(
    config: &Config,
    registry: Option<&dyn crate::memory::agent_registry::AgentRegistry>,
    workspace_id: &str,
    owner_id: &str,
    channel: &str,
) -> Option<String> {
    let (name, agent) = bound_agent(config, channel)?;
    let Some(registry) = registry else {
        tracing::warn!("the memory backend keeps no agent registry; bridge work is recorded as the main agent's");
        return None;
    };
    let revision = match crate::config::agent_revision::config_revision(agent) {
        Ok(revision) => revision,
        Err(error) => {
            tracing::warn!(%error, "bridge agent revision unavailable; bridge work is recorded as the main agent's");
            return None;
        }
    };
    let key = format!("n:{name}");
    match registry.resolve_incarnation(workspace_id, owner_id, &key, &revision, &|| Ok(())) {
        Ok(Ok(raw)) => uuid::Uuid::parse_str(&raw).map_or_else(
            |_| {
                tracing::warn!("bridge agent incarnation is not a UUID; bridge work is recorded as the main agent's");
                None
            },
            |incarnation| Some(crate::security::agent_level::creator_agent_named(name, &incarnation)),
        ),
        Ok(Err(refusal)) => {
            tracing::info!(
                ?refusal,
                "bridge agent incarnation is not active; bridge work is recorded as the main agent's"
            );
            None
        }
        Err(error) => {
            tracing::warn!(%error, "bridge agent registry unavailable; bridge work is recorded as the main agent's");
            None
        }
    }
}

/// How a bridge turn of a bound agent runs: the agent's own policy (its
/// level, unset: the main agent's, and its `tool_approvals` preset in place
/// of the main agent's) and its tool surface. The same rule as the gateway's
/// targeted turn.
pub(crate) struct BridgeAgentPlan {
    pub name: String,
    pub security: Arc<crate::security::SecurityPolicy>,
    pub surface: crate::runtime::turn_publication::TargetedSurface,
}

impl std::fmt::Debug for BridgeAgentPlan {
    /// The policy came from a configuration that can hold credentials; only
    /// the agent's name is printed.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BridgeAgentPlan")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// The plan of the agent bound to the instance `channel` in `config`, or
/// `None` when no enabled agent is bound (the turn runs as the main agent).
pub(crate) fn agent_plan(config: &Config, channel: &str) -> Option<BridgeAgentPlan> {
    let (name, agent) = bound_agent(config, channel)?;
    let level = crate::security::agent_level::agent_level(agent.autonomy, config.autonomy.level);
    let mut own = config.clone();
    own.autonomy.level = level;
    // The agent's preset replaces the main agent's (no merge); it is consulted
    // only where the policy would ask, never at Full.
    own.agent.tool_approvals.clone_from(&agent.tool_approvals);
    let security = crate::runtime::bootstrap::build_security_policy(&own);
    let allowed_tools = if !agent.agentic {
        // Answer-only: no general tools, at every level.
        Some(std::collections::BTreeSet::new())
    } else if level == AutonomyLevel::Full {
        // At Full the agent's `allowed_tools` never narrows the surface.
        None
    } else {
        allowed_tool_names(agent)
    };
    Some(BridgeAgentPlan {
        name: name.to_owned(),
        security,
        surface: crate::runtime::turn_publication::TargetedSurface {
            allowed_tools,
            excluded_names: std::collections::BTreeSet::new(),
        },
    })
}

/// `allowed_tools` below Full: `None` (all tools) when empty or `["*"]`,
/// otherwise the trimmed names. A `"*"` mixed with names is refused when the
/// record is written; met here, it counts as all tools.
fn allowed_tool_names(agent: &DelegateAgentConfig) -> Option<std::collections::BTreeSet<String>> {
    let names: std::collections::BTreeSet<String> = agent
        .allowed_tools
        .iter()
        .map(|name| name.trim())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    if names.contains("*") {
        if names.len() != 1 {
            tracing::warn!("bridge agent allowed_tools mixes the wildcard with names; all tools are offered");
        }
        return None;
    }
    (!names.is_empty()).then_some(names)
}

/// Whether the bridge runs: at least one enabled named agent carries an
/// `rf_account_id`. `[channels_config.ramflux]` is optional and only
/// overrides the channel defaults.
#[must_use]
pub fn bridge_wanted(config: &Config) -> bool {
    config
        .agents
        .iter()
        .any(|(name, agent)| binding(config, name, agent).is_some())
}

/// The bindings that can get a socket. A socket path over the Unix limit
/// and a socket file name that another agent's account already uses (the
/// 16-hex prefix collides) are configuration errors: that instance is not
/// started, with one error naming the agents, and nothing is retried until
/// the next start of the channels component.
pub(super) fn startable<'a>(bindings: Vec<Binding<'a>>, workspace_dir: &Path) -> Vec<Binding<'a>> {
    let mut taken: HashMap<PathBuf, &'a str> = HashMap::new();
    let mut startable = Vec::with_capacity(bindings.len());
    for binding in bindings {
        let path = account_socket_path(workspace_dir, binding.account_id);
        if let Some(length) = socket::path_too_long(&path) {
            tracing::error!(
                agent = binding.agent,
                path_bytes = length,
                limit_bytes = socket::MAX_SOCKET_PATH_BYTES,
                "ramflux socket path is longer than the Unix socket limit; this agent's bridge is not started \
                 (use a shorter workspace path)"
            );
            continue;
        }
        if let Some(first) = taken.get(&path) {
            tracing::error!(
                agent = binding.agent,
                other_agent = *first,
                "ramflux socket file name collides with another agent's account; this agent's bridge is not \
                 started (give one of them another rf_account_id)"
            );
            continue;
        }
        taken.insert(path, binding.agent);
        startable.push(binding);
    }
    startable
}

/// Build one instance; `binding` binds it to that account from the start.
pub(super) fn build(
    config: RamfluxConfig,
    workspace_dir: &Path,
    secrets_dir: &Path,
    binding: Option<Binding<'_>>,
    workspace_id: Option<&str>,
) -> anyhow::Result<RamfluxChannel> {
    config.validate()?;
    let agent_supervised = binding.as_ref().is_some_and(|binding| binding.agent_supervised);
    let (socket_path, name, bound, bound_persona) = match binding {
        Some(binding) => (
            account_socket_path(workspace_dir, binding.account_id),
            channel_name(binding.account_id),
            Some(binding.account_id.to_owned()),
            binding.persona,
        ),
        None => (
            config.resolve_socket_path(workspace_dir),
            BRIDGE_NAME.to_owned(),
            None,
            super::accounts::Persona::none(),
        ),
    };
    let store = storage::ChannelStore::open(workspace_dir)?;
    let crypto = Arc::new(crypto::AccountCrypto::new(
        secrets_dir,
        store.root(),
        config.encrypt_at_rest,
    ));
    let auth = Authority::for_agent(&config, agent_supervised);
    let rpc = Arc::new(RpcHub::new());
    let approval_wait_ms = config.approval_wait_secs.map(|secs| secs.saturating_mul(1000));
    let approvals = ApprovalGate::new(Arc::clone(&rpc), approval_wait_ms);
    let max_in_flight = usize::from(config.max_in_flight_per_conversation.max(1));
    let queue = turn_queue::TurnQueue::new(config.on_new_message, max_in_flight);
    let inner = Arc::new_cyclic(|self_weak| Inner {
        self_weak: self_weak.clone(),
        config,
        admission: Mutex::new(()),
        revoking: Mutex::new(HashMap::new()),
        revoking_all: AtomicU64::new(0),
        socket_path,
        name,
        auth,
        rpc,
        approvals,
        shutdown: CancellationToken::new(),
        hello_done: AtomicBool::new(false),
        paused: AtomicBool::new(false),
        writer_ready: AtomicBool::new(false),
        connection_open: AtomicBool::new(false),
        started: AtomicBool::new(false),
        start_lock: AsyncMutex::new(()),
        last_ping_ms: AtomicU64::new(0),
        // An account instance is bound from the start: a hello for any
        // other account is refused as for a rebinding today.
        account_id: Mutex::new(bound),
        inbound_tx: Mutex::new(None),
        inbound_changed: tokio::sync::Notify::new(),
        accept_task: Mutex::new(None),
        stopping: AtomicBool::new(false),
        stopped_turns: Mutex::new(HashMap::new()),
        turns: Mutex::new(HashMap::new()),
        turns_changed: tokio::sync::Notify::new(),
        tracked: Mutex::new(HashMap::new()),
        derived_messages: Mutex::new(HashMap::new()),
        deleting: Mutex::new(std::collections::HashSet::new()),
        conversations: Mutex::new(HashMap::new()),
        reply_targets: Mutex::new(HashMap::new()),
        attached_memory: Mutex::new(None),
        histories: Mutex::new(None),
        history_sessions: Mutex::new(HashMap::new()),
        attachments: Mutex::new(HashMap::new()),
        task_versions: Mutex::new(HashMap::new()),
        open_tools: Mutex::new(HashMap::new()),
        slot_messages: Mutex::new(std::collections::HashSet::new()),
        slot_turns: Mutex::new(HashMap::new()),
        context_posts: Mutex::new(std::collections::HashSet::new()),
        group_epochs: Mutex::new(HashMap::new()),
        bot_hops: Mutex::new(HashMap::new()),
        roster_cache: Mutex::new(super::roster::GroupRosterCache::default()),
        turn_mentions: Mutex::new(super::roster::TurnMentionBudgets::default()),
        self_principal_id: Mutex::new(None),
        expected_peer: Mutex::new(None),
        scopes: Mutex::new(HashMap::new()),
        message_memories: Mutex::new(HashMap::new()),
        erase_tx: Mutex::new(None),
        eraser: Mutex::new(None),
        eraser_started: AtomicBool::new(false),
        task_update_tx: Mutex::new(None),
        task_updater: Mutex::new(None),
        task_updater_started: AtomicBool::new(false),
        lost_status: Mutex::new(Vec::new()),
        lost_turns: Mutex::new(std::collections::HashSet::new()),
        turn_sources: Mutex::new(HashMap::new()),
        unsolicited_turns: Mutex::new(HashMap::new()),
        crypto,
        store,
        queue,
        workspace_id: workspace_id
            .map(str::to_owned)
            .unwrap_or_else(|| workspace_dir.to_string_lossy().into_owned()),
        persona: Mutex::new(None),
        bound_persona,
        object_dir: Mutex::new(None),
        #[cfg(test)]
        forward_pause: Mutex::new(None),
        #[cfg(test)]
        forward_abort: Mutex::new(None),
        #[cfg(test)]
        forward_release: Mutex::new(None),
    });
    let weak = Arc::downgrade(&inner);
    let frame_log: std::sync::Weak<dyn outbox::FrameLog> = weak;
    inner.rpc.set_frame_log(frame_log);
    Ok(RamfluxChannel { inner })
}

impl RamfluxChannel {
    /// What `prx channel doctor` prints per agent with an rf account, without
    /// opening the channel store: the agent name, the hashed account id, its
    /// socket, and whether the agent is enabled (a disabled agent has none).
    #[must_use]
    pub fn describe_agents(config: &Config) -> Vec<(String, String, bool, DoctorReport)> {
        let bridge = config.channels_config.ramflux.clone().unwrap_or_default();
        let mut agents: Vec<_> = config
            .agents
            .iter()
            .filter_map(|(name, agent)| Some((name, agent, agent.rf_account_id.as_deref()?)))
            .collect();
        agents.sort_by(|left, right| left.0.cmp(right.0));
        agents
            .into_iter()
            .map(|(name, agent, account)| {
                let socket_path = account_socket_path(&config.workspace_dir, account);
                let agent_supervised = binding(config, name, agent).is_some_and(|binding| binding.agent_supervised);
                let permission = socket::path_too_long(&socket_path).map_or_else(
                    || socket::inspect(&socket_path).report(),
                    |length| {
                        format!(
                            "refused: socket path is {length} bytes, the limit is {}",
                            socket::MAX_SOCKET_PATH_BYTES
                        )
                    },
                );
                let report = DoctorReport {
                    permission,
                    socket_path,
                    authorization: authorization::doctor_label(bridge.authorization_mode, agent_supervised, None),
                };
                (name.clone(), crypto::id_hash(account), agent.enabled, report)
            })
            .collect()
    }

    /// The channel message of this instance: its `channel` is the instance
    /// name, so the reply and every later lookup reach this account only.
    pub(super) fn routed(&self, mut message: ChannelMessage) -> ChannelMessage {
        message.channel.clone_from(&self.inner.name);
        message
    }
}

/// Erase every bridge row (messages, outbox, waiting rows, tool events,
/// media), file and the data key of `account_id`, as the bridge's own
/// `agent_removed` does, without a running instance or a connected host. The
/// channel store is opened on the workspace with `memory`'s erase store, and
/// the key manager on the secret-store root, the same way an instance opens
/// them. An account with no data is a no-op. No removal marker is written:
/// the account may be bound to another agent later.
///
/// # Errors
///
/// Returns an error when the erase store is unavailable, a side-store step
/// fails, or at least one origin could not be erased (every other origin is
/// still erased first); the purge then fails and can be repeated.
pub async fn erase_account_data(
    config: &Config,
    memory: &Arc<dyn crate::memory::Memory>,
    account_id: &str,
) -> anyhow::Result<()> {
    let backend = memory.erasure_store()?;
    let workspace_dir = config.workspace_dir.clone();
    let secrets = secrets_dir(config);
    let encrypt = config
        .channels_config
        .ramflux
        .as_ref()
        .is_none_or(|bridge| bridge.encrypt_at_rest);
    let account_id = account_id.to_owned();
    crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<()> {
        let account = crypto::id_hash(&account_id);
        // One origin that fails does not stop the others; the purge is
        // pending only while some origin really failed.
        let origins = backend.origins(&account, None)?;
        let total = origins.len();
        let mut failed = 0_usize;
        for origin in origins {
            let erased = backend
                .begin_delete(&origin)
                .and_then(|()| backend.erase_rows(&origin))
                .and_then(|()| backend.finish_delete(&origin));
            if let Err(error) = erased {
                failed += 1;
                tracing::warn!(
                    error_kind = %crate::agent::diagnostics::error_class(&error),
                    "ramflux account erase of one origin failed; the other origins continue"
                );
            }
        }
        let store = storage::ChannelStore::open(&workspace_dir)?;
        store.attach(backend);
        let keys = crypto::AccountCrypto::new(&secrets, store.root(), encrypt);
        super::erase::erase_account(&store, &keys, &account_id)?;
        anyhow::ensure!(
            failed == 0,
            "ramflux account erase left {failed} of {total} origins pending"
        );
        Ok(())
    })
    .await??;
    memory.checkpoint_wal().await?;
    Ok(())
}
