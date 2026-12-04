//! Shared live-theme execution-state and chrome colors. Text and glyphs continue to carry meaning.
use super::ToolStatus;
use crate::ui_theme::{self, Rgb};
use ratatui::style::Color;

#[inline]
const fn rgb((r, g, b): Rgb) -> Color {
    Color::Rgb(r, g, b)
}

/// Luminous primary highlight for active state, prompt marker, and focused accents.
#[inline]
pub(super) fn active() -> Color {
    rgb(ui_theme::active_palette().accent)
}

/// Success color for completed state and positive confirmations.
#[inline]
pub(super) fn success() -> Color {
    rgb(ui_theme::active_palette().success)
}

/// Failure color for errors, failed runs, and destructive denials.
#[inline]
pub(super) fn failure() -> Color {
    rgb(ui_theme::active_palette().failure)
}

/// Attention color for warnings, notices, and approvals.
#[inline]
pub(super) fn attention() -> Color {
    rgb(ui_theme::active_palette().attention)
}

/// Structural rail color for borders, separators, and muted chrome.
#[inline]
pub(super) fn context() -> Color {
    rgb(ui_theme::active_palette().rail)
}

/// Secondary text color for metadata and status line base.
#[inline]
pub(super) fn muted_text() -> Color {
    rgb(ui_theme::active_palette().muted)
}

/// Mid-tone brand accent for overlay borders, sub-mode headers, and wake markers.
#[inline]
pub(super) fn emerald() -> Color {
    rgb(ui_theme::active_palette().accent_mid)
}

/// Deep theme surface fill for selected rows and active headers.
#[inline]
pub(super) fn ink_bg() -> Color {
    rgb(ui_theme::active_palette().select_bg)
}

/// Subtle surface wash for transcript drag-selection.
#[inline]
pub(super) fn ink_tint() -> Color {
    rgb(ui_theme::active_palette().tint_bg)
}

/// Dark foreground for text placed on bright accent pills.
#[inline]
pub(super) fn ink_dark() -> Color {
    rgb(ui_theme::active_palette().on_accent)
}

/// High-contrast primary text for titles and selected row labels.
#[inline]
pub(super) fn jade_white() -> Color {
    rgb(ui_theme::active_palette().text)
}

pub(super) fn tool_color(status: ToolStatus) -> Color {
    match status {
        ToolStatus::Running => active(),
        ToolStatus::Done => success(),
        ToolStatus::Error => failure(),
        ToolStatus::Cancelled => attention(),
    }
}

/// Labels from the session/worker projection, never inferred from tool output.
pub(super) fn session_color(status: &str) -> Color {
    match status {
        "running" => active(),
        "completed" | "committed" => success(),
        "failed" => failure(),
        "needs-input" | "cancelling" | "cancelled" | "awaiting-commit" | "awaiting_commit" => attention(),
        _ => context(),
    }
}
