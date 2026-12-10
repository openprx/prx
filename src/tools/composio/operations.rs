//! Domain types, slug normalizers, and Composio v3/v2 API workflows.

use super::ComposioTool;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Version tag requested against Composio v3 tool discovery and execution routes.
pub(super) const LATEST_TOOLKIT_VERSION: &str = "latest";

/// Public representation of a discoverable Composio action or tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComposioAction {
    pub name: String,
    #[serde(rename = "appName")]
    pub app_name: Option<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub enabled: bool,
}

/// OAuth initiation link and optional pre-allocated connected account identifier.
#[derive(Debug, Clone)]
pub struct ComposioConnectionLink {
    pub redirect_url: String,
    pub connected_account_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct V2ActionListEnvelope {
    #[serde(default)]
    pub(super) items: Vec<ComposioAction>,
}

#[derive(Debug, Deserialize)]
pub(super) struct V3ToolListEnvelope {
    #[serde(default)]
    pub(super) items: Vec<V3ToolDescriptor>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct V3ToolDescriptor {
    #[serde(default)]
    pub(super) slug: Option<String>,
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(default)]
    pub(super) description: Option<String>,
    #[serde(rename = "appName", default)]
    pub(super) legacy_app_name: Option<String>,
    #[serde(default)]
    pub(super) toolkit: Option<ToolkitSummary>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ToolkitSummary {
    #[serde(default)]
    pub(super) slug: Option<String>,
    #[serde(default)]
    pub(super) name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ConnectedAccountListEnvelope {
    #[serde(default)]
    items: Vec<ConnectedAccountRecord>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ConnectedAccountRecord {
    pub(super) id: String,
    #[serde(default)]
    pub(super) status: String,
    #[serde(default)]
    pub(super) toolkit: Option<ToolkitSummary>,
}

impl ConnectedAccountRecord {
    pub(super) fn can_execute(&self) -> bool {
        ["ACTIVE", "INITIALIZING", "INITIATED"]
            .iter()
            .any(|candidate| self.status.eq_ignore_ascii_case(candidate))
    }

    pub(super) fn toolkit_label(&self) -> Option<&str> {
        self.toolkit
            .as_ref()
            .and_then(|tk| tk.slug.as_deref().or(tk.name.as_deref()))
    }
}

#[derive(Debug, Deserialize)]
struct AuthConfigListEnvelope {
    #[serde(default)]
    items: Vec<AuthConfigRecord>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct AuthConfigRecord {
    pub(super) id: String,
    #[serde(default)]
    pub(super) status: Option<String>,
    #[serde(default)]
    pub(super) enabled: Option<bool>,
}

impl AuthConfigRecord {
    pub(super) fn is_active(&self) -> bool {
        self.enabled.unwrap_or(false)
            || self
                .status
                .as_deref()
                .is_some_and(|label| label.eq_ignore_ascii_case("enabled"))
    }
}

/// Normalize an entity identifier, defaulting blank values to `"default"`.
pub(super) fn canonical_entity_id(raw: Option<&str>) -> String {
    raw.map(str::trim)
        .filter(|val| !val.is_empty())
        .map_or_else(|| "default".to_owned(), str::to_owned)
}

/// Convert a v2 or v3 action identifier into a lowercase hyphenated v3 tool slug.
pub(super) fn to_v3_tool_slug(identifier: &str) -> String {
    identifier.trim().replace('_', "-").to_ascii_lowercase()
}

/// Convert a tool identifier into an uppercase underscored v2 action code.
pub(super) fn to_v2_action_code(identifier: &str) -> String {
    identifier.trim().replace('-', "_").to_ascii_uppercase()
}

/// Normalize a toolkit/application name into a clean hyphenated slug.
pub(super) fn canonical_toolkit_slug(app_name: &str) -> String {
    app_name
        .trim()
        .replace('_', "-")
        .to_ascii_lowercase()
        .split('-')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

/// Infer the leading toolkit slug from an action identifier such as `gmail-send-email`
/// or `GMAIL_SEND_EMAIL`.
pub(super) fn infer_toolkit_from_identifier(identifier: &str) -> Option<String> {
    let trimmed = identifier.trim();
    let prefix = if let Some((head, _)) = trimmed.split_once('-') {
        head
    } else if let Some((head, _)) = trimmed.split_once('_') {
        head
    } else {
        return None;
    };
    let normalized = canonical_toolkit_slug(prefix);
    (!normalized.is_empty()).then_some(normalized)
}

pub(super) fn account_cache_slot_key(toolkit_slug: &str, entity_id: &str) -> String {
    format!(
        "{}::{}",
        canonical_entity_id(Some(entity_id)),
        canonical_toolkit_slug(toolkit_slug)
    )
}

pub(super) fn convert_v3_tools(entries: Vec<V3ToolDescriptor>) -> Vec<ComposioAction> {
    entries
        .into_iter()
        .filter_map(|entry| {
            let identifier = entry.slug.or_else(|| entry.name.clone())?;
            let toolkit_name = entry
                .toolkit
                .as_ref()
                .and_then(|tk| tk.slug.clone().or_else(|| tk.name.clone()))
                .or(entry.legacy_app_name);
            let summary = entry.description.or(entry.name);
            Some(ComposioAction {
                name: identifier,
                app_name: toolkit_name,
                description: summary,
                enabled: true,
            })
        })
        .collect()
}

pub(super) fn read_oauth_redirect_url(payload: &Value) -> Option<String> {
    [
        payload.get("redirect_url"),
        payload.get("redirectUrl"),
        payload.pointer("/data/redirect_url"),
        payload.pointer("/data/redirectUrl"),
    ]
    .into_iter()
    .flatten()
    .find_map(Value::as_str)
    .map(str::to_owned)
}

pub(super) fn read_connected_account_id(payload: &Value) -> Option<String> {
    [
        payload.get("connected_account_id"),
        payload.get("connectedAccountId"),
        payload.pointer("/data/connected_account_id"),
        payload.pointer("/data/connectedAccountId"),
    ]
    .into_iter()
    .flatten()
    .find_map(Value::as_str)
    .map(str::to_owned)
}

pub(super) fn format_missing_account_guidance(
    toolkit_hint: Option<&str>,
    entity_id: Option<&str>,
    resolved_account: Option<&str>,
) -> String {
    if resolved_account.is_some() {
        return String::new();
    }
    let Some(entity) = entity_id else {
        return String::new();
    };
    toolkit_hint.map_or_else(
        || format!(" Hint: call action='list_accounts' with entity_id='{entity}' to inspect connected_account_id."),
        |toolkit| {
            format!(
                " Hint: call action='list_accounts' with app='{toolkit}' and entity_id='{entity}' to inspect connected_account_id."
            )
        },
    )
}

pub(super) fn v3_tools_query_params(app_filter: Option<&str>) -> Vec<(String, String)> {
    let mut pairs = vec![
        ("limit".to_owned(), "200".to_owned()),
        ("toolkit_versions".to_owned(), LATEST_TOOLKIT_VERSION.to_owned()),
    ];
    if let Some(toolkit) = app_filter.map(str::trim).filter(|val| !val.is_empty()) {
        pairs.push(("toolkits".to_owned(), toolkit.to_owned()));
        pairs.push(("toolkit_slug".to_owned(), toolkit.to_owned()));
    }
    pairs
}

pub(super) fn v3_execute_payload(arguments: Value, entity_id: Option<&str>, account_id: Option<&str>) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("arguments".to_owned(), arguments);
    map.insert("version".to_owned(), Value::String(LATEST_TOOLKIT_VERSION.to_owned()));
    if let Some(user) = entity_id.map(str::trim).filter(|val| !val.is_empty()) {
        map.insert("user_id".to_owned(), Value::String(user.to_owned()));
    }
    if let Some(acct) = account_id.map(str::trim).filter(|val| !val.is_empty()) {
        map.insert("connected_account_id".to_owned(), Value::String(acct.to_owned()));
    }
    Value::Object(map)
}

impl ComposioTool {
    /// Discover available Composio actions, trying the v3 tools catalogue first and
    /// falling back to the legacy v2 actions endpoint on error.
    pub async fn list_actions(&self, app_name: Option<&str>) -> anyhow::Result<Vec<ComposioAction>> {
        let query = v3_tools_query_params(app_name);
        match self
            .transport
            .get_json::<V3ToolListEnvelope>("/api/v3/tools", &query, "Composio v3 tools listing")
            .await
        {
            Ok(envelope) => Ok(convert_v3_tools(envelope.items)),
            Err(v3_failure) => {
                let mut v2_query = Vec::new();
                if let Some(app) = app_name.map(str::trim).filter(|val| !val.is_empty()) {
                    v2_query.push(("appNames".to_owned(), app.to_owned()));
                }
                match self
                    .transport
                    .get_json::<V2ActionListEnvelope>("/api/v2/actions", &v2_query, "Composio v2 actions listing")
                    .await
                {
                    Ok(envelope) => Ok(envelope.items),
                    Err(v2_failure) => anyhow::bail!(
                        "Composio action discovery failed on v3 ({v3_failure}) and v2 fallback ({v2_failure})"
                    ),
                }
            }
        }
    }

    pub(super) async fn fetch_connected_accounts(
        &self,
        app_name: Option<&str>,
        entity_id: Option<&str>,
    ) -> anyhow::Result<Vec<ConnectedAccountRecord>> {
        let mut query = vec![
            ("limit".to_owned(), "50".to_owned()),
            ("order_by".to_owned(), "updated_at".to_owned()),
            ("order_direction".to_owned(), "desc".to_owned()),
            ("statuses".to_owned(), "INITIALIZING".to_owned()),
            ("statuses".to_owned(), "ACTIVE".to_owned()),
            ("statuses".to_owned(), "INITIATED".to_owned()),
        ];
        if let Some(toolkit) = app_name.map(canonical_toolkit_slug).filter(|s| !s.is_empty()) {
            query.push(("toolkit_slugs".to_owned(), toolkit));
        }
        if let Some(user) = entity_id.map(str::trim).filter(|s| !s.is_empty()) {
            query.push(("user_ids".to_owned(), user.to_owned()));
        }

        let envelope: ConnectedAccountListEnvelope = self
            .transport
            .get_json("/api/v3/connected_accounts", &query, "Composio v3 connected_accounts")
            .await?;
        Ok(envelope.items)
    }

    pub(super) fn remember_connected_account(&self, toolkit: &str, entity_id: &str, account_id: &str) {
        let slot = account_cache_slot_key(toolkit, entity_id);
        self.account_cache.write().insert(slot, account_id.to_owned());
    }

    pub(super) fn lookup_cached_account(&self, toolkit: &str, entity_id: &str) -> Option<String> {
        let slot = account_cache_slot_key(toolkit, entity_id);
        self.account_cache.read().get(&slot).cloned()
    }

    async fn resolve_default_account(
        &self,
        toolkit_hint: Option<&str>,
        entity_id: Option<&str>,
    ) -> anyhow::Result<Option<String>> {
        let Some(toolkit) = toolkit_hint.map(canonical_toolkit_slug).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let Some(raw_entity) = entity_id else {
            return Ok(None);
        };
        let entity = canonical_entity_id(Some(raw_entity));

        if let Some(cached) = self.lookup_cached_account(&toolkit, &entity) {
            return Ok(Some(cached));
        }

        let accounts = self.fetch_connected_accounts(Some(&toolkit), Some(&entity)).await?;
        let Some(chosen) = accounts.into_iter().find(ConnectedAccountRecord::can_execute) else {
            return Ok(None);
        };

        self.remember_connected_account(&toolkit, &entity, &chosen.id);
        Ok(Some(chosen.id))
    }

    /// Execute a named Composio tool/action with optional account auto-resolution
    /// and v3-to-v2 endpoint fallback.
    pub async fn execute_action(
        &self,
        action_name: &str,
        app_name_hint: Option<&str>,
        params: Value,
        entity_id: Option<&str>,
        connected_account_ref: Option<&str>,
    ) -> anyhow::Result<Value> {
        let v3_slug = to_v3_tool_slug(action_name);
        let toolkit_hint = app_name_hint
            .map(canonical_toolkit_slug)
            .filter(|s| !s.is_empty())
            .or_else(|| infer_toolkit_from_identifier(action_name));
        let clean_entity = entity_id.map(|e| canonical_entity_id(Some(e)));

        let explicit_account = connected_account_ref
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let effective_account = match explicit_account {
            Some(explicit) => Some(explicit),
            None => self.resolve_default_account(toolkit_hint.as_deref(), entity_id).await?,
        };

        let v3_path = format!("/api/v3/tools/execute/{v3_slug}");
        let v3_body = v3_execute_payload(params.clone(), entity_id, effective_account.as_deref());

        match self
            .transport
            .post_json::<Value>(&v3_path, &v3_body, "Composio v3 tool execute")
            .await
        {
            Ok(outcome) => Ok(outcome),
            Err(v3_err) => {
                let mut candidates = vec![action_name.trim().to_owned()];
                let legacy_code = to_v2_action_code(action_name);
                if !legacy_code.is_empty() && !candidates.contains(&legacy_code) {
                    candidates.push(legacy_code);
                }

                let mut fallback_failures = Vec::new();
                for candidate in candidates {
                    let v2_path = format!("/api/v2/actions/{candidate}/execute");
                    let mut v2_map = serde_json::Map::new();
                    v2_map.insert("input".to_owned(), params.clone());
                    if let Some(user) = entity_id.map(str::trim).filter(|s| !s.is_empty()) {
                        v2_map.insert("entityId".to_owned(), Value::String(user.to_owned()));
                    }
                    let v2_body = Value::Object(v2_map);

                    match self
                        .transport
                        .post_json::<Value>(&v2_path, &v2_body, "Composio v2 action execute")
                        .await
                    {
                        Ok(outcome) => return Ok(outcome),
                        Err(err) => fallback_failures.push(format!("{candidate}: {err}")),
                    }
                }

                let guidance = format_missing_account_guidance(
                    toolkit_hint.as_deref(),
                    clean_entity.as_deref(),
                    effective_account.as_deref(),
                );
                anyhow::bail!(
                    "Composio execution failed on v3 ({v3_err}) and v2 fallback ({}){guidance}",
                    fallback_failures.join(" | ")
                );
            }
        }
    }

    /// Initiate an OAuth connection link via Composio v3 (with v2 fallback when `app_name` is given).
    pub async fn get_connection_url(
        &self,
        app_name: Option<&str>,
        auth_config_id: Option<&str>,
        entity_id: &str,
    ) -> anyhow::Result<ComposioConnectionLink> {
        match self.initiate_v3_link(app_name, auth_config_id, entity_id).await {
            Ok(link) => Ok(link),
            Err(v3_err) => {
                let Some(toolkit) = app_name.map(str::trim).filter(|s| !s.is_empty()) else {
                    anyhow::bail!("Composio v3 link creation failed ({v3_err}) and v2 fallback requires 'app'");
                };
                match self.initiate_v2_link(toolkit, entity_id).await {
                    Ok(link) => Ok(link),
                    Err(v2_err) => {
                        anyhow::bail!("Composio OAuth link creation failed on v3 ({v3_err}) and v2 ({v2_err})")
                    }
                }
            }
        }
    }

    async fn initiate_v3_link(
        &self,
        app_name: Option<&str>,
        auth_config_id: Option<&str>,
        entity_id: &str,
    ) -> anyhow::Result<ComposioConnectionLink> {
        let resolved_cfg_id = match auth_config_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(explicit_id) => explicit_id.to_owned(),
            None => {
                let toolkit = app_name
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| anyhow::anyhow!("v3 connect requires either 'app' or 'auth_config_id'"))?;
                self.lookup_preferred_auth_config(toolkit).await?
            }
        };

        let payload = json!({
            "auth_config_id": resolved_cfg_id,
            "user_id": entity_id,
        });
        let doc: Value = self
            .transport
            .post_json("/api/v3/connected_accounts/link", &payload, "Composio v3 connect link")
            .await?;
        let redirect_url = read_oauth_redirect_url(&doc)
            .ok_or_else(|| anyhow::anyhow!("Composio v3 connect response omitted redirect_url"))?;
        Ok(ComposioConnectionLink {
            redirect_url,
            connected_account_id: read_connected_account_id(&doc),
        })
    }

    async fn initiate_v2_link(&self, app_name: &str, entity_id: &str) -> anyhow::Result<ComposioConnectionLink> {
        let payload = json!({
            "integrationId": app_name,
            "entityId": entity_id,
        });
        let doc: Value = self
            .transport
            .post_json("/api/v2/connectedAccounts", &payload, "Composio v2 connect link")
            .await?;
        let redirect_url = read_oauth_redirect_url(&doc)
            .ok_or_else(|| anyhow::anyhow!("Composio v2 connect response omitted redirectUrl"))?;
        Ok(ComposioConnectionLink {
            redirect_url,
            connected_account_id: read_connected_account_id(&doc),
        })
    }

    async fn lookup_preferred_auth_config(&self, toolkit_slug: &str) -> anyhow::Result<String> {
        let query = vec![
            ("toolkit_slug".to_owned(), toolkit_slug.to_owned()),
            ("show_disabled".to_owned(), "true".to_owned()),
            ("limit".to_owned(), "25".to_owned()),
        ];
        let envelope: AuthConfigListEnvelope = self
            .transport
            .get_json("/api/v3/auth_configs", &query, "Composio v3 auth_configs")
            .await?;

        let selected = envelope
            .items
            .iter()
            .find(|cfg| cfg.is_active())
            .or_else(|| envelope.items.first())
            .ok_or_else(|| anyhow::anyhow!("no auth_config registered in Composio for toolkit '{toolkit_slug}'"))?;
        Ok(selected.id.clone())
    }
}
