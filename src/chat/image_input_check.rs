//! The image-input capability check of a chat message, run before its turn is
//! admitted.
//!
//! A message that carries an image (a live `[IMAGE:...]` marker, as an image
//! chip expands to, or an `@path` mention of an image file) cannot be
//! answered by a model without image input: the turn engine refuses it before
//! transport. Checking the same capability before admission keeps such a
//! message out of the session, so the user can switch the model and send it
//! again. This is capability validation, not a gate: attaching is never
//! refused, and a model that takes images is never asked anything.

use std::path::Path;

/// Where a refused message went back to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RefusedInputReturn {
    /// Into the empty input box.
    InputBox,
    /// Into the input history, because the user is typing another draft.
    History,
    /// Nowhere (no input box on this surface).
    Nowhere,
}

/// Whether `input` carries an image that the bound model cannot take.
///
/// The capability is the one the turn engine checks
/// (`ProviderCapabilities::vision` of the provider's adapter for `model`,
/// bound to the generation's catalog, which applies `vision_input`), for the
/// request mode the chat sends in.
pub(super) fn refuses_image_input(
    input: &str,
    provider: &dyn crate::providers::Provider,
    provider_name: &str,
    model: &str,
    service: &crate::runtime::turn_publication::TurnRuntimeService,
    workspace_dir: &Path,
    autonomy: crate::security::AutonomyLevel,
) -> bool {
    let full = autonomy == crate::security::AutonomyLevel::Full;
    let effective_dir = service.publication_scope().generation.effective.effective_working_dir();
    if !carries_image(input, effective_dir, workspace_dir, full) {
        return false;
    }
    let mode = if cfg!(feature = "terminal-tui") {
        crate::providers::traits::ProviderRequestMode::Streaming
    } else {
        crate::providers::traits::ProviderRequestMode::NonStreaming
    };
    !service
        .effective_provider_capabilities(provider_name, model, provider.capabilities_for(model, mode))
        .vision
}

/// Give a refused message back to the user: into the empty input box, else
/// into the input history, on both input copies (the key mirror's and the
/// reducer's). Nowhere when no input box is on screen.
#[cfg(feature = "terminal-tui")]
pub(super) fn return_refused_input(
    input: &str,
    input_box_shown: bool,
    mirror: &parking_lot::Mutex<crate::chat::tui::TuiState>,
    chat_dispatcher: &crate::chat::dispatcher::ChatDispatcher,
) -> RefusedInputReturn {
    if !input_box_shown {
        return RefusedInputReturn::Nowhere;
    }
    let into_box = {
        let mut guard = mirror.lock();
        let into_box = guard.input.restore_unsent(input);
        guard.sync_slash_menu();
        into_box
    };
    let _ = chat_dispatcher.dispatch_or_log(
        crate::chat::action::Action::UnsentInputRestored(input.to_string()),
        "chat.image_input_refused",
    );
    if into_box {
        RefusedInputReturn::InputBox
    } else {
        RefusedInputReturn::History
    }
}

/// The system line for a refused message, with the model named as the
/// status line shortens it (the last path segment).
pub(super) fn refusal_notice(model: &str, returned: RefusedInputReturn) -> String {
    let short = model.rsplit('/').next().unwrap_or(model);
    let next = "remove the image (Backspace on the chip) or switch model with /model.";
    match returned {
        RefusedInputReturn::InputBox => {
            format!("Not sent: {short} cannot read images. Your message is back in the input; {next}")
        }
        RefusedInputReturn::History => {
            format!("Not sent: {short} cannot read images. Your message is in the input history (Ctrl+P); {next}")
        }
        RefusedInputReturn::Nowhere => format!("Not sent: {short} cannot read images; {next}"),
    }
}

