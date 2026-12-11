//! `reply_attach`: attach a workspace file to the reply of the current turn.
//!
//! The file is copied when the tool is called, not when the reply is sent, so
//! later changes to it are not sent. The open file is handed to the surface
//! the turn runs on, which copies it (streamed, never whole in memory) and
//! stores the copy until the turn ends: on success the surface sends it after
//! the final reply, on failure or cancel it is erased.
//!
//! The turn comes only from the runtime: the task-local turn scope the channel
//! turn loop sets around its work (`channels::rich_turn::scope`), cross-checked
//! with the trusted `_prx_scope` the execution service authors for every call.
//! The model's arguments never name a turn, a conversation or an account. A
//! surface that takes reply attachments binds a [`ReplyOutputSink`] for each of
//! its live turns; on any other surface the tool answers one sentence and
//! attaches nothing.
//!
//! The tool sets no size, count or type limit; a surface may refuse a file its
//! wire cannot carry ([`OutputRefused`]). The path resolves exactly as
//! `file_read` resolves it at the call's autonomy level.

use super::traits::{Tool, ToolCategory, ToolResult};
use crate::security::SecurityPolicy;
use async_trait::async_trait;
use serde_json::json;
use std::collections::HashMap;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

/// Public tool name.
pub const REPLY_ATTACH_TOOL_NAME: &str = "reply_attach";

/// The answer on a surface that takes no reply attachments.
const NOT_AVAILABLE: &str = "Attachments are not available on this surface; nothing was attached.";

/// MIME type when neither the caller nor the content names one.
const FALLBACK_MIME: &str = "application/octet-stream";

/// Leading bytes read to detect the content type.
const SNIFF_BYTES: u64 = 64 * 1024;

/// One file handed to the current turn's reply.
pub struct OutputFile {
    /// Display name as the caller gave it; the surface makes it safe for its wire.
    pub name: String,
    pub mime: String,
    /// The file, opened by the tool and positioned at its start.
    pub file: std::fs::File,
    /// Its length when it was opened; the copy counts the real length.
    pub size: u64,
}

/// A refusal from the surface whose text goes to the model as it is.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct OutputRefused(pub String);

/// What the surface stored for one output, as reported to the model.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ReplyOutput {
    pub attachment_id: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    /// Lowercase hex SHA-256 of the plain bytes.
    pub sha256: String,
}

/// A live turn that takes reply attachments.
pub trait ReplyOutputSink: Send + Sync {
    /// Store `file` as an output of this turn until the turn ends.
    ///
    /// # Errors
    ///
    /// Returns an error when the turn can no longer take outputs or the file
    /// cannot be stored; [`OutputRefused`] when the surface's wire cannot
    /// carry it.
    fn register(&self, file: OutputFile) -> anyhow::Result<ReplyOutput>;
}

struct BoundSink {
    conversation_id: String,
    sink: Arc<dyn ReplyOutputSink>,
}

/// Sinks of live turns, by the runtime's turn id.
static SINKS: LazyLock<parking_lot::Mutex<HashMap<String, BoundSink>>> = LazyLock::new(Default::default);

/// Let calls made inside `turn_id` (a turn of `conversation_id`) attach to it.
pub fn bind_turn_sink(conversation_id: &str, turn_id: &str, sink: Arc<dyn ReplyOutputSink>) {
    SINKS.lock().insert(
        turn_id.to_owned(),
        BoundSink {
            conversation_id: conversation_id.to_owned(),
            sink,
        },
    );
}

/// End attachment for `turn_id`; later calls inside it get the plain answer.
pub fn unbind_turn_sink(turn_id: &str) {
    SINKS.lock().remove(turn_id);
}

/// The sink of the turn this call runs in, from runtime context only.
fn sink_for_current_call(args: &serde_json::Value) -> Option<Arc<dyn ReplyOutputSink>> {
    let turn = crate::channels::rich_turn::active_turn()?;
    // The execution service writes the call's chat into a trusted scope; a
    // call whose trusted chat is another conversation (a child session run
    // inside the turn's task) is not this turn's.
    let trusted = args
        .get("_prx_scope_vouched")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if trusted {
        let chat = args
            .pointer("/_prx_scope/chat_id")
            .and_then(serde_json::Value::as_str)?;
        if chat != turn.conversation_id {
            return None;
        }
    }
    let sinks = SINKS.lock();
    let bound = sinks.get(&turn.turn_id)?;
    (bound.conversation_id == turn.conversation_id).then(|| Arc::clone(&bound.sink))
}

/// Attach a file to the reply of the current turn.
pub struct ReplyAttachTool {
    security: Arc<SecurityPolicy>,
    working_root: Option<PathBuf>,
}

impl ReplyAttachTool {
    #[must_use]
    pub const fn new(security: Arc<SecurityPolicy>) -> Self {
        Self {
            security,
            working_root: None,
        }
    }

    #[must_use]
    pub fn with_workdir(mut self, root: Option<PathBuf>) -> Self {
        self.working_root = root;
        self
    }

    /// The call's working directory, else the one this tool was built with.
    fn working_root(&self) -> PathBuf {
        crate::context::call::working_dir().unwrap_or_else(|| {
            crate::security::path_policy::effective_root(self.working_root.as_deref(), &self.security).to_path_buf()
        })
    }

