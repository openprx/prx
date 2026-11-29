//! One bridge instance per Ramflux account.
//!
//! Every enabled named agent whose record carries an `rf_account_id` gets its
//! own channel instance, its own Unix socket
//! `<workspace>/ramflux/run/<id_hash(account)>.sock` and its own registry name
//! `ramflux:<id_hash(account)>`, so turns, queue, replay, waiting rows, erase
//! and health are per account and a frame of one account is only ever written
//! to that account's socket. The set is derived at every start of the channels
//! component, so the config generation swap that follows an agent write starts
//! and stops instances without a daemon restart. An instance built without an
//! account (library and test use) is named `ramflux` and binds to the account
//! of its first hello, as before.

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
fn run_dir(workspace_dir: &Path) -> PathBuf {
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
fn binding<'a>(config: &Config, name: &'a str, agent: &'a DelegateAgentConfig) -> Option<Binding<'a>> {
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
fn startable<'a>(bindings: Vec<Binding<'a>>, workspace_dir: &Path) -> Vec<Binding<'a>> {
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
        slot_messages: Mutex::new(std::collections::HashSet::new()),
        slot_turns: Mutex::new(HashMap::new()),
        expected_peer: Mutex::new(None),
        scopes: Mutex::new(HashMap::new()),
        message_memories: Mutex::new(HashMap::new()),
        erase_tx: Mutex::new(None),
        eraser: Mutex::new(None),
        eraser_started: AtomicBool::new(false),
        lost_status: Mutex::new(Vec::new()),
        lost_turns: Mutex::new(std::collections::HashSet::new()),
        turn_sources: Mutex::new(HashMap::new()),
        crypto,
        store,
        queue,
        workspace: workspace_dir.to_path_buf(),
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
    /// One instance per enabled named agent whose record carries an
    /// `rf_account_id`. None starts nothing. Sockets in the run directory of
    /// accounts no agent carries any more are removed first; an instance that
    /// fails to build is skipped with a warning that names no account, and the
    /// next start of the channels component tries again.
    #[must_use]
    pub fn for_agents(config: &Config) -> Vec<Self> {
        let bridge = config.channels_config.ramflux.clone().unwrap_or_default();
        let workspace_dir = config.workspace_dir.as_path();
        let secrets = secrets_dir(config);
        let mut bindings: Vec<Binding<'_>> = config
            .agents
            .iter()
            .filter_map(|(name, agent)| binding(config, name, agent))
            .collect();
        bindings.sort_by(|left, right| left.agent.cmp(right.agent));
        let keep: Vec<PathBuf> = bindings
            .iter()
            .map(|binding| account_socket_path(workspace_dir, binding.account_id))
            .collect();
        // The sweep also removes sockets of the earlier 64-hex naming.
        socket::remove_stale_sockets(&run_dir(workspace_dir), &keep);
        if bindings.is_empty() {
            tracing::info!("no enabled agent carries an rf_account_id; no ramflux socket is opened");
        }
        let bindings = startable(bindings, workspace_dir);
        bindings
            .into_iter()
            .filter_map(
                |binding| match build(bridge.clone(), workspace_dir, &secrets, Some(binding)) {
                    Ok(channel) => Some(channel),
                    Err(error) => {
                        tracing::warn!(error = %error, "ramflux account channel was not started");
                        None
                    }
                },
            )
            .collect()
    }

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
/// Returns an error when the erase store is unavailable or an erase step fails;
/// the purge then fails and can be repeated.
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
        for origin in backend.origins(&account, None)? {
            backend.begin_delete(&origin)?;
            backend.erase_rows(&origin)?;
            backend.finish_delete(&origin)?;
        }
        let store = storage::ChannelStore::open(&workspace_dir)?;
        store.attach(backend);
        let keys = crypto::AccountCrypto::new(&secrets, store.root(), encrypt);
        super::erase::erase_account(&store, &keys, &account_id)?;
        Ok(())
    })
    .await??;
    memory.checkpoint_wal().await?;
    Ok(())
}

/// Shuts the held instances down when dropped: their accept loops end, their
/// connections close and their sockets are unlinked. The channels component
/// holds it for as long as it runs.
pub struct ShutdownOnDrop(Vec<RamfluxChannel>);

impl ShutdownOnDrop {
    #[must_use]
    pub const fn new(instances: Vec<RamfluxChannel>) -> Self {
        Self(instances)
    }
}

impl Drop for ShutdownOnDrop {
    fn drop(&mut self) {
        for instance in &self.0 {
            instance.shutdown();
        }
    }
}