/// Whether `input` carries an image: a live `[IMAGE:...]` marker, or an
/// `@path` mention (within the per-message mention limit) of an image file.
fn carries_image(input: &str, effective_dir: &Path, workspace_dir: &Path, full: bool) -> bool {
    !crate::multimodal::parse_image_markers(input).1.is_empty()
        || super::file_mention::extract_file_mentions(input)
            .iter()
            .take(super::file_mention::FILE_MENTION_MAX_FILES)
            .any(|mention| {
                super::attachments::mentioned_image_path(&mention.path, effective_dir, full).is_some()
                    || (effective_dir != workspace_dir
                        && super::attachments::mentioned_image_path(&mention.path, workspace_dir, full).is_some())
            })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::traits::{ChatMessage, Provider, ProviderCapabilities};
    use async_trait::async_trait;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingVisionAdapterProvider {
        http_calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Provider for CountingVisionAdapterProvider {
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities {
                native_tool_calling: true,
                vision: true,
            }
        }

        fn supports_streaming(&self) -> bool {
            true
        }

        async fn chat_with_system(
            &self,
            _system_prompt: Option<&str>,
            _message: &str,
            _model: &str,
            _temperature: f64,
        ) -> anyhow::Result<String> {
            self.http_calls.fetch_add(1, Ordering::SeqCst);
            Ok("ok".to_string())
        }
    }

    fn tiny_png() -> [u8; 33] {
        [
            0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 0x00, 0x00, 0x00, 0x0d, b'I', b'H', b'D', b'R', 0x00,
            0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xde,
        ]
    }

    #[tokio::test]
    async fn text_only_model_refuses_clipboard_and_external_workdir_image_before_provider_call_and_preserves_draft() {
        let workspace = tempfile::tempdir().expect("test: workspace");
        let external_workdir = tempfile::tempdir().expect("test: external workdir");
        std::fs::write(external_workdir.path().join("shot.png"), tiny_png()).expect("test: write shot.png");

        let mut config = crate::config::Config::default();
        config.workspace_dir = workspace.path().to_path_buf();
        config.runtime.workdir = Some(external_workdir.path().to_path_buf());
        let admission =
            crate::agent::turn_tests::admission::AdmittedTurn::with_config(config, "hello", Arc::new(Vec::new())).await;
        let service = admission.decision().service;

        let http_calls = Arc::new(AtomicUsize::new(0));
        let provider = CountingVisionAdapterProvider {
            http_calls: Arc::clone(&http_calls),
        };

        let codex_provider = crate::providers::openai_codex::OpenAiCodexProvider::new(
            &crate::providers::ProviderRuntimeOptions::default(),
        );

        // 1. Vision-capable openai-codex/gpt-6.2-sol accepts both clipboard marker and @shot.png
        assert!(!refuses_image_input(
            "[Image #1 clipboard 4x3] [IMAGE:/state/chat-attachments/run/abc.png] inspect",
            &codex_provider,
            "openai-codex",
            "gpt-6.2-sol",
            service,
            workspace.path(),
            crate::security::AutonomyLevel::Full,
        ));
        assert!(!refuses_image_input(
            "inspect @shot.png",
            &codex_provider,
            "openai-codex",
            "gpt-6.2-sol",
            service,
            workspace.path(),
            crate::security::AutonomyLevel::ReadOnly,
        ));

        // 2. Text-only catalog model (deepseek/deepseek-flash is active with vision_input = false)
        //    refuses both clipboard marker and external-workdir @shot.png, with zero HTTP calls
        //    and draft preserved!
        assert!(refuses_image_input(
            "[Image #1 clipboard 4x3] [IMAGE:/state/chat-attachments/run/abc.png] inspect",
            &provider,
            "deepseek",
            "deepseek-flash",
            service,
            workspace.path(),
            crate::security::AutonomyLevel::Full,
        ));
        assert!(refuses_image_input(
            "inspect @shot.png",
            &provider,
            "deepseek",
            "deepseek-flash",
            service,
            workspace.path(),
            crate::security::AutonomyLevel::ReadOnly,
        ));
        assert!(!refuses_image_input(
            "ordinary text turn without images",
            &provider,
            "deepseek",
            "deepseek-flash",
            service,
            workspace.path(),
            crate::security::AutonomyLevel::Full,
        ));
        assert_eq!(
            http_calls.load(Ordering::SeqCst),
            0,
            "capability refusal must happen before any provider transport call"
        );

        #[cfg(feature = "terminal-tui")]
        {
            let mirror = parking_lot::Mutex::new(crate::chat::tui::TuiState::new("deepseek", "deepseek-flash"));
            let (dispatcher, _rx) = crate::chat::dispatcher::ChatDispatcher::new();
            let draft_text = "inspect @shot.png";
            let returned = return_refused_input(draft_text, true, &mirror, &dispatcher);
            assert_eq!(returned, RefusedInputReturn::InputBox);
            assert_eq!(mirror.lock().input.text(), draft_text);
            let notice = refusal_notice("deepseek/deepseek-flash", returned);
            assert!(notice.contains("cannot read images"), "{notice}");
        }

        let _ = ChatMessage::user("keep import live without terminal-tui");
    }
}
