//! The mailbox rule over loaded rows: which user rows are adoption rows of a
//! delivered message and which are the continuation inputs of the turns it
//! woke.
//!
//! This is the in-memory form of the rule the history read applies in SQL
//! (`mailbox_continuation`): a continuation is a user row whose causation
//! names a `prx_mailbox` user row of the same workspace and owner. The rows
//! given are one session's rows, so the session needs no check. NULL owners
//! never match, as in the SQL rule. A delivered message is shown once, as its
//! adoption row; its continuation inputs only anchor the woken runs.

use std::collections::{HashMap, HashSet};

use crate::memory::MessageEvent;

/// Source of an adoption row.
const ADOPTION_SOURCE: &str = "prx_mailbox";
const MESSAGE_EVENT_TYPE: &str = "message.created";

/// The keys of one own user `message.created` row that can take part in the
/// mailbox rule: an adoption row (source `prx_mailbox`) or a row with a
/// causation. Its content is not kept.
#[derive(Debug)]
pub(crate) struct MailboxRowKey {
    id: i64,
    event_id: String,
    workspace_id: String,
    owner_id: Option<String>,
    /// A `prx_mailbox` row: the adoption row of a delivered message.
    adoption: bool,
    causation_event_id: Option<String>,
    /// The row's run id when it is non-empty after trim.
    run_id: Option<String>,
}

impl MailboxRowKey {
    /// The key of a user `message.created` row, or `None` when the row is
    /// neither an adoption row nor caused by another row.
    pub(crate) fn of(event: &MessageEvent) -> Option<Self> {
        let adoption = event.source.as_str() == ADOPTION_SOURCE;
        if !adoption && event.causation_event_id.is_none() {
            return None;
        }
        Some(Self {
            id: event.id,
            event_id: event.event_id.clone(),
            workspace_id: event.workspace_id.clone(),
            owner_id: event.owner_id.clone(),
            adoption,
            causation_event_id: event.causation_event_id.clone(),
            run_id: event.run_id.clone().filter(|run| !run.trim().is_empty()),
        })
    }
}

/// One continuation input of an adoption row.
#[derive(Debug, Clone)]
pub(crate) struct WokenInput {
    pub(crate) id: i64,
    pub(crate) event_id: String,
    /// The woken run, when the row has a non-empty run id.
    pub(crate) run_id: Option<String>,
}

/// The mailbox rows among the keys of one session's rows.
#[derive(Debug, Default)]
pub(crate) struct MailboxRows {
    /// The continuation inputs: rows the history hides behind their adoption row.
    pub(crate) continuations: HashSet<i64>,
    /// Per adoption row id, the distinct runs of its continuations: the runs
    /// of the turns the message woke.
    pub(crate) woken_runs: HashMap<i64, HashSet<String>>,
    /// Per adoption row event id, its continuation inputs, oldest first.
    pub(crate) inputs: HashMap<String, Vec<WokenInput>>,
}

impl MailboxRows {
    /// The run of the first turn the adoption row `adoption_event_id` woke,
    /// `None` while no loaded row woke one.
    pub(crate) fn first_woken_run(&self, adoption_event_id: &str) -> Option<&str> {
        self.inputs
            .get(adoption_event_id)?
            .iter()
            .find_map(|input| input.run_id.as_deref())
    }
}

/// The adoption rows and continuation inputs among `keys` (see the module).
pub(crate) fn mailbox_rows(keys: &[MailboxRowKey]) -> MailboxRows {
    let mut rows = MailboxRows::default();
    let adoptions = keys
        .iter()
        .filter(|key| key.adoption)
        .filter_map(|key| {
            let owner = key.owner_id.as_deref()?;
            rows.woken_runs.insert(key.id, HashSet::new());
            Some(((key.event_id.as_str(), key.workspace_id.as_str(), owner), key.id))
        })
        .collect::<HashMap<_, _>>();
    for key in keys {
        let (Some(causation), Some(owner)) = (key.causation_event_id.as_deref(), key.owner_id.as_deref()) else {
            continue;
        };
        let Some(adoption) = adoptions.get(&(causation, key.workspace_id.as_str(), owner)) else {
            continue;
        };
        rows.continuations.insert(key.id);
        if let (Some(run), Some(runs)) = (key.run_id.as_ref(), rows.woken_runs.get_mut(adoption)) {
            runs.insert(run.clone());
        }
        rows.inputs.entry(causation.to_owned()).or_default().push(WokenInput {
            id: key.id,
            event_id: key.event_id.clone(),
            run_id: key.run_id.clone(),
        });
    }
    for inputs in rows.inputs.values_mut() {
        inputs.sort_by_key(|input| input.id);
    }
    rows
}

/// [`mailbox_rows`] over the user `message.created` rows among `events`, the
/// rows of one session.
pub(crate) fn mailbox_rows_of<'a>(events: impl IntoIterator<Item = &'a MessageEvent>) -> MailboxRows {
    let keys: Vec<MailboxRowKey> = events
        .into_iter()
        .filter(|event| event.role == "user" && event.event_type == MESSAGE_EVENT_TYPE)
        .filter_map(MailboxRowKey::of)
        .collect();
    mailbox_rows(&keys)
}