    /// `file_read`'s below-Full path policy. The outer error is a policy
    /// refusal; the inner one is a target that does not resolve.
    async fn confine(&self, path: &str) -> Result<std::io::Result<PathBuf>, crate::security::PathRefusalReason> {
        use crate::security::PathRefusalReason;
        let root = &self.working_root();
        self.security.check_path_at(root, path)?;
        let full_path = crate::security::path_policy::resolve_request_path(root, path)
            .map_err(|_| PathRefusalReason::InvalidPath)?;
        let resolved = match tokio::fs::canonicalize(&full_path).await {
            Ok(resolved) => resolved,
            Err(error) => return Ok(Err(error)),
        };
        if !self.security.is_resolved_path_allowed(&resolved) {
            return Err(PathRefusalReason::SymlinkEscape);
        }
        Ok(Ok(resolved))
    }

    /// Resolve `path` as `file_read` does at the call's level.
    async fn resolve(&self, path: &str) -> Result<PathBuf, String> {
        let full = super::effective_autonomy::current() == Some(crate::security::AutonomyLevel::Full)
            && !self.security.evaluation_sandbox;
        let resolved = if full {
            match crate::security::approval_operation::resolve_full_target(&self.working_root(), path).await {
                Ok(full_path) => tokio::fs::canonicalize(&full_path).await,
                Err(error) => Err(error),
            }
        } else {
            match self.confine(path).await {
                Ok(resolved) => resolved,
                Err(reason) => return Err(crate::security::PathRefusal::file(reason, path).to_string()),
            }
        };
        resolved.map_err(|error| format!("Failed to resolve file path: {error}"))
    }
}

const fn failure(error: String) -> ToolResult {
    ToolResult {
        success: false,
        output: String::new(),
        error: Some(error),
    }
}

/// Open `path`, detect its type from its first bytes when `mime` is not
/// given, and rewind it.
fn open_output(path: &Path, name: String, mime: Option<String>) -> std::io::Result<OutputFile> {
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let mime = match mime {
        Some(mime) => mime,
        None => {
            let mut head = Vec::new();
            (&mut file).take(SNIFF_BYTES).read_to_end(&mut head)?;
            file.rewind()?;
            let hint = crate::media::type_id::TypeHint::new().with_file_name(&name);
            crate::media::type_id::resolve(&hint, &head)
                .mime
                .unwrap_or(FALLBACK_MIME)
                .to_owned()
        }
    };
    Ok(OutputFile { name, mime, file, size })
}

fn optional_text<'a>(args: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

#[async_trait]
impl Tool for ReplyAttachTool {
    fn name(&self) -> &str {
        REPLY_ATTACH_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Attach a file to your reply in this conversation. The file is copied when you call this; \
         later changes to it are not sent. It is sent after your final reply when the turn succeeds. \
         On surfaces without reply attachments nothing is attached."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "path": {
                    "type": "string",
                    "description": "File path, relative to the working directory or absolute when policy permits"
                },
                "name": {
                    "type": "string",
                    "description": "Optional display name; defaults to the file's base name"
                },
                "mime": {
                    "type": "string",
                    "description": "Optional MIME type; defaults to the type detected from the content and name"
                }
            },
            "required": ["path"]
        })
    }

    async fn path_precheck(&self, args: &serde_json::Value) -> Result<(), crate::security::PathRefusal> {
        let Some(path) = args.get("path").and_then(serde_json::Value::as_str) else {
            return Ok(());
        };
        self.confine(path)
            .await
            .map(|_| ())
            .map_err(|reason| crate::security::PathRefusal::file(reason, path))
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        let Some(sink) = sink_for_current_call(&args) else {
            return Ok(ToolResult {
                success: true,
                output: NOT_AVAILABLE.to_owned(),
                error: None,
            });
        };
        let path = args
            .get("path")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("Missing 'path' parameter"))?;
        let resolved = match self.resolve(path).await {
            Ok(resolved) => resolved,
            Err(error) => return Ok(failure(error)),
        };
        let name = optional_text(&args, "name").map_or_else(
            || {
                resolved
                    .file_name()
                    .map_or_else(|| "attachment".to_owned(), |name| name.to_string_lossy().into_owned())
            },
            str::to_owned,
        );
        let mime = optional_text(&args, "mime").map(str::to_owned);
        // Opening, sniffing and copying are blocking work on files of any size.
        let stored = tokio::task::spawn_blocking(move || {
            let file = open_output(&resolved, name, mime).map_err(|error| format!("Failed to read file: {error}"))?;
            sink.register(file).map_err(|error| {
                error.downcast_ref::<OutputRefused>().map_or_else(
                    || format!("The attachment was not registered: {error}"),
                    |refused| refused.0.clone(),
                )
            })
        })
        .await;
        let mut output = match stored {
            Ok(Ok(output)) => output,
            Ok(Err(error)) => return Ok(failure(error)),
            Err(error) => return Ok(failure(format!("The attachment was not registered: {error}"))),
        };
        // The name is shown to the model; a media marker in it stays text.
        output.name = crate::multimodal::make_media_markers_inert(&output.name).into_owned();
        Ok(ToolResult {
            success: true,
            output: serde_json::to_string(&output)?,
            error: None,
        })
    }

    fn process_worker_compatible(&self) -> bool {
        // Outputs belong to a live turn of this process.
        false
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::Communication, ToolCategory::FileSystem]
    }
}
