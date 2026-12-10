//! Runtime-owned sender identity, durable local delivery and inbox wakeups.
mod turns;
use super::mailbox::{MailboxAuthority, MailboxError, MailboxPublished, MailboxReceipt, MailboxResult, MailboxScope};
use super::send::{MailboxDestination, MailboxResolver, MailboxSender};
use super::{PrxMessage, SessionAddr};
use crate::memory::sqlite::mailbox::{SqliteMailbox, SqliteMailboxSender};
use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::{Arc, OnceLock, Weak},
};
use tokio::sync::mpsc;
pub(crate) use turns::MessageTurnGuard;

type RuntimeRegistry = Mutex<HashMap<PathBuf, Weak<MessagingRuntime>>>;
static RUNTIMES: OnceLock<RuntimeRegistry> = OnceLock::new();

pub struct MessagingRuntime {
    turns: Mutex<HashMap<uuid::Uuid, HashMap<uuid::Uuid, turns::Active>>>,
    caches: Mutex<HashMap<uuid::Uuid, HashMap<String, turns::Cached>>>,
    pub(crate) store: SqliteMailbox,
    pub(crate) workspace: String,
    pub(crate) instance: String,
    config: RwLock<Arc<crate::config::Config>>,
    inboxes: Mutex<HashMap<SessionAddr, (uuid::Uuid, uuid::Uuid, mpsc::Sender<()>)>>,
    /// The store is the wake queue (`SqliteMailbox::next_unwoken`); memory keeps
    /// only a row-id cursor and the claimed ids per session, never a payload.
    /// Never held across a store call (the store's writer lock comes first).
    wake: Mutex<HashMap<SessionAddr, WakeCursor>>,
}

/// Wake position of one session. `after`: every waiting row at or below it is
/// claimed or unusable. `claimed`: ids handed to a turn whose first row is not
/// written yet (in practice 0 or 1). `rescan`: the store may hold a waiting row
/// above `after`. `epoch` counts rewinds, so a scan that raced one keeps it.
struct WakeCursor {
    scope: uuid::Uuid,
    after: i64,
    claimed: BTreeSet<i64>,
    rescan: bool,
    epoch: u64,
}
impl WakeCursor {
    const fn new(scope: uuid::Uuid) -> Self {
        Self {
            scope,
            after: 0,
            claimed: BTreeSet::new(),
            rescan: true,
            epoch: 0,
        }
    }
    fn rewind(&mut self, row: i64) {
        self.after = self.after.min(row.saturating_sub(1));
        self.rescan = true;
        self.epoch = self.epoch.wrapping_add(1);
    }
}

#[derive(Clone)]
pub struct MessageInput {
    _lease: Arc<dyn Send + Sync>,
    scope: uuid::Uuid,
    pub message: PrxMessage,
    pub receipt: MailboxReceipt,
    pub text: String,
}
impl MessageInput {
    /// The mailbox scope id of the receiver session that adopted this input.
    pub(crate) const fn scope_id(&self) -> uuid::Uuid {
        self.scope
    }
    pub(crate) fn verify(&self, runtime: &MessagingRuntime) -> MailboxResult<()> {
        let event = self
            .receipt
            .adopted_message_event_id
            .ok_or(MailboxError::CorruptState)?;
        runtime.store.validate_input(
            &runtime.workspace,
            &self.message.to,
            event,
            &self.text,
            self.message.id,
            &self.receipt,
        )
    }

    pub const fn auto_start(&self) -> bool {
        self.receipt.chain.depth < 8
    }
}

pub struct SessionInbox {
    registration: uuid::Uuid,
    runtime: Arc<MessagingRuntime>,
    address: SessionAddr,
    scope: MailboxScope,
    receiver: mpsc::Receiver<()>,
}
impl Drop for SessionInbox {
    fn drop(&mut self) {
        let mut inboxes = self.runtime.inboxes.lock();
        if inboxes
            .get(&self.address)
            .is_some_and(|(_, registration, _)| *registration == self.registration)
        {
            inboxes.remove(&self.address);
            drop(inboxes);
            let mut wake = self.runtime.wake.lock();
            if wake.get(&self.address).is_some_and(|cursor| cursor.claimed.is_empty()) {
                wake.remove(&self.address);
            }
        }
    }
}

