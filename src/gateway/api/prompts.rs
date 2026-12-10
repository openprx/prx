//! Workspace prompt library.
use super::{AppState, authorize_operator_mutation};
use crate::security::policy::ResourceRiskLevel;
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    path::Path as FsPath,
};

pub(super) type ApiError = (StatusCode, Json<Value>);
pub(super) fn error(status: StatusCode, message: &str) -> ApiError {
    (status, Json(json!({"error": message})))
}
fn storage_error() -> ApiError {
    error(StatusCode::INTERNAL_SERVER_ERROR, "Prompt storage unavailable")
}
static LOCK: Mutex<()> = Mutex::new(());
const MAX_STORE: usize = 8 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct PromptInput {
    pub(super) slug: String,
    pub(super) title: String,
    #[serde(default)]
    pub(super) description: String,
    pub(super) content: String,
    #[serde(default)]
    pub(super) tags: Vec<String>,
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Prompt {
    #[serde(flatten)]
    pub(super) input: PromptInput,
    pub(super) updated_at: String,
}
fn valid_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 80
        && s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}
fn validate(input: &PromptInput) -> Result<(), ApiError> {
    if !valid_slug(&input.slug)
        || input.title.trim().is_empty()
        || input.title.len() > 200
        || input.description.len() > 2000
        || input.content.len() > 128 * 1024
        || input.tags.len() > 32
        || input.tags.iter().any(|tag| tag.trim().is_empty() || tag.len() > 80)
    {
        return Err(error(StatusCode::BAD_REQUEST, "Invalid prompt fields"));
    }
    Ok(())
}
fn read(path: &FsPath) -> Result<Vec<Prompt>, ApiError> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(storage_error()),
    };
    let metadata = file.metadata().map_err(|_| storage_error())?;
    if !metadata.is_file() {
        return Err(storage_error());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(storage_error());
        }
    }
    let mut data = Vec::new();
    file.take(MAX_STORE as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|_| storage_error())?;
    if data.len() > MAX_STORE {
        return Err(storage_error());
    }
    serde_json::from_slice(&data).map_err(|_| storage_error())
}
fn persist(path: &FsPath, prompts: &[Prompt]) -> Result<(), ApiError> {
    let data = serde_json::to_vec(prompts).map_err(|_| storage_error())?;
    if data.len() > MAX_STORE {
        return Err(error(StatusCode::PAYLOAD_TOO_LARGE, "Prompt library limit exceeded"));
    }
    let parent = path.parent().ok_or_else(storage_error)?;
    fs::create_dir_all(parent).map_err(|_| storage_error())?;
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|_| storage_error())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|_| storage_error())?;
    }
    temp.write_all(&data)
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|_| storage_error())?;
    temp.persist(path).map_err(|_| storage_error())?;
    Ok(())
}
fn path(state: &AppState) -> std::path::PathBuf {
    crate::auth::state_dir_from_config(&state.config.load_full()).join("console/prompts.json")
}
pub(super) fn read_all(state: &AppState) -> Result<Vec<Prompt>, ApiError> {
    let _lock = LOCK.lock();
    read(&path(state))
}

pub(super) fn validate_input(input: &PromptInput) -> Result<(), ApiError> {
    validate(input)
}

pub(super) fn upsert_many(state: &AppState, inputs: Vec<PromptInput>) -> Result<usize, ApiError> {
    for input in &inputs {
        validate(input)?;
    }
    let _lock = LOCK.lock();
    let p = path(state);
    let mut prompts = read(&p)?;
    let now = chrono::Utc::now().to_rfc3339();
    for input in inputs {
        let prompt = Prompt {
            input,
            updated_at: now.clone(),
        };
        if let Some(existing) = prompts.iter_mut().find(|item| item.input.slug == prompt.input.slug) {
            *existing = prompt;
        } else {
            prompts.push(prompt);
        }
    }
    persist(&p, &prompts)?;
    Ok(prompts.len())
}

