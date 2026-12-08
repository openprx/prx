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
    if !carries_image(input, workspace_dir, autonomy == crate::security::AutonomyLevel::Full) {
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
fn carries_image(input: &str, workspace_dir: &Path, full: bool) -> bool {
    !crate::multimodal::parse_image_markers(input).1.is_empty()
        || super::file_mention::extract_file_mentions(input)
            .iter()
            .take(super::file_mention::FILE_MENTION_MAX_FILES)
            .any(|mention| super::attachments::mentioned_image_path(&mention.path, workspace_dir, full).is_some())
}