impl MessagingRuntime {
    pub(crate) fn workspace_dir(&self) -> PathBuf {
        self.config.read().workspace_dir.clone()
    }

    pub fn for_config(config: &crate::config::Config) -> anyhow::Result<Arc<Self>> {
        anyhow::ensure!(
            config.memory.backend == "sqlite",
            "session messaging requires the SQLite mailbox backend"
        );
        let path = config.workspace_dir.clone();
        let mut runtimes = RUNTIMES.get_or_init(Mutex::default).lock();
        if let Some(runtime) = runtimes.get(&path).and_then(Weak::upgrade) {
            *runtime.config.write() = Arc::new(config.clone());
            return Ok(runtime);
        }
        let memory = crate::memory::SqliteMemory::new(&path)?;
        let key = crate::security::runtime_key::DecisionKey::load_or_create(&path)?;
        let secret = key.hmac(
            crate::security::runtime_key::KeyDomain::StateFingerprint,
            &[b"prx-mailbox-pins-v1"],
        );
        let instance = if config.a2a.messaging_enabled {
            super::a2a::identity::load(config)?.spiffe_id
        } else {
            super::a2a::identity::optional(config)?
                .map_or_else(|| config.a2a.agent_id.clone(), |identity| identity.spiffe_id)
        };
        let store = SqliteMailbox::new(
            memory,
            instance.clone(),
            secret,
            Arc::new(super::mailbox::SystemMailboxClock),
        )?;
        let runtime = Arc::new(Self {
            turns: Default::default(),
            caches: Default::default(),
            store,
            workspace: config.workspace_id().into_owned(),
            instance,
            config: RwLock::new(Arc::new(config.clone())),
            inboxes: Mutex::new(HashMap::new()),
            wake: Mutex::new(HashMap::new()),
        });
        let drainer: Arc<dyn super::mailbox::MailboxCacheDrainer> = runtime.clone();
        runtime.store.register_drainer(&drainer);
        if config.a2a.messaging_enabled {
            super::a2a::RemoteTransport::new(config).start(runtime.clone())?;
        }
        runtimes.insert(path, Arc::downgrade(&runtime));
        Ok(runtime)
    }