pub(super) async fn list(State(state): State<AppState>) -> Result<Json<Vec<Prompt>>, ApiError> {
    let _lock = LOCK.lock();
    Ok(Json(read(&path(&state))?))
}
fn save(state: &AppState, id: Option<&str>, input: PromptInput) -> Result<Json<Prompt>, ApiError> {
    authorize_operator_mutation(state, "gateway_api:prompts:write", ResourceRiskLevel::Low)?;
    validate(&input)?;
    if id.is_some_and(|id| id != input.slug) {
        return Err(error(StatusCode::BAD_REQUEST, "Prompt slug cannot change"));
    }
    let _lock = LOCK.lock();
    let path = path(state);
    let mut prompts = read(&path)?;
    let index = prompts.iter().position(|p| p.input.slug == input.slug);
    let prompt = Prompt {
        input,
        updated_at: chrono::Utc::now().to_rfc3339(),
    };
    match (id, index) {
        (None, Some(_)) => return Err(error(StatusCode::CONFLICT, "Prompt already exists")),
        (Some(_), None) => return Err(error(StatusCode::NOT_FOUND, "Prompt not found")),
        (_, Some(i)) => *prompts.get_mut(i).ok_or_else(storage_error)? = prompt.clone(),
        _ => prompts.push(prompt.clone()),
    }
    persist(&path, &prompts)?;
    Ok(Json(prompt))
}
pub(super) async fn create(
    State(state): State<AppState>,
    Json(input): Json<PromptInput>,
) -> Result<Json<Prompt>, ApiError> {
    save(&state, None, input)
}
pub(super) async fn update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<PromptInput>,
) -> Result<Json<Prompt>, ApiError> {
    save(&state, Some(&id), input)
}
pub(super) async fn remove(State(state): State<AppState>, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    authorize_operator_mutation(&state, "gateway_api:prompts:delete", ResourceRiskLevel::Low)?;
    if !valid_slug(&id) {
        return Err(error(StatusCode::BAD_REQUEST, "Invalid prompt slug"));
    }
    let _lock = LOCK.lock();
    let path = path(&state);
    let mut prompts = read(&path)?;
    let count = prompts.len();
    prompts.retain(|p| p.input.slug != id);
    if prompts.len() == count {
        return Err(error(StatusCode::NOT_FOUND, "Prompt not found"));
    }
    persist(&path, &prompts)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::super::test_support::serve_config;
    use super::*;
    use reqwest::Method;
    #[tokio::test]
    async fn crud_and_auth() {
        let served = serve_config(|_| {}).await;
        let route = "/api/prompts";
        let item = json!({"slug":"review","title":"Review","content":"Review this text","tags":["writing"]});
        assert_eq!(served.call_anonymous(Method::GET, route, None).await.0, 401);
        assert_eq!(
            served.call_anonymous(Method::POST, route, Some(item.clone())).await.0,
            401
        );
        assert_eq!(served.call(Method::GET, route, None).await, (200, "[]".into()));
        assert_eq!(served.call(Method::POST, route, Some(item.clone())).await.0, 200);
        assert_eq!(served.call(Method::POST, route, Some(item.clone())).await.0, 409);
        let mut updated = item;
        updated
            .as_object_mut()
            .unwrap()
            .insert("title".into(), json!("Updated"));
        let path = "/api/prompts/review";
        assert_eq!(served.call(Method::PUT, path, Some(updated.clone())).await.0, 200);
        let rows: Value = serde_json::from_str(&served.call(Method::GET, route, None).await.1).unwrap();
        assert_eq!(
            rows.get(0).and_then(|row| row.get("title")).and_then(Value::as_str),
            Some("Updated")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(super::path(&served.state)).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(served.call(Method::DELETE, path, None).await.0, 204);
        assert_eq!(served.call(Method::GET, route, None).await, (200, "[]".into()));
        updated
            .as_object_mut()
            .unwrap()
            .insert("slug".into(), json!("../invalid"));
        assert_eq!(served.call(Method::POST, route, Some(updated)).await.0, 400);
    }
    #[tokio::test]
    async fn read_only() {
        let served =
            serve_config(|config| config.autonomy.level = crate::security::policy::AutonomyLevel::ReadOnly).await;
        assert_eq!(served.call(Method::GET, "/api/prompts", None).await.0, 200);
        assert_eq!(
            served
                .call(
                    Method::POST,
                    "/api/prompts",
                    Some(json!({"slug":"review","title":"Review","content":"text"}))
                )
                .await
                .0,
            403
        );
    }
}
