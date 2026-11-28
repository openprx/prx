//! Durable batch membership; no execution authority is reconstructed from it.
use super::{BatchMember, BatchRoster};
use crate::memory::{MemoryFabric, MemoryVisibility, MessageEventScope};
use crate::security::runtime_key::{DecisionKey, KeyDomain};
use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum DispatchState {
    Started,
    Rejected,
    Unknown,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Member {
    run_id: String,
    task: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OrdinarySource {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    partition: Option<crate::memory::AgentPartition>,
    parent_run: String,
    parent_session: String,
    config_generation: u64,
    config_revision: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fields {
    version: u8,
    workspace: String,
    owner: String,
    batch: String,
    // Always empty: kept in the sealed v2 encoding (byte-identical seals).
    parent_decision: String,
    parent_digest: String,
    ordinary_source: OrdinarySource,
    members: Vec<Member>,
    // None means dispatch did not finish recording. Unknown members remain in
    // the roster; only explicit pre-launch rejections are excluded.
    dispatched: Option<Vec<DispatchState>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Signed {
    fields: Fields,
    seal: [u8; 32],
}

const BATCH_SEAL_LABEL: &[u8] = b"child-batch-journal-v1";

/// The batch journal seal: `StateFingerprint` over
/// `["child-batch-journal-v1", serde_json::to_vec(&Fields)]` (struct order).
fn seal_fields(key: &DecisionKey, fields: &Fields) -> anyhow::Result<[u8; 32]> {
    Ok(key.hmac(
        KeyDomain::StateFingerprint,
        &[BATCH_SEAL_LABEL, &serde_json::to_vec(fields)?],
    ))
}

/// Golden-vector access to the production batch seal of a v2 ordinary plan.
#[cfg(test)]
pub(crate) struct GoldenPlan<'a> {
    pub(crate) workspace: &'a str,
    pub(crate) owner: &'a str,
    pub(crate) batch: &'a str,
    pub(crate) parent_run: &'a str,
    pub(crate) parent_session: &'a str,
    pub(crate) config_generation: u64,
    pub(crate) config_revision: &'a str,
    pub(crate) members: &'a [(&'a str, &'a str)],
}

#[cfg(test)]
pub(crate) fn golden_plan_seal(key: &DecisionKey, plan: &GoldenPlan<'_>) -> anyhow::Result<[u8; 32]> {
    let fields = Fields {
        version: 2,
        workspace: plan.workspace.to_owned(),
        owner: plan.owner.to_owned(),
        batch: plan.batch.to_owned(),
        parent_decision: String::new(),
        parent_digest: String::new(),
        ordinary_source: OrdinarySource {
            partition: None,
            parent_run: plan.parent_run.to_owned(),
            parent_session: plan.parent_session.to_owned(),
            config_generation: plan.config_generation,
            config_revision: plan.config_revision.to_owned(),
        },
        members: plan
            .members
            .iter()
            .map(|(run_id, task)| Member {
                run_id: (*run_id).to_owned(),
                task: (*task).to_owned(),
            })
            .collect(),
        dispatched: None,
    };
    seal_fields(key, &fields)
}

pub(super) struct PreparedBatch {
    fabric: MemoryFabric,
    key: Arc<DecisionKey>,
    fields: Fields,
}

impl PreparedBatch {
    pub(super) async fn prepare_ordinary(
        publication: &crate::runtime::child_source::publication::OrdinaryChildPublication,
        caller: &crate::tools::ToolExecutionContext,
        batch: &str,
        members: &[(String, serde_json::Value)],
    ) -> anyhow::Result<Option<Self>> {
        publication.verify_caller(caller)?;
        let generation = publication.generation();
        if !generation.effective.memory.event_recording_config().enabled {
            return Ok(None);
        }
        let fabric = publication.source_fabric();
        let source = OrdinarySource {
            // The child partition (Named or None), as every run row stores it.
            partition: crate::runtime::child_source::caller_root_partition(caller)?,
            // The batch parent is the run its members name (a child segment
            // spawns as its task run, CR-CI-3).
            parent_run: publication.spawn_run_id().to_owned(),
            parent_session: caller.envelope.session_key.clone(),
            config_generation: generation.id.0,
            config_revision: generation.source_revision.fingerprint_sha256.clone(),
        };
        let key = DecisionKey::from_worker_channel(
            &crate::session_worker::transport_key::TransportSecret::for_launch()?.hmac_key(),
            fabric.workspace_id(),
            batch,
            &source.config_revision,
        )?;
        let fields = Fields {
            version: 2,
            workspace: fabric.workspace_id().to_owned(),
            owner: caller.envelope.resolved_owner_id(),
            batch: batch.to_owned(),
            parent_decision: String::new(),
            parent_digest: String::new(),
            ordinary_source: source,
            members: members
                .iter()
                .map(|(run_id, args)| Member {
                    run_id: run_id.clone(),
                    task: crate::agent::terminal::redact_persisted_text(
                        args.get("task").and_then(serde_json::Value::as_str).unwrap_or_default(),
                    ),
                })
                .collect(),
            dispatched: None,
        };
        let prepared = Self { fabric, key, fields };
        prepared.persist("plan").await?;
        publication.verify_caller(caller)?;
        Ok(Some(prepared))
    }

    pub(super) async fn finish(mut self, dispatched: Vec<DispatchState>) -> anyhow::Result<()> {
        anyhow::ensure!(
            dispatched.len() == self.fields.members.len(),
            "batch dispatch inventory differs from plan"
        );
        self.fields.dispatched = Some(dispatched);
        self.persist("dispatch").await
    }

    async fn persist(&self, phase: &str) -> anyhow::Result<()> {
        let seal = seal_fields(&self.key, &self.fields)?;
        let payload = serde_json::to_string(&Signed {
            fields: self.fields.clone(),
            seal,
        })?;
        let lookup = format!("batch:{}:{phase}", self.fields.batch);
        let event_type = format!("worker.batch.{phase}");
        let event = self
            .fabric
            .record_runtime_event_idempotent(
                {
                    let mut scope = MessageEventScope::new("sessions_spawn", MemoryVisibility::Workspace)
                        .with_owner_id(&self.fields.owner)
                        .with_run_id(&self.fields.batch);
                    scope.session_key = Some(self.fields.ordinary_source.parent_session.clone());
                    scope.parent_run_id = Some(self.fields.ordinary_source.parent_run.clone());
                    scope.parent_session_key = Some(self.fields.ordinary_source.parent_session.clone());
                    scope.agent_partition = self.fields.ordinary_source.partition.clone();
                    scope
                },
                &event_type,
                "worker batch membership",
                Some(payload.clone()),
                lookup.clone(),
            )
            .await?;
        anyhow::ensure!(
            event.id > 0
                && event.raw_payload_json.as_deref() == Some(payload.as_str())
                && event.idempotency_key.as_deref() == Some(lookup.as_str())
                && event.owner_id.as_deref() == Some(self.fields.owner.as_str())
                && event.workspace_id == self.fields.workspace
                && event.event_type == event_type,
            "batch journal receipt differs from plan"
        );
        let stored = self
            .fabric
            .memory()
            .find_owned_message_event(&self.fields.workspace, &self.fields.owner, &event.event_id)
            .await?
            .context("batch journal is not durable")?;
        anyhow::ensure!(
            serde_json::to_value(&stored)? == serde_json::to_value(&event)?,
            "batch journal readback differs"
        );
        verify(&stored, &self.fields.workspace, &self.fields.batch, phase, &self.key)?;
        Ok(())
    }
}

pub(super) async fn read(
    fabric: &MemoryFabric,
    workspace: &std::path::Path,
    batch: &str,
    owners: &crate::tools::sessions_read_model::RunOwnerScope,
) -> anyhow::Result<Option<BatchRoster>> {
    anyhow::ensure!(
        fabric.workspace_id() == workspace.to_string_lossy(),
        "batch lookup workspace differs"
    );
    let memory = fabric.memory();
    let lookup = format!("batch:{batch}:plan");
    let Some(plan) = memory
        .find_message_event_by_idempotency_key(fabric.workspace_id(), &lookup)
        .await?
    else {
        tracing::debug!("batch journal: no plan row under the batch key");
        return Ok(None);
    };
    let parsed: Signed = serde_json::from_str(plan.raw_payload_json.as_deref().context("batch payload missing")?)?;
    let key = DecisionKey::from_worker_channel(
        &crate::session_worker::transport_key::TransportSecret::existing()?.hmac_key(),
        fabric.workspace_id(),
        batch,
        &parsed.fields.ordinary_source.config_revision,
    )?;
    let plan_fields = verify(&plan, fabric.workspace_id(), batch, "plan", &key)?;
    if !owners.admits(plan.owner_id.as_deref(), plan_fields.ordinary_source.partition.as_ref()) {
        tracing::debug!("batch journal: plan row exists but is not admitted to the caller scope");
        return Ok(None);
    }

    anyhow::ensure!(
        plan_fields.dispatched.is_none(),
        "batch plan contains a dispatch result"
    );
    let dispatched = if let Some(event) = memory
        .find_owned_message_event_by_idempotency_key(
            fabric.workspace_id(),
            &plan_fields.owner,
            &format!("batch:{batch}:dispatch"),
        )
        .await?
    {
        let mut fields = verify(&event, fabric.workspace_id(), batch, "dispatch", &key)?;
        let result = fields.dispatched.take().context("batch dispatch result missing")?;
        anyhow::ensure!(
            serde_json::to_value(&fields)? == serde_json::to_value(&plan_fields)?
                && result.len() == fields.members.len(),
            "batch dispatch differs from signed plan"
        );
        Some(result)
    } else {
        None
    };
    Ok(Some(BatchRoster {
        batch_id: batch.to_owned(),
        owner_id: Some(plan_fields.owner),
        agent_partition: plan_fields.ordinary_source.partition,
        parent_session: Some(plan_fields.ordinary_source.parent_session),
        members: plan_fields
            .members
            .into_iter()
            .enumerate()
            .filter(|(index, _)| {
                dispatched.as_ref().is_none_or(|states| {
                    states
                        .get(*index)
                        .is_some_and(|state| *state != DispatchState::Rejected)
                })
            })
            .map(|(_, member)| BatchMember {
                run_id: member.run_id,
                task: member.task,
            })
            .collect(),
    }))
}

/// The batch whose durable plan names `run`, among the plans `owner` wrote,
/// or `None` when no visible batch holds it. A candidate is accepted only
/// after [`read`] has verified its seal and admitted it to `owners`.
pub(super) async fn batch_of_run(
    fabric: &MemoryFabric,
    owner: &str,
    run: &str,
    owners: &crate::tools::sessions_read_model::RunOwnerScope,
) -> anyhow::Result<Option<String>> {
    // The listing accepts 1..=100 rows per page (`list_owned_message_events_by_type_impl`
    // in the sqlite store, mirrored by the postgres store); it exports no constant.
    const PAGE: usize = 100;
    const MAX_PAGES: usize = 16;
    // The listing also requires a non-empty workspace, owner and type and a
    // non-negative cursor: the workspace is the fabric's, the type is the
    // constant below, the cursor starts at 0 and only grows, and an empty owner
    // is refused here as "no batch" rather than as a listing error.
    if owner.is_empty() {
        return Ok(None);
    }
    let mut after = 0;
    for _ in 0..MAX_PAGES {
        let page = fabric
            .memory()
            .list_owned_message_events_by_type(fabric.workspace_id(), owner, "worker.batch.plan", after, PAGE)
            .await?;
        for event in &page {
            after = after.max(event.id);
            let Some(batch) = event
                .idempotency_key
                .as_deref()
                .and_then(|key| key.strip_prefix("batch:"))
                .and_then(|key| key.strip_suffix(":plan"))
            else {
                continue;
            };
            // Cheap unauthenticated filter; the sealed read below decides.
            let names_run = event
                .raw_payload_json
                .as_deref()
                .and_then(|payload| serde_json::from_str::<serde_json::Value>(payload).ok())
                .and_then(|payload| {
                    payload
                        .pointer("/fields/members")
                        .and_then(serde_json::Value::as_array)
                        .map(|members| {
                            members
                                .iter()
                                .any(|member| member.get("run_id").and_then(serde_json::Value::as_str) == Some(run))
                        })
                })
                .unwrap_or(false);
            if !names_run {
                continue;
            }
            let roster = read(fabric, std::path::Path::new(fabric.workspace_id()), batch, owners).await?;
            if roster.is_some_and(|roster| roster.members.iter().any(|member| member.run_id == run)) {
                return Ok(Some(batch.to_owned()));
            }
        }
        if page.len() < PAGE {
            break;
        }
    }
    Ok(None)
}

fn verify(
    event: &crate::memory::MessageEvent,
    workspace: &str,
    batch: &str,
    phase: &str,
    key: &DecisionKey,
) -> anyhow::Result<Fields> {
    let signed: Signed = serde_json::from_str(event.raw_payload_json.as_deref().context("batch payload missing")?)?;
    anyhow::ensure!(
        key.verify_hmac(
            KeyDomain::StateFingerprint,
            &[BATCH_SEAL_LABEL, &serde_json::to_vec(&signed.fields)?],
            &signed.seal
        ),
        "batch journal signature invalid"
    );
    let fields = signed.fields;
    anyhow::ensure!(
        fields.version == 2
            && fields.parent_decision.is_empty()
            && fields.parent_digest.is_empty()
            && !fields.ordinary_source.parent_run.is_empty()
            && !fields.ordinary_source.parent_session.is_empty()
            && !fields.ordinary_source.config_revision.is_empty()
            && fields.workspace == workspace
            && fields.batch == batch
            && !fields.owner.is_empty()
            && event.id > 0
            && event.workspace_id == workspace
            && event.owner_id.as_deref() == Some(fields.owner.as_str())
            && event.run_id.as_deref() == Some(batch)
            && event.source == crate::memory::MessageEventSource::SessionsSpawn
            && event.role == "event"
            && event.visibility == MemoryVisibility::Workspace
            && event.event_type == format!("worker.batch.{phase}")
            && event.idempotency_key.as_deref() == Some(format!("batch:{batch}:{phase}").as_str()),
        "batch journal scope differs"
    );
    let mut ids = std::collections::HashSet::new();
    for member in &fields.members {
        anyhow::ensure!(
            uuid::Uuid::parse_str(&member.run_id)?.to_string() == member.run_id && ids.insert(&member.run_id),
            "batch member identity is invalid or duplicated"
        );
    }
    Ok(fields)
}

/// Validate read-only ordinary membership against the authenticated parent
/// lineage. A durable decision roster cannot be substituted for this source.
pub(super) async fn verify_ordinary_member(
    fabric: &MemoryFabric,
    batch: &str,
    owner: &str,
    parent_run: &str,
    parent_session: &str,
    run: &str,
) -> anyhow::Result<()> {
    let lookup = format!("batch:{batch}:plan");
    let event = fabric
        .memory()
        .find_owned_message_event_by_idempotency_key(fabric.workspace_id(), owner, &lookup)
        .await?
        .context("ordinary batch plan missing")?;
    let parsed: Signed = serde_json::from_str(
        event
            .raw_payload_json
            .as_deref()
            .context("ordinary batch payload missing")?,
    )?;
    let source = &parsed.fields.ordinary_source;
    let key = DecisionKey::from_worker_channel(
        &crate::session_worker::transport_key::TransportSecret::existing()?.hmac_key(),
        fabric.workspace_id(),
        batch,
        &source.config_revision,
    )?;
    let fields = verify(&event, fabric.workspace_id(), batch, "plan", &key)?;
    let source = &fields.ordinary_source;
    anyhow::ensure!(
        fields.owner == owner
            && source.parent_run == parent_run
            && source.parent_session == parent_session
            && fields.members.iter().any(|member| member.run_id == run),
        "ordinary worker differs from batch parent or membership"
    );
    let roster = read(
        fabric,
        std::path::Path::new(fabric.workspace_id()),
        batch,
        &crate::tools::sessions_read_model::RunOwnerScope::Isolated(Some(owner.to_owned())),
    )
    .await?
    .context("ordinary batch roster missing")?;
    anyhow::ensure!(
        roster.members.iter().any(|member| member.run_id == run),
        "ordinary worker was rejected by batch dispatch"
    );
    Ok(())
}