    /// Start the mailbox retention sweep for idle scopes from the daemon tick
    /// (a writer's own pass skips the stream it writes, so an owner with one
    /// stream is collected only here). Only rows the retention rule already
    /// expired go; the bound per tick is [`SqliteMailbox::sweep_idle_scopes`]'s.
    ///
    /// The sweep runs on the blocking pool and is not awaited. It reads no
    /// task-local state (hook identity, approval context), so leaving the
    /// tick's task loses nothing. At most one sweep runs at a time. The
    /// runtime it opens is kept for the process, so a tick never reopens the
    /// store; a failed open is retried after one retention interval.
    pub fn spawn_idle_gc(config: &Arc<crate::config::Config>) {
        use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
        static RUNNING: AtomicBool = AtomicBool::new(false);
        static OPEN_AFTER: AtomicI64 = AtomicI64::new(0);
        static HELD: OnceLock<Mutex<Option<Arc<MessagingRuntime>>>> = OnceLock::new();
        const OPEN_RETRY_SECONDS: i64 = 300;
        struct Running;
        impl Drop for Running {
            fn drop(&mut self) {
                RUNNING.store(false, Ordering::Release);
            }
        }
        if config.memory.backend != "sqlite" || RUNNING.swap(true, Ordering::AcqRel) {
            return;
        }
        let config = Arc::clone(config);
        drop(crate::runtime::blocking::spawn_blocking(move || {
            let _running = Running;
            let workspace = config.workspace_id();
            let runtime = {
                let mut held = HELD.get_or_init(Mutex::default).lock();
                match held.as_ref().filter(|runtime| runtime.workspace == workspace) {
                    Some(runtime) => Arc::clone(runtime),
                    None => {
                        let now = chrono::Utc::now().timestamp();
                        if now < OPEN_AFTER.load(Ordering::Acquire) {
                            return;
                        }
                        let opened = Self::running(&config.workspace_dir).map_or_else(|| Self::for_config(&config), Ok);
                        match opened {
                            Ok(runtime) => {
                                *held = Some(Arc::clone(&runtime));
                                runtime
                            }
                            Err(error) => {
                                OPEN_AFTER.store(now.saturating_add(OPEN_RETRY_SECONDS), Ordering::Release);
                                tracing::warn!(
                                    error = %crate::agent::diagnostics::error_class(&error),
                                    "mailbox retention sweep could not open the mailbox store"
                                );
                                return;
                            }
                        }
                    }
                }
            };
            match runtime.store.sweep_idle_scopes() {
                Ok(report) if !report.is_empty() => tracing::info!(
                    bodies = report.bodies,
                    receipts = report.receipts,
                    outboxes = report.outboxes,
                    parents = report.parents,
                    "mailbox retention sweep collected expired rows"
                ),
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(error = %crate::agent::diagnostics::error_class(&error), "mailbox retention sweep failed")
                }
            }
        }));
    }

    /// The runtime already serving `workspace_dir` in this process, if any,
    /// without replacing its configuration (unlike [`Self::for_config`]).
    pub(crate) fn running(workspace_dir: &std::path::Path) -> Option<Arc<Self>> {
        RUNTIMES.get()?.lock().get(workspace_dir).and_then(Weak::upgrade)
    }

    pub fn address(&self, owner: &str, session: &str, agent: &str) -> SessionAddr {
        SessionAddr::new(&self.instance, owner, session, Some(agent))
    }

    pub fn register(self: &Arc<Self>, address: SessionAddr) -> MailboxResult<SessionInbox> {
        let scope = self.store.session_scope(&self.workspace, &address, true)?;
        let (sender, receiver) = mpsc::channel(1);
        let registration = uuid::Uuid::new_v4();
        match self.inboxes.lock().entry(address.clone()) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert((scope.scope_id, registration, sender));
            }
            std::collections::hash_map::Entry::Occupied(_) => return Err(MailboxError::IdentityImmutable),
        }
        // A new registration pages through every waiting adoption from the
        // start (restart recovery). Claims of an earlier registration stay, so
        // its turns that are still starting are not handed out twice.
        self.wake
            .lock()
            .entry(address.clone())
            .and_modify(|cursor| {
                cursor.scope = scope.scope_id;
                cursor.rewind(1);
            })
            .or_insert_with(|| WakeCursor::new(scope.scope_id));
        Ok(SessionInbox {
            registration,
            runtime: Arc::clone(self),
            address,
            scope,
            receiver,
        })
    }

    pub(crate) fn register_backend(self: &Arc<Self>, address: SessionAddr) -> MailboxResult<Option<SessionInbox>> {
        match self.register(address) {
            Ok(inbox) => Ok(Some(inbox)),
            Err(MailboxError::IdentityImmutable) => Ok(None),
            Err(error) => Err(error),
        }
    }
    pub fn inbound(&self, target: &SessionAddr) -> bool {
        let configured = self.config.read().clone();
        let config: crate::config::Config = if configured.config_path.exists() {
            match crate::config::files::read_merged_toml_with_gate(&configured.config_path)
                .and_then(|tree| tree.try_into().map_err(Into::into))
            {
                Ok(config) => config,
                Err(_) => return false,
            }
        } else {
            (*configured).clone()
        };
        if target.agent == "main" {
            config.agent.messaging.inbound
        } else {
            config
                .agents
                .get(&target.agent)
                .is_some_and(|agent| agent.enabled && agent.messaging.inbound)
        }
    }

    pub fn resolve_scope(&self, target: &SessionAddr) -> MailboxResult<MailboxScope> {
        if !self.inbound(target) {
            return Err(crate::messaging::mailbox::unauthorized(
                crate::messaging::mailbox::UnauthorizedReason::InboundDisabledOrConfigInvalid,
            ));
        }
        let registered = self.inboxes.lock().contains_key(target);
        self.store.session_scope(&self.workspace, target, registered)
    }

    /// A message of `target` was adopted outside its inbox poll (a process
    /// worker's `Consumed` ack): rewind the cursor to its row and wake the
    /// receiver, which reads the message from the store.
    pub(crate) fn adopted(&self, target: &SessionAddr, row: i64) {
        if let Some(cursor) = self.wake.lock().get_mut(target) {
            cursor.rewind(row);
        }
        self.wake(target);
    }
    pub fn wake(&self, target: &SessionAddr) {
        if let Some((_, _, sender)) = self.inboxes.lock().get(target) {
            let _ = sender.try_send(());
        }
    }
    /// A turn could not start (`ChildBusy`): release the claim and rewind, so
    /// the message is retried before every later one. Nothing is dropped.
    pub(crate) fn requeue(&self, input: &MessageInput) {
        let target = &input.message.to;
        if let Some(cursor) = self.wake.lock().get_mut(target) {
            cursor.claimed.remove(&input.receipt.row_id);
            cursor.rewind(input.receipt.row_id);
        }
        self.wake(target);
    }

    pub fn bind(self: &Arc<Self>, source: SessionAddr, event: Option<&str>) -> MailboxResult<RuntimeSender> {
        self.bind_run(source, event, None)
    }

    /// [`Self::bind`] for a sender that knows the run it sends from (the
    /// envelope run of a tool call, the run of a worker manifest, the run being
    /// announced). The run is recorded with the message so an rf delete of that
    /// run can follow it; callers never pass a value read from the model or the wire.
    pub fn bind_run(
        self: &Arc<Self>,
        source: SessionAddr,
        event: Option<&str>,
        run: Option<&str>,
    ) -> MailboxResult<RuntimeSender> {
        let mut source = source;
        if let Some(agent) = self
            .store
            .logical_agent(&self.workspace, &source.owner, &source.session)?
        {
            source.agent = agent;
        }
        let scope = self.store.session_scope(&self.workspace, &source, true)?;
        let chain = event
            .map(|event| self.store.source_chain(&self.workspace, &source.owner, event))
            .transpose()?
            .flatten();
        let sender = SqliteMailboxSender::new(
            self.store.clone(),
            source.clone(),
            scope.clone(),
            Arc::new(LocalResolver {
                runtime: Arc::clone(self),
                source,
            }),
            None,
        )?
        .with_chain(chain)
        .with_sender_run(run.map(str::to_owned));
        Ok(RuntimeSender {
            runtime: Arc::clone(self),
            sender,
            scope,
            run: run.map(str::to_owned),
        })
    }

    pub fn alias(&self, source: &SessionAddr, target: &serde_json::Value) -> MailboxResult<SessionAddr> {
        let mut address = match target {
            serde_json::Value::String(value) => SessionAddr::new(&source.instance, &source.owner, value, None),
            _ => super::send::parse_target(target, source)?,
        };
        if address.instance != self.instance {
            super::mailbox::validate_address(&address)?;
            return Ok(address);
        }
        if address.owner != source.owner {
            crate::messaging::mailbox::unauthorized(crate::messaging::mailbox::UnauthorizedReason::LocalOwnerMismatch);
            return Err(MailboxError::OwnerMismatch);
        }
        // An explicit non-main agent is the sender's claim about the receiver. It is never
        // replaced by the session's recorded agent: the store and the inbound check then
        // refuse an unconfigured or mismatching agent instead of delivering to another one.
        let explicit_agent = address.agent != "main" && target.get("agent").is_some();
        if matches!(address.session.as_str(), "main" | "parent") {
            address.session = self
                .store
                .parent_session(&self.workspace, &source.owner, &source.session)?
                .unwrap_or_else(|| source.session.clone());
            if !explicit_agent {
                address.agent = "main".into();
            }
        }
        if !explicit_agent
            && let Some(agent) = self
                .store
                .logical_agent(&self.workspace, &source.owner, &address.session)?
        {
            address.agent = agent;
        }
        Ok(address)
    }
}

struct LocalResolver {
    runtime: Arc<MessagingRuntime>,
    source: SessionAddr,
}
#[async_trait]
impl MailboxResolver for LocalResolver {
    async fn resolve(&self, target: &SessionAddr) -> MailboxResult<MailboxDestination> {
        let runtime = Arc::clone(&self.runtime);
        let source = self.source.clone();
        let target = target.clone();
        if target.instance != runtime.instance {
            let config = runtime.config.read().clone();
            return super::a2a::RemoteTransport::new(&config)
                .destination(&runtime, &source, &target)
                .await;
        }
        crate::runtime::blocking::spawn_blocking(move || {
            let authority = MailboxAuthority::local(runtime.workspace.clone(), source.clone(), target.clone())?;
            let scope = runtime.resolve_scope(&target)?;
            let pin = runtime.store.recipient_pin(&authority, &scope, &target.session)?;
            Ok(MailboxDestination {
                authority,
                pin,
                pin_expires_at: chrono::Utc::now().timestamp() + 300,
            })
        })
        .await
        .map_err(|_| MailboxError::Storage)?
    }
}

pub struct RuntimeSender {
    runtime: Arc<MessagingRuntime>,
    sender: SqliteMailboxSender,
    scope: MailboxScope,
    run: Option<String>,
}
#[async_trait]
impl MailboxSender for RuntimeSender {
    fn source(&self) -> &SessionAddr {
        self.sender.source()
    }
    async fn send(&self, target: SessionAddr, text: String, mime: String) -> MailboxResult<MailboxPublished> {
        self.send_with_id(target, text, mime, uuid::Uuid::new_v4()).await
    }
}
impl RuntimeSender {
    pub(crate) async fn send_with_id(
        &self,
        target: SessionAddr,
        text: String,
        mime: String,
        id: uuid::Uuid,
    ) -> MailboxResult<MailboxPublished> {
        let mut published = self.sender.send_with_id(target.clone(), text, mime, id).await?;
        if target.instance != self.runtime.instance {
            return Ok(published);
        }
        let authority = MailboxAuthority::local(self.runtime.workspace.clone(), self.source().clone(), target.clone())?;
        let pending = self.runtime.store.pending_outbox(&self.scope, self.source())?;
        let outbound = pending
            .iter()
            .find(|pending| pending.message().id == published.message_id)
            .ok_or(MailboxError::CorruptState)?;
        let receipt =
            self.runtime
                .store
                .accept_from_run(&authority, outbound.message().clone(), self.run.as_deref())?;
        self.runtime
            .store
            .acknowledge(&self.scope, &target, published.message_id, receipt.state)?;
        published.ack_state = Some(receipt.state);
        self.runtime.wake(&target);
        Ok(published)
    }
}

impl SessionInbox {
    pub(crate) fn live(&self) -> bool {
        self.runtime.store.validate_scope(&self.scope, &self.address).is_ok()
    }
    pub fn has_unread(&self) -> bool {
        self.runtime
            .store
            .has_pending(&self.scope, &self.address)
            .unwrap_or(false)
    }
    pub fn take_notification(&mut self) -> bool {
        self.receiver.try_recv().is_ok()
    }
    pub async fn notified(&mut self) {
        let _ = self.receiver.recv().await;
    }
    pub fn poll(&mut self) -> MailboxResult<Vec<MessageInput>> {
        self.runtime.store.validate_scope(&self.scope, &self.address)?;
        if let Some(input) = self.take_waiting()? {
            return Ok(vec![input]);
        }
        let execution =
            self.runtime
                .store
                .execution_guard(&self.scope, &self.address, uuid::Uuid::new_v4().to_string())?;
        let mut inputs = Vec::new();
        for _ in 0..1 {
            let Some(delivery) = self.runtime.store.deliver(&self.scope, &self.address)? else {
                break;
            };
            let message = delivery.message().clone();
            let Some(receipt) = self.runtime.store.adopt_if_open(&delivery)? else {
                continue;
            };
            let text = crate::session_worker::mailbox::user_text(&message)?;
            let input = MessageInput {
                _lease: self.runtime.store.hold_input(&self.scope, &self.address)?,
                scope: self.scope.scope_id,
                text,
                message,
                receipt,
            };
            self.cursor(|cursor| {
                cursor.claimed.insert(input.receipt.row_id);
            });
            inputs.push(input);
        }
        drop(execution);
        Ok(inputs)
    }

    /// Apply `change` to this session's cursor, creating it when an erase
    /// drained it meanwhile.
    fn cursor(&self, change: impl FnOnce(&mut WakeCursor)) {
        let mut wake = self.runtime.wake.lock();
        change(
            wake.entry(self.address.clone())
                .or_insert_with(|| WakeCursor::new(self.scope.scope_id)),
        );
    }

    /// The oldest adopted message whose waking turn never started (adopted by a
    /// process worker, requeued, or left by a stopped process), claimed for this
    /// poll. Claimed ids whose turn has written its first row are released.
    fn take_waiting(&self) -> MailboxResult<Option<MessageInput>> {
        let (mut after, claimed, rescan, epoch) = {
            let mut wake = self.runtime.wake.lock();
            let cursor = wake
                .entry(self.address.clone())
                .or_insert_with(|| WakeCursor::new(self.scope.scope_id));
            (cursor.after, cursor.claimed.clone(), cursor.rescan, cursor.epoch)
        };
        if !claimed.is_empty() {
            let settled = self
                .runtime
                .store
                .settled_claims(&self.scope, &self.address, &claimed)?;
            if !settled.is_empty() {
                self.cursor(|cursor| {
                    for id in &settled {
                        cursor.claimed.remove(id);
                    }
                });
            }
        }
        if !rescan {
            return Ok(None);
        }
        loop {
            let scan = self
                .runtime
                .store
                .next_unwoken(&self.scope, &self.address, after, &claimed)?;
            let Some((message, receipt)) = scan.found else {
                self.cursor(|cursor| {
                    if cursor.epoch == epoch {
                        cursor.after = cursor.after.max(scan.cursor);
                        cursor.rescan = false;
                    }
                });
                return Ok(None);
            };
            after = scan.cursor;
            let input = MessageInput {
                _lease: self.runtime.store.hold_input(&self.scope, &self.address)?,
                scope: self.scope.scope_id,
                text: crate::session_worker::mailbox::user_text(&message)?,
                message,
                receipt,
            };
            // An rf delete can tombstone the adopted row while it waits: the row
            // then no longer matches and the message is passed.
            let event = input
                .receipt
                .adopted_message_event_id
                .ok_or(MailboxError::CorruptState)?;
            match self.runtime.store.validate_input(
                &self.runtime.workspace,
                &self.address,
                event,
                &input.text,
                input.message.id,
                &input.receipt,
            ) {
                Ok(()) => {
                    self.cursor(|cursor| {
                        cursor.claimed.insert(input.receipt.row_id);
                        if cursor.epoch == epoch {
                            cursor.after = cursor.after.max(after);
                        }
                    });
                    // More may wait: a receiver that polls on notification polls again.
                    self.runtime.wake(&self.address);
                    return Ok(Some(input));
                }
                Err(MailboxError::Fenced | MailboxError::IdentityImmutable) => {}
                Err(error) => return Err(error),
            }
        }
    }
}

impl super::mailbox::MailboxCacheDrainer for MessagingRuntime {
    fn drain(&self, scope: uuid::Uuid) {
        self.stop_scope(scope);
        self.wake.lock().retain(|_, cursor| cursor.scope != scope);
        self.inboxes.lock().retain(|_, (registered, _, sender)| {
            if *registered == scope {
                let _ = sender.try_send(());
                false
            } else {
                true
            }
        });
    }
}
