#![allow(clippy::print_stdout, clippy::print_stderr)]

//! Dynamic, centered, minimal sci-fi terminal stage for interactive `prx init`.
//!
//! Renders an animated PRX awakening sequence, a live scanning hairline rail
//! and flowing synaptic waveform, a minimal phase progress bar, centered
//! framed phase cards, animated `Select` / `Confirm` controls, centered
//! `Input` / `Password` themes, and async pulse waiters for OAuth and core
//! synthesis.
//!
//! Falls back cleanly to non-animated line output whenever stdout/stdin is
//! not an interactive TTY, `NO_COLOR` is set, or under unit tests.

use anyhow::Result;
use console::{measure_text_width, strip_ansi_codes, truncate_str};
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    queue,
    style::{Attribute, Color, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor},
    terminal::{
        self, BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate, disable_raw_mode, enable_raw_mode,
    },
};
use dialoguer::theme::Theme;
use parking_lot::Mutex;
use std::{
    fmt,
    future::Future,
    io::{IsTerminal, Stdout, Write, stdout},
    sync::LazyLock,
    time::{Duration, Instant},
};

const MIN_CARD_WIDTH: usize = 52;
const MAX_CARD_WIDTH: usize = 82;
const MAX_VISIBLE_ITEMS: usize = 11;
const SCAN_BAR_WIDTH: usize = 34;

const PRX_LOGO: [&str; 6] = [
    "██████╗ ██████╗ ██╗  ██╗",
    "██╔══██╗██╔══██╗╚██╗██╔╝",
    "██████╔╝██████╔╝ ╚███╔╝ ",
    "██╔═══╝ ██╔══██╗ ██╔██╗ ",
    "██║     ██║  ██║██╔╝ ██╗",
    "╚═╝     ╚═╝  ╚═╝╚═╝  ╚═╝",
];

const CIPHER_GLYPHS: [char; 12] = ['⠁', '⠂', '⠄', '⡀', '⢀', '⠠', '⠐', '⠈', '░', '▒', '▓', '·'];

const WAVE_GLYPHS: [char; 8] = ['⣀', '⠤', '⠒', '⠉', '⠒', '⠤', '⣀', '⣤'];

const SPINNER_FRAMES: [&str; 4] = ["|", "/", "-", "\\"];

const IDENTITY_PROTOCOLS: [&str; 9] = [
    "identities/main/SOUL.md",
    "identities/main/IDENTITY.md",
    "identities/main/AGENTS.md",
    "identities/main/THINKING.md",
    "USER.md",
    "BOOTSTRAP.md",
    "MEMORY.md",
    "TOOLS.md",
    "HEARTBEAT.md",
];

#[derive(Clone, Copy)]
struct Palette {
    cyan: Color,
    azure: Color,
    violet: Color,
    emerald: Color,
    ink_bg: Color,
    slate: Color,
    steel: Color,
    ice: Color,
    amber: Color,
}

impl Palette {
    fn active() -> Self {
        let p = crate::ui_theme::active_palette();
        let to_rgb = |(r, g, b): crate::ui_theme::Rgb| Color::Rgb { r, g, b };
        if supports_truecolor() {
            Self {
                cyan: to_rgb(p.accent),
                azure: to_rgb(p.accent_mid),
                violet: to_rgb(p.accent_deep),
                emerald: to_rgb(p.success),
                ink_bg: to_rgb(p.select_bg),
                slate: to_rgb(p.rail),
                steel: to_rgb(p.muted),
                ice: to_rgb(p.text),
                amber: to_rgb(p.attention),
            }
        } else {
            Self {
                cyan: Color::AnsiValue(p.ansi256_accent),
                azure: Color::AnsiValue(p.ansi256_mid),
                violet: Color::AnsiValue(p.ansi256_mid),
                emerald: Color::Green,
                ink_bg: Color::AnsiValue(p.ansi256_mid),
                slate: Color::DarkGrey,
                steel: Color::Grey,
                ice: Color::White,
                amber: Color::Yellow,
            }
        }
    }
}

fn supports_truecolor() -> bool {
    let colorterm = std::env::var("COLORTERM").unwrap_or_default().to_ascii_lowercase();
    if colorterm.contains("truecolor") || colorterm.contains("24bit") {
        return true;
    }
    let term = std::env::var("TERM").unwrap_or_default().to_ascii_lowercase();
    term.contains("256color")
        || term.contains("tmux")
        || term.contains("xterm")
        || term.contains("kitty")
        || term.contains("ghostty")
        || term.contains("alacritty")
}

fn interactive_stage_enabled() -> bool {
    !cfg!(test)
        && std::env::var_os("NO_COLOR").is_none()
        && std::env::var_os("CI").is_none()
        && stdout().is_terminal()
        && std::io::stdin().is_terminal()
}

#[derive(Default)]
struct StageState {
    step_current: u8,
    step_total: u8,
    step_title_key: Option<&'static str>,
    step_title: String,
    telemetry: Vec<(Option<&'static str>, String, String)>,
    notes: Vec<String>,
    tick: usize,
}

static STAGE: LazyLock<Mutex<StageState>> = LazyLock::new(|| Mutex::new(StageState::default()));

struct RawModeGuard {
    active: bool,
}

impl RawModeGuard {
    fn enter() -> Result<Self> {
        enable_raw_mode()?;
        let mut out = stdout();
        let _ = queue!(out, Hide);
        let _ = out.flush();
        Ok(Self { active: true })
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if self.active {
            let mut out = stdout();
            let _ = queue!(out, ResetColor, Show);
            let _ = out.flush();
            let _ = disable_raw_mode();
            self.active = false;
        }
    }
}

#[derive(Clone, Copy)]
struct Layout {
    cols: usize,
    rows: usize,
    card_width: usize,
    left_pad: usize,
}

impl Layout {
    fn current() -> Self {
        let (cols, rows) = terminal::size().map_or((100, 32), |(c, r)| (usize::from(c), usize::from(r)));
        let available = cols.saturating_sub(4).max(40);
        let card_width = available.clamp(MIN_CARD_WIDTH.min(available), MAX_CARD_WIDTH);
        let left_pad = cols.saturating_sub(card_width) / 2;
        Self {
            cols,
            rows,
            card_width,
            left_pad,
        }
    }

    const fn inner_width(self) -> usize {
        self.card_width.saturating_sub(4)
    }
}

pub(super) fn reset_stage() {
    *STAGE.lock() = StageState::default();
}

pub(super) fn record_telemetry_key(label_key: &'static str, value: impl Into<String>) {
    let value = value.into();
    let mut state = STAGE.lock();
    if let Some(entry) = state.telemetry.iter_mut().find(|(key, _, _)| *key == Some(label_key)) {
        entry.2 = value;
    } else {
        state.telemetry.push((Some(label_key), label_key.to_string(), value));
    }
}

pub(super) fn push_note(text: &str) {
    let cleaned = strip_ansi_codes(text).trim().to_string();
    if cleaned.is_empty() {
        return;
    }
    let mut state = STAGE.lock();
    if state.notes.len() >= 6 {
        state.notes.remove(0);
    }
    state.notes.push(cleaned);
}

pub(super) fn clear_notes() {
    STAGE.lock().notes.clear();
}

pub(super) fn print_bullet(text: &str) {
    push_note(text);
    if !interactive_stage_enabled() {
        let layout = Layout::current();
        let pad = " ".repeat(layout.left_pad.min(2));
        println!("{pad}- {text}");
        return;
    }
    let layout = Layout::current();
    let palette = Palette::active();
    let pad = " ".repeat(layout.left_pad + 2);
    let mut out = stdout();
    let _ = queue!(
        out,
        Print(&pad),
        SetForegroundColor(palette.cyan),
        Print("- "),
        SetForegroundColor(palette.steel),
        Print(text),
        ResetColor,
        Print("\n"),
    );
    let _ = out.flush();
}

pub(super) fn print_stage_line(text: &str) {
    let layout = Layout::current();
    let pad = if interactive_stage_enabled() {
        " ".repeat(layout.left_pad + 2)
    } else {
        "  ".to_string()
    };
    println!("{pad}{text}");
}

pub(super) fn print_ok(text: &str) {
    push_note(&format!("[ok] {text}"));
    let layout = Layout::current();
    let palette = Palette::active();
    let pad = if interactive_stage_enabled() {
        " ".repeat(layout.left_pad + 2)
    } else {
        "  ".to_string()
    };
    let mut out = stdout();
    let _ = queue!(
        out,
        Print(&pad),
        SetForegroundColor(palette.emerald),
        SetAttribute(Attribute::Bold),
        Print("[ok] "),
        ResetColor,
        SetForegroundColor(palette.ice),
        Print(text),
        ResetColor,
        Print("\n"),
    );
    let _ = out.flush();
}

pub(super) fn print_step_key(current: u8, total: u8, title_key: &'static str) {
    let title = crate::i18n::tr(title_key);
    let code = phase_codename(current, total);
    {
        let mut state = STAGE.lock();
        state.step_current = current;
        state.step_total = total;
        state.step_title_key = Some(title_key);
        state.step_title = title.clone();
        state.notes.clear();
        state.tick = state.tick.wrapping_add(1);
    }

    if !interactive_stage_enabled() {
        println!();
        println!("  [{current:02}/{total:02}] {code} — {title}");
        println!("  {}", "─".repeat(56));
        return;
    }

    let palette = Palette::active();
    let mut out = stdout();
    if let Ok(_guard) = RawModeGuard::enter() {
        for pulse in 0..4usize {
            let layout = Layout::current();
            let snapshot = snapshot_state(pulse);
            let _ = render_cockpit_header(&mut out, layout, palette, &snapshot, true);
            let _ = out.flush();
            if event::poll(Duration::from_millis(40)).unwrap_or(false) {
                let _ = event::read();
                break;
            }
        }
    }
    let layout = Layout::current();
    let snapshot = snapshot_state(0);
    let _ = render_cockpit_header(&mut out, layout, palette, &snapshot, true);
    let _ = out.flush();
}

pub(super) fn play_awakening(subtitle_override: Option<&str>) {
    reset_stage();
    let subtitle = subtitle_override.map_or_else(|| crate::i18n::tr("init.awakening.subtitle"), ToString::to_string);
    let palette = Palette::active();

    if !interactive_stage_enabled() {
        println!();
        for line in PRX_LOGO {
            println!("  {line}");
        }
        println!(
            "  {}",
            crate::i18n::tr_args(
                "init.awakening.banner_compact",
                &[("version", env!("CARGO_PKG_VERSION"))]
            )
        );
        println!("  {subtitle}");
        println!();
        return;
    }

    let mut out = stdout();
    let Ok(_guard) = RawModeGuard::enter() else {
        return;
    };

    let meta = crate::i18n::tr_args("init.awakening.meta", &[("version", env!("CARGO_PKG_VERSION"))]);
    let core_val = crate::i18n::tr_args("init.awakening.core_val", &[("version", env!("CARGO_PKG_VERSION"))]);
    let evolution_val = crate::i18n::tr("init.awakening.evolution_val");
    let guardian_val = crate::i18n::tr("init.awakening.guardian_val");
    let label_core = crate::i18n::tr("init.awakening.label_core");
    let label_evolution = crate::i18n::tr("init.awakening.label_evolution");
    let label_guardian = crate::i18n::tr("init.awakening.label_guardian");
    let label_col = [label_core.as_str(), label_evolution.as_str(), label_guardian.as_str()]
        .iter()
        .map(|s| measure_text_width(s))
        .max()
        .unwrap_or(16)
        .max(16)
        + 1;

    let total_frames = 38usize;
    for frame in 0..total_frames {
        let layout = Layout::current();
        let top_pad = layout.rows.saturating_sub(19) / 2;
        let _ = queue!(out, BeginSynchronizedUpdate, Clear(ClearType::All), MoveTo(0, 0));
        for _ in 0..top_pad {
            let _ = queue!(out, Print("\r\n"));
        }

        let _ = write_centered_scan_bar(&mut out, layout.cols, SCAN_BAR_WIDTH, frame, palette);
        let _ = queue!(out, Print("\r\n"));

        let reveal_ratio = (frame.saturating_mul(100)) / 18;
        for (row_idx, raw_row) in PRX_LOGO.iter().enumerate() {
            let decoded = decode_logo_row(raw_row, row_idx, frame, reveal_ratio);
            let color = logo_row_color(row_idx, palette);
            let _ = write_centered_colored(&mut out, layout.cols, &decoded, color, true);
        }

        let _ = queue!(out, Print("\r\n"));

        let _ = write_centered_colored(&mut out, layout.cols, &meta, palette.steel, false);

        let wave = synaptic_wave(36, frame);
        let _ = write_centered_wave(&mut out, layout.cols, &wave, palette);
        let _ = queue!(out, Print("\r\n"));

        let stages = [
            (12usize, label_core.as_str(), core_val.as_str()),
            (18usize, label_evolution.as_str(), evolution_val.as_str()),
            (24usize, label_guardian.as_str(), guardian_val.as_str()),
        ];
        for (threshold, key, val) in &stages {
            if frame >= *threshold {
                let locked = frame >= threshold + 4;
                let tag = if locked { "[ok]" } else { "[..]" };
                let tag_color = if locked { palette.emerald } else { palette.cyan };
                let key_pad = " ".repeat(label_col.saturating_sub(measure_text_width(key)));
                let line_width = (6 + label_col + measure_text_width(val)).max(46);
                let pad = " ".repeat(layout.cols.saturating_sub(line_width) / 2);
                let _ = queue!(
                    out,
                    Print(&pad),
                    SetForegroundColor(tag_color),
                    Print(tag),
                    Print("  "),
                    SetForegroundColor(palette.steel),
                    Print(key),
                    Print(&key_pad),
                    SetForegroundColor(if locked { palette.ice } else { palette.violet }),
                    Print(val),
                    ResetColor,
                    Print("\r\n"),
                );
            } else {
                let _ = queue!(out, Print("\r\n"));
            }
        }

        let _ = queue!(out, Print("\r\n"));
        if frame >= 28 {
            let _ = write_centered_colored(&mut out, layout.cols, &subtitle, palette.ice, true);
        } else {
            let _ = queue!(out, Print("\r\n"));
        }

        let _ = queue!(out, EndSynchronizedUpdate);
        let _ = out.flush();

        if event::poll(Duration::from_millis(38)).unwrap_or(false) {
            if let Ok(Event::Key(key)) = event::read() {
                if key.kind == KeyEventKind::Press {
                    break;
                }
            }
        }
    }

    STAGE.lock().tick = total_frames;
}

pub(super) fn play_synthesis_ignition() {
    if !interactive_stage_enabled() {
        return;
    }
    let palette = Palette::active();
    let mut out = stdout();
    let Ok(_guard) = RawModeGuard::enter() else {
        return;
    };

    let card_title = crate::i18n::tr("init.synthesis.title");
    let synced_label = crate::i18n::tr("init.synthesis.synced");
    let queued_label = crate::i18n::tr("init.synthesis.queued");

    for lit in 1..=IDENTITY_PROTOCOLS.len() {
        let layout = Layout::current();
        let snapshot = snapshot_state(lit);
        let _ = render_cockpit_header(&mut out, layout, palette, &snapshot, true);
        let inner = layout.inner_width();
        let pad = " ".repeat(layout.left_pad);

        let _ = write_card_top(&mut out, &pad, layout.card_width, &card_title, palette);
        let _ = write_card_blank(&mut out, &pad, inner, palette);
        for (idx, file) in IDENTITY_PROTOCOLS.iter().enumerate() {
            let ready = idx < lit;
            let tag = if ready { "[ok]" } else { "[..]" };
            let status = if ready {
                synced_label.as_str()
            } else {
                queued_label.as_str()
            };
            let line_pad = inner.saturating_sub(measure_text_width(file) + measure_text_width(status) + 9);
            let _ = queue!(
                out,
                Print(&pad),
                SetForegroundColor(palette.slate),
                Print("│ "),
                SetForegroundColor(if ready { palette.emerald } else { palette.slate }),
                Print(tag),
                Print("  "),
                SetForegroundColor(if ready { palette.ice } else { palette.steel }),
                Print(file),
                Print(" ".repeat(line_pad)),
                SetForegroundColor(if ready { palette.cyan } else { palette.slate }),
                Print(status),
                Print(" "),
                SetForegroundColor(palette.slate),
                Print("│"),
                ResetColor,
                Print("\r\n"),
            );
        }
        let _ = write_card_blank(&mut out, &pad, inner, palette);
        let _ = write_card_bottom(&mut out, &pad, layout.card_width, palette);
        let _ = out.flush();

        if event::poll(Duration::from_millis(55)).unwrap_or(false) {
            let _ = event::read();
            break;
        }
    }
}

/// Print a centered OAuth instruction card and leave the URL bare on its own
/// unwrapped line so terminal Cmd+Click works cleanly everywhere.
pub(super) fn print_oauth_handoff(title: &str, url: &str, redirect_uri: &str) {
    let palette = Palette::active();
    let layout = Layout::current();
    let mut out = stdout();
    let open_msg = crate::i18n::tr("init.oauth.open_url");
    let listener_msg = crate::i18n::tr_args("init.oauth.listener", &[("uri", redirect_uri)]);

    if interactive_stage_enabled() {
        let snapshot = snapshot_state(0);
        let _ = render_cockpit_header(&mut out, layout, palette, &snapshot, true);
        let pad = " ".repeat(layout.left_pad);
        let inner = layout.inner_width();
        let _ = write_card_top(&mut out, &pad, layout.card_width, title, palette);
        let _ = write_card_blank(&mut out, &pad, inner, palette);
        for wrapped in wrap_text(&open_msg, inner) {
            let _ = write_card_text(&mut out, &pad, inner, &wrapped, palette.ice, palette);
        }
        for wrapped in wrap_text(&listener_msg, inner) {
            let _ = write_card_text(&mut out, &pad, inner, &wrapped, palette.steel, palette);
        }
        let _ = write_card_blank(&mut out, &pad, inner, palette);
        let _ = write_card_bottom(&mut out, &pad, layout.card_width, palette);
        let _ = queue!(
            out,
            Print("\n"),
            SetForegroundColor(palette.cyan),
            Print("  "),
            Print(url),
            ResetColor,
            Print("\n\n"),
        );
        let _ = out.flush();
    } else {
        println!("  {open_msg}");
        println!("  {url}");
        println!();
        println!("  {listener_msg}");
    }
}

/// Run an async task while displaying a centered, live-pulsing status line.
pub(super) async fn run_with_pulse<F, T>(label: &str, fut: F) -> T
where
    F: Future<Output = T>,
{
    if !interactive_stage_enabled() {
        return fut.await;
    }

    let palette = Palette::active();
    let started = Instant::now();
    let mut tick = STAGE.lock().tick;
    let mut interval = tokio::time::interval(Duration::from_millis(90));
    tokio::pin!(fut);

    loop {
        tokio::select! {
            result = &mut fut => {
                let mut out = stdout();
                let _ = queue!(out, Print("\r"), Clear(ClearType::CurrentLine), Show, ResetColor);
                let _ = out.flush();
                STAGE.lock().tick = tick;
                return result;
            }
            _ = interval.tick() => {
                tick = tick.wrapping_add(1);
                let elapsed = started.elapsed().as_secs();
                let mins = elapsed / 60;
                let secs = elapsed % 60;
                let spinner = SPINNER_FRAMES.get(tick % SPINNER_FRAMES.len()).copied().unwrap_or("|");
                let wave = synaptic_wave(14, tick);
                let text = format!("[{spinner}]  {label}  [{mins:02}:{secs:02}]  {wave}");
                let layout = Layout::current();
                let pad = " ".repeat(layout.cols.saturating_sub(measure_text_width(&text)) / 2);
                let mut out = stdout();
                let _ = queue!(
                    out,
                    Hide,
                    Print("\r"),
                    Clear(ClearType::CurrentLine),
                    Print(&pad),
                    SetForegroundColor(palette.cyan),
                    Print(format!("[{spinner}]  ")),
                    SetForegroundColor(palette.ice),
                    Print(label),
                    Print("  "),
                    SetForegroundColor(palette.steel),
                    Print(format!("[{mins:02}:{secs:02}]  ")),
                    SetForegroundColor(palette.violet),
                    Print(&wave),
                    ResetColor,
                );
                let _ = out.flush();
            }
        }
    }
}

// ── Drop-in Centered & Animated Prompt Wrappers ──────────────────

pub(super) struct Select {
    prompt: String,
    prompt_key: Option<&'static str>,
    items: Vec<String>,
    item_keys: Option<Vec<&'static str>>,
    default: usize,
}

impl Select {
    pub(super) const fn new() -> Self {
        Self {
            prompt: String::new(),
            prompt_key: None,
            items: Vec::new(),
            item_keys: None,
            default: 0,
        }
    }

    pub(super) fn with_prompt_key(mut self, key: &'static str) -> Self {
        self.prompt = crate::i18n::tr(key);
        self.prompt_key = Some(key);
        self
    }

    pub(super) fn items<T: ToString, I: AsRef<[T]>>(mut self, items: I) -> Self {
        self.items = items.as_ref().iter().map(ToString::to_string).collect();
        self.item_keys = None;
        self
    }

    pub(super) fn item_keys(mut self, keys: &[&'static str]) -> Self {
        self.items = keys.iter().map(|k| crate::i18n::tr(k)).collect();
        self.item_keys = Some(keys.to_vec());
        self
    }

    pub(super) const fn default(mut self, val: usize) -> Self {
        self.default = val;
        self
    }

    pub(super) fn interact(self) -> Result<usize> {
        if self.items.is_empty() {
            anyhow::bail!("{}", crate::i18n::tr("init.error.select_empty"));
        }
        let initial = self.default.min(self.items.len().saturating_sub(1));
        if !interactive_stage_enabled() {
            let idx = dialoguer::Select::with_theme(&CenteredStageTheme::current())
                .with_prompt(&self.prompt)
                .items(&self.items)
                .default(initial)
                .interact()?;
            clear_notes();
            return Ok(idx);
        }

        let chosen = run_live_select(
            &self.prompt,
            self.prompt_key,
            &self.items,
            self.item_keys.as_deref(),
            initial,
        )?;
        clear_notes();
        Ok(chosen)
    }
}

pub(super) struct Confirm {
    prompt: String,
    prompt_key: Option<&'static str>,
    default: bool,
}

impl Confirm {
    pub(super) const fn new() -> Self {
        Self {
            prompt: String::new(),
            prompt_key: None,
            default: false,
        }
    }

    pub(super) fn with_prompt_key(mut self, key: &'static str) -> Self {
        self.prompt = crate::i18n::tr(key);
        self.prompt_key = Some(key);
        self
    }

    pub(super) const fn default(mut self, val: bool) -> Self {
        self.default = val;
        self
    }

    pub(super) fn interact(self) -> Result<bool> {
        if !interactive_stage_enabled() {
            let val = dialoguer::Confirm::with_theme(&CenteredStageTheme::current())
                .with_prompt(&self.prompt)
                .default(self.default)
                .interact()?;
            clear_notes();
            return Ok(val);
        }

        let val = run_live_confirm(&self.prompt, self.prompt_key, self.default)?;
        clear_notes();
        Ok(val)
    }
}

pub(super) struct Input {
    prompt: String,
    default: Option<String>,
    allow_empty: bool,
}

impl Input {
    pub(super) const fn new() -> Self {
        Self {
            prompt: String::new(),
            default: None,
            allow_empty: false,
        }
    }

    pub(super) fn with_prompt_key(mut self, key: &'static str) -> Self {
        self.prompt = crate::i18n::tr(key).trim().to_string();
        self
    }

    pub(super) fn default(mut self, value: String) -> Self {
        self.default = Some(value);
        self
    }

    pub(super) const fn allow_empty(mut self, val: bool) -> Self {
        self.allow_empty = val;
        self
    }

    pub(super) fn interact_text(self) -> Result<String> {
        let theme = CenteredStageTheme::current();
        let mut input = dialoguer::Input::<String>::with_theme(&theme)
            .with_prompt(&self.prompt)
            .allow_empty(self.allow_empty);
        if let Some(default) = self.default {
            input = input.default(default);
        }
        let value = input.interact_text()?;
        clear_notes();
        Ok(value)
    }
}

pub(super) struct Password {
    prompt: String,
}

impl Password {
    pub(super) const fn new() -> Self {
        Self { prompt: String::new() }
    }

    pub(super) fn with_prompt_key(mut self, key: &'static str) -> Self {
        self.prompt = crate::i18n::tr(key).trim().to_string();
        self
    }

    pub(super) fn interact(self) -> Result<String> {
        let theme = CenteredStageTheme::current();
        let value = dialoguer::Password::with_theme(&theme)
            .with_prompt(&self.prompt)
            .allow_empty_password(true)
            .interact()?;
        clear_notes();
        Ok(value)
    }
}

// ── Live Animated Select & Confirm Loops ─────────────────────────

fn run_language_picker(out: &mut Stdout, tick: &mut usize) -> Result<()> {
    let resolved_sys = crate::i18n::detect_system_locale();
    let resolved_name = crate::i18n::locale_endonym(resolved_sys);
    let mut entries: Vec<(crate::i18n::LocaleSelection, String)> = Vec::with_capacity(crate::i18n::SHIPPED.len() + 1);
    entries.push((
        crate::i18n::LocaleSelection::FollowSystem,
        crate::i18n::tr_args("init.lang_picker.follow_system", &[("resolved", &resolved_name)]),
    ));
    for meta in crate::i18n::SHIPPED {
        entries.push((
            crate::i18n::LocaleSelection::Explicit(meta.id),
            format!("{:<7} {}", meta.tag, crate::i18n::locale_endonym(meta.id)),
        ));
    }

    let mut selected = if crate::i18n::is_follow_system() {
        0
    } else {
        let cur = crate::i18n::active_locale();
        crate::i18n::SHIPPED
            .iter()
            .position(|m| m.id == cur)
            .map_or(0, |idx| idx + 1)
    };
    let mut scroll = 0usize;
    let labels: Vec<String> = entries.iter().map(|(_, label)| label.clone()).collect();

    loop {
        let palette = Palette::active();
        let layout = Layout::current();
        let visible_cap = MAX_VISIBLE_ITEMS.min(layout.rows.saturating_sub(18).max(4));
        if selected < scroll {
            scroll = selected;
        } else if selected >= scroll + visible_cap {
            scroll = selected.saturating_add(1).saturating_sub(visible_cap);
        }

        let mut snapshot = snapshot_state(*tick);
        snapshot.step_title = crate::i18n::tr("init.lang_picker.title");
        snapshot.notes.clear();
        let prompt = crate::i18n::tr("init.lang_picker.prompt");
        render_select_frame(
            out,
            layout,
            palette,
            &snapshot,
            &prompt,
            &labels,
            selected,
            scroll,
            visible_cap,
        )?;
        out.flush()?;

        if event::poll(Duration::from_millis(85))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c' | 'C')) {
                        anyhow::bail!("{}", crate::i18n::tr("init.cancelled"));
                    }
                    match key.code {
                        KeyCode::Up | KeyCode::Char('k') => {
                            selected = if selected == 0 {
                                labels.len().saturating_sub(1)
                            } else {
                                selected - 1
                            };
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            selected = (selected + 1) % labels.len();
                        }
                        KeyCode::Char('t' | 'T') => {
                            let _ = crate::ui_theme::cycle_active_theme();
                        }
                        KeyCode::Home => selected = 0,
                        KeyCode::End => selected = labels.len().saturating_sub(1),
                        KeyCode::Enter => {
                            if let Some((selection, _)) = entries.get(selected) {
                                crate::i18n::set_locale(*selection);
                            }
                            return Ok(());
                        }
                        KeyCode::Esc | KeyCode::Char('l' | 'L') => {
                            return Ok(());
                        }
                        _ => {}
                    }
                }
            }
        } else {
            *tick = tick.wrapping_add(1);
        }
    }
}

fn run_live_select(
    prompt: &str,
    prompt_key: Option<&'static str>,
    items: &[String],
    item_keys: Option<&[&'static str]>,
    initial: usize,
) -> Result<usize> {
    let mut out = stdout();
    let _guard = RawModeGuard::enter()?;
    let mut selected = initial;
    let mut scroll = 0usize;
    let mut tick = STAGE.lock().tick;

    loop {
        let palette = Palette::active();
        let layout = Layout::current();
        let live_prompt = prompt_key.map_or_else(|| prompt.to_string(), crate::i18n::tr);
        let live_items: Vec<String> = item_keys.map_or_else(
            || items.to_vec(),
            |keys| keys.iter().map(|k| crate::i18n::tr(k)).collect(),
        );
        let visible_cap = MAX_VISIBLE_ITEMS.min(layout.rows.saturating_sub(18).max(4));
        if selected < scroll {
            scroll = selected;
        } else if selected >= scroll + visible_cap {
            scroll = selected.saturating_add(1).saturating_sub(visible_cap);
        }

        let snapshot = snapshot_state(tick);
        render_select_frame(
            &mut out,
            layout,
            palette,
            &snapshot,
            &live_prompt,
            &live_items,
            selected,
            scroll,
            visible_cap,
        )?;
        out.flush()?;

        if event::poll(Duration::from_millis(85))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c' | 'C')) {
                        anyhow::bail!("{}", crate::i18n::tr("init.cancelled"));
                    }
                    match key.code {
                        KeyCode::Up | KeyCode::Char('k') => {
                            selected = if selected == 0 {
                                live_items.len().saturating_sub(1)
                            } else {
                                selected - 1
                            };
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            selected = (selected + 1) % live_items.len();
                        }
                        KeyCode::Char('t' | 'T') => {
                            let _ = crate::ui_theme::cycle_active_theme();
                        }
                        KeyCode::Char('l' | 'L') => {
                            run_language_picker(&mut out, &mut tick)?;
                        }
                        KeyCode::Home => selected = 0,
                        KeyCode::End => selected = live_items.len().saturating_sub(1),
                        KeyCode::PageUp => selected = selected.saturating_sub(visible_cap),
                        KeyCode::PageDown => {
                            selected = (selected + visible_cap).min(live_items.len().saturating_sub(1));
                        }
                        KeyCode::Enter => {
                            STAGE.lock().tick = tick;
                            return Ok(selected);
                        }
                        KeyCode::Esc => {
                            anyhow::bail!("{}", crate::i18n::tr("init.cancelled"));
                        }
                        _ => {}
                    }
                }
            }
        } else {
            tick = tick.wrapping_add(1);
        }
    }
}

fn run_live_confirm(prompt: &str, prompt_key: Option<&'static str>, default: bool) -> Result<bool> {
    let mut out = stdout();
    let _guard = RawModeGuard::enter()?;
    let mut choice = default;
    let mut tick = STAGE.lock().tick;

    loop {
        let palette = Palette::active();
        let layout = Layout::current();
        let live_prompt = prompt_key.map_or_else(|| prompt.to_string(), crate::i18n::tr);
        let snapshot = snapshot_state(tick);
        render_confirm_frame(&mut out, layout, palette, &snapshot, &live_prompt, choice)?;
        out.flush()?;

        if event::poll(Duration::from_millis(85))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c' | 'C')) {
                        anyhow::bail!("{}", crate::i18n::tr("init.cancelled"));
                    }
                    match key.code {
                        KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down | KeyCode::Tab => {
                            choice = !choice;
                        }
                        KeyCode::Char('t' | 'T') => {
                            let _ = crate::ui_theme::cycle_active_theme();
                        }
                        KeyCode::Char('l' | 'L') => {
                            run_language_picker(&mut out, &mut tick)?;
                        }
                        KeyCode::Char('y' | 'Y') => {
                            STAGE.lock().tick = tick;
                            return Ok(true);
                        }
                        KeyCode::Char('n' | 'N') => {
                            STAGE.lock().tick = tick;
                            return Ok(false);
                        }
                        KeyCode::Enter => {
                            STAGE.lock().tick = tick;
                            return Ok(choice);
                        }
                        KeyCode::Esc => {
                            anyhow::bail!("{}", crate::i18n::tr("init.cancelled"));
                        }
                        _ => {}
                    }
                }
            }
        } else {
            tick = tick.wrapping_add(1);
        }
    }
}

// ── Frame Rendering ──────────────────────────────────────────────

struct StageSnapshot {
    step_current: u8,
    step_total: u8,
    step_code: String,
    step_title: String,
    telemetry: Vec<(String, String)>,
    notes: Vec<String>,
    tick: usize,
}

fn snapshot_state(tick_offset: usize) -> StageSnapshot {
    let state = STAGE.lock();
    let step_title = state
        .step_title_key
        .map_or_else(|| state.step_title.clone(), crate::i18n::tr);
    let telemetry = state
        .telemetry
        .iter()
        .map(|(key, fallback, value)| {
            let label = key.map_or_else(|| fallback.clone(), crate::i18n::tr);
            (label, value.clone())
        })
        .collect();
    StageSnapshot {
        step_current: state.step_current,
        step_total: state.step_total,
        step_code: phase_codename(state.step_current, state.step_total),
        step_title,
        telemetry,
        notes: state.notes.clone(),
        tick: state.tick.wrapping_add(tick_offset),
    }
}

fn render_cockpit_header(
    out: &mut Stdout,
    layout: Layout,
    palette: Palette,
    snap: &StageSnapshot,
    clear_screen: bool,
) -> Result<()> {
    if clear_screen {
        queue!(out, BeginSynchronizedUpdate, Clear(ClearType::All), MoveTo(0, 0))?;
    }

    let compact = layout.rows < 26;
    if !compact {
        queue!(out, Print("\r\n"))?;
    }

    write_centered_scan_bar(
        out,
        layout.cols,
        SCAN_BAR_WIDTH.min(layout.card_width.saturating_sub(8)),
        snap.tick,
        palette,
    )?;

    if compact {
        let banner = crate::i18n::tr_args(
            "init.awakening.banner_compact",
            &[("version", env!("CARGO_PKG_VERSION"))],
        );
        write_centered_colored(out, layout.cols, &banner, palette.cyan, true)?;
    } else {
        for (idx, row) in PRX_LOGO.iter().enumerate() {
            let color = logo_row_color(idx, palette);
            write_centered_shimmer_row(out, layout.cols, row, color, palette.ice, snap.tick, idx)?;
        }
        let sub = crate::i18n::tr_args("init.awakening.sub", &[("version", env!("CARGO_PKG_VERSION"))]);
        write_centered_colored(out, layout.cols, &sub, palette.steel, false)?;
    }

    let wave = synaptic_wave(32.min(layout.card_width.saturating_sub(8)), snap.tick);
    write_centered_wave(out, layout.cols, &wave, palette)?;

    if snap.step_total > 0 {
        write_evolution_timeline(out, layout.cols, snap, palette)?;
    }

    if !snap.telemetry.is_empty() {
        let ribbon = snap
            .telemetry
            .iter()
            .map(|(k, v)| format!("{k} {v}"))
            .collect::<Vec<_>>()
            .join("  ·  ");
        let clipped = truncate_str(&ribbon, layout.card_width, "…");
        write_centered_colored(out, layout.cols, &clipped, palette.steel, false)?;
    }

    queue!(out, Print("\r\n"))?;
    if clear_screen {
        queue!(out, EndSynchronizedUpdate)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render_select_frame(
    out: &mut Stdout,
    layout: Layout,
    palette: Palette,
    snap: &StageSnapshot,
    prompt: &str,
    items: &[String],
    selected: usize,
    scroll: usize,
    visible_cap: usize,
) -> Result<()> {
    queue!(out, BeginSynchronizedUpdate, Clear(ClearType::All), MoveTo(0, 0))?;
    render_cockpit_header(out, layout, palette, snap, false)?;

    let pad = " ".repeat(layout.left_pad);
    let inner = layout.inner_width();
    let header_title = if snap.step_title.is_empty() {
        crate::i18n::tr("init.stage.alignment_title")
    } else {
        format!("[{:02}/{:02}] {}", snap.step_current, snap.step_total, snap.step_title)
    };
    write_card_top(out, &pad, layout.card_width, &header_title, palette)?;
    write_card_blank(out, &pad, inner, palette)?;

    for note in &snap.notes {
        for wrapped in wrap_text(note, inner.saturating_sub(3)) {
            write_card_text(out, &pad, inner, &format!("- {wrapped}"), palette.steel, palette)?;
        }
    }
    if !snap.notes.is_empty() {
        write_card_blank(out, &pad, inner, palette)?;
    }

    let prompt_clean = strip_ansi_codes(prompt);
    let prompt_clipped = truncate_str(prompt_clean.trim(), inner.saturating_sub(2), "…");
    write_card_text(out, &pad, inner, &prompt_clipped, palette.ice, palette)?;
    write_card_blank(out, &pad, inner, palette)?;

    if scroll > 0 {
        let count = scroll.to_string();
        let msg = crate::i18n::tr_args("init.scroll.above", &[("count", &count)]);
        write_card_text(out, &pad, inner, &msg, palette.slate, palette)?;
    }

    let end = (scroll + visible_cap).min(items.len());
    for idx in scroll..end {
        let Some(raw_item) = items.get(idx) else {
            continue;
        };
        let is_active = idx == selected;
        let plain = strip_ansi_codes(raw_item);
        let max_label = inner.saturating_sub(4);
        let clipped = truncate_str(plain.trim(), max_label, "…");
        let used = 3 + measure_text_width(&clipped);
        let fill = " ".repeat(inner.saturating_sub(used));

        if is_active {
            queue!(
                out,
                Print(&pad),
                SetForegroundColor(palette.slate),
                Print("│ "),
                SetBackgroundColor(palette.ink_bg),
                SetForegroundColor(palette.cyan),
                SetAttribute(Attribute::Bold),
                Print(" > "),
                SetForegroundColor(palette.ice),
                Print(&clipped),
                Print(&fill),
                ResetColor,
                SetForegroundColor(palette.slate),
                Print(" │"),
                ResetColor,
                Print("\r\n"),
            )?;
        } else {
            queue!(
                out,
                Print(&pad),
                SetForegroundColor(palette.slate),
                Print("│ "),
                Print("   "),
                SetForegroundColor(palette.steel),
                Print(&clipped),
                Print(&fill),
                SetForegroundColor(palette.slate),
                Print(" │"),
                ResetColor,
                Print("\r\n"),
            )?;
        }
    }

    let below = items.len().saturating_sub(end);
    if below > 0 {
        let count = below.to_string();
        let msg = crate::i18n::tr_args("init.scroll.below", &[("count", &count)]);
        write_card_text(out, &pad, inner, &msg, palette.slate, palette)?;
    }

    write_card_blank(out, &pad, inner, palette)?;
    write_card_bottom(out, &pad, layout.card_width, palette)?;
    let theme_name = crate::ui_theme::active_theme().name();
    let lang_tag = crate::i18n::active_locale().tag();
    let hint = crate::i18n::tr_args("init.hint.select", &[("theme", theme_name), ("lang", lang_tag)]);
    write_centered_colored(out, layout.cols, &hint, palette.slate, false)?;
    queue!(out, EndSynchronizedUpdate)?;
    Ok(())
}

fn render_confirm_frame(
    out: &mut Stdout,
    layout: Layout,
    palette: Palette,
    snap: &StageSnapshot,
    prompt: &str,
    choice: bool,
) -> Result<()> {
    queue!(out, BeginSynchronizedUpdate, Clear(ClearType::All), MoveTo(0, 0))?;
    render_cockpit_header(out, layout, palette, snap, false)?;

    let pad = " ".repeat(layout.left_pad);
    let inner = layout.inner_width();
    let header_title = if snap.step_title.is_empty() {
        crate::i18n::tr("init.stage.confirmation_title")
    } else {
        format!("[{:02}/{:02}] {}", snap.step_current, snap.step_total, snap.step_title)
    };
    write_card_top(out, &pad, layout.card_width, &header_title, palette)?;
    write_card_blank(out, &pad, inner, palette)?;

    for note in &snap.notes {
        for wrapped in wrap_text(note, inner.saturating_sub(3)) {
            write_card_text(out, &pad, inner, &format!("- {wrapped}"), palette.steel, palette)?;
        }
    }
    if !snap.notes.is_empty() {
        write_card_blank(out, &pad, inner, palette)?;
    }

    let prompt_clean = strip_ansi_codes(prompt);
    for wrapped in wrap_text(prompt_clean.trim(), inner.saturating_sub(2)) {
        write_card_text(out, &pad, inner, &wrapped, palette.ice, palette)?;
    }
    write_card_blank(out, &pad, inner, palette)?;

    let yes_text = if choice {
        crate::i18n::tr("init.confirm.yes_active")
    } else {
        crate::i18n::tr("init.confirm.yes_idle")
    };
    let no_text = if !choice {
        crate::i18n::tr("init.confirm.no_active")
    } else {
        crate::i18n::tr("init.confirm.no_idle")
    };
    let toggle_width = measure_text_width(&yes_text) + 4 + measure_text_width(&no_text);
    let left_inner = inner.saturating_sub(toggle_width) / 2;
    let right_inner = inner.saturating_sub(left_inner + toggle_width);

    queue!(
        out,
        Print(&pad),
        SetForegroundColor(palette.slate),
        Print("│ "),
        Print(" ".repeat(left_inner)),
        SetBackgroundColor(if choice { palette.ink_bg } else { Color::Reset }),
        SetForegroundColor(if choice { palette.ice } else { palette.steel }),
        SetAttribute(if choice { Attribute::Bold } else { Attribute::Reset }),
        Print(&yes_text),
        ResetColor,
        Print("    "),
        SetForegroundColor(if !choice { palette.amber } else { palette.steel }),
        SetAttribute(if !choice { Attribute::Bold } else { Attribute::Reset }),
        Print(&no_text),
        ResetColor,
        Print(" ".repeat(right_inner)),
        SetForegroundColor(palette.slate),
        Print(" │"),
        ResetColor,
        Print("\r\n"),
    )?;

    write_card_blank(out, &pad, inner, palette)?;
    write_card_bottom(out, &pad, layout.card_width, palette)?;
    let theme_name = crate::ui_theme::active_theme().name();
    let lang_tag = crate::i18n::active_locale().tag();
    let hint = crate::i18n::tr_args("init.hint.confirm", &[("theme", theme_name), ("lang", lang_tag)]);
    write_centered_colored(out, layout.cols, &hint, palette.slate, false)?;
    queue!(out, EndSynchronizedUpdate)?;
    Ok(())
}

// ── Centered Summary Monolith Helpers ────────────────────────────

pub(super) fn print_summary_box(title: &str, rows: &[(String, String)], footer_lines: &[String]) {
    let palette = Palette::active();
    let layout = Layout::current();
    let mut out = stdout();
    let label_col = rows
        .iter()
        .map(|(k, _)| measure_text_width(k))
        .max()
        .unwrap_or(13)
        .clamp(13, 22);

    if !interactive_stage_enabled() {
        println!();
        println!("  === {title} ===");
        for (k, v) in rows {
            let pad_w = label_col.saturating_add(1).saturating_sub(measure_text_width(k));
            println!("    {k}{} {v}", " ".repeat(pad_w));
        }
        println!();
        for line in footer_lines {
            println!("  {line}");
        }
        return;
    }

    let snapshot = snapshot_state(0);
    let _ = render_cockpit_header(&mut out, layout, palette, &snapshot, true);
    let pad = " ".repeat(layout.left_pad);
    let inner = layout.inner_width();

    let _ = write_card_top(&mut out, &pad, layout.card_width, title, palette);
    let _ = write_card_blank(&mut out, &pad, inner, palette);
    for (key, value) in rows {
        let plain_val = strip_ansi_codes(value);
        let label_clipped = truncate_str(key, label_col, "…");
        let label_pad = " ".repeat(label_col.saturating_sub(measure_text_width(&label_clipped)));
        let label = format!("{label_clipped}{label_pad}");
        let max_val = inner.saturating_sub(label_col + 4);
        let clipped_val = truncate_str(plain_val.trim(), max_val, "…");
        let used = 1 + measure_text_width(&label) + 1 + measure_text_width(&clipped_val);
        let fill = " ".repeat(inner.saturating_sub(used));
        let _ = queue!(
            out,
            Print(&pad),
            SetForegroundColor(palette.slate),
            Print("│ "),
            Print(" "),
            SetForegroundColor(palette.steel),
            Print(&label),
            Print(" "),
            SetForegroundColor(palette.ice),
            Print(&clipped_val),
            Print(&fill),
            SetForegroundColor(palette.slate),
            Print(" │"),
            ResetColor,
            Print("\r\n"),
        );
    }
    let _ = write_card_blank(&mut out, &pad, inner, palette);
    let _ = write_card_bottom(&mut out, &pad, layout.card_width, palette);

    if !footer_lines.is_empty() {
        let _ = queue!(out, Print("\n"));
        for line in footer_lines {
            let _ = queue!(out, Print(&pad), Print("  "), Print(line), Print("\n"));
        }
    }
    let _ = queue!(out, Print("\n"));
    let _ = out.flush();
}

// ── Centered dialoguer Theme (Input / Password / non-TTY) ────────

struct CenteredStageTheme {
    pad: String,
}

impl CenteredStageTheme {
    fn current() -> Self {
        let pad = if interactive_stage_enabled() {
            " ".repeat(Layout::current().left_pad + 2)
        } else {
            "  ".to_string()
        };
        Self { pad }
    }
}

impl Theme for CenteredStageTheme {
    fn format_prompt(&self, f: &mut dyn fmt::Write, prompt: &str) -> fmt::Result {
        write!(
            f,
            "{}{} {}:",
            self.pad,
            console::style(">").color256(79).bold(),
            console::style(prompt).white().bold()
        )
    }

    fn format_error(&self, f: &mut dyn fmt::Write, err: &str) -> fmt::Result {
        write!(
            f,
            "{}{} {}",
            self.pad,
            console::style("[error]").red().bold(),
            console::style(err).red()
        )
    }

    fn format_confirm_prompt(&self, f: &mut dyn fmt::Write, prompt: &str, default: Option<bool>) -> fmt::Result {
        let hint = match default {
            Some(true) => "[Y/n]",
            Some(false) => "[y/N]",
            None => "[y/n]",
        };
        write!(
            f,
            "{}{} {} {} ",
            self.pad,
            console::style(">").color256(79).bold(),
            console::style(prompt).white().bold(),
            console::style(hint).dim()
        )
    }

    fn format_confirm_prompt_selection(
        &self,
        f: &mut dyn fmt::Write,
        prompt: &str,
        selection: Option<bool>,
    ) -> fmt::Result {
        let val = match selection {
            Some(true) => crate::i18n::tr("init.confirm.yes_short"),
            Some(false) => crate::i18n::tr("init.confirm.no_short"),
            None => String::new(),
        };
        write!(
            f,
            "{}{} {} {}",
            self.pad,
            console::style("[ok]").color256(79).bold(),
            console::style(prompt).dim(),
            console::style(val).color256(36)
        )
    }

    fn format_input_prompt(&self, f: &mut dyn fmt::Write, prompt: &str, default: Option<&str>) -> fmt::Result {
        match default {
            Some(default) => write!(
                f,
                "{}{} {} {}: ",
                self.pad,
                console::style(">").color256(79).bold(),
                console::style(prompt).white().bold(),
                console::style(format!("[{default}]")).dim()
            ),
            None => write!(
                f,
                "{}{} {}: ",
                self.pad,
                console::style(">").color256(79).bold(),
                console::style(prompt).white().bold()
            ),
        }
    }

    fn format_input_prompt_selection(&self, f: &mut dyn fmt::Write, prompt: &str, sel: &str) -> fmt::Result {
        write!(
            f,
            "{}{} {} {}",
            self.pad,
            console::style("[ok]").color256(79).bold(),
            console::style(prompt).dim(),
            console::style(sel).color256(36)
        )
    }

    fn format_password_prompt(&self, f: &mut dyn fmt::Write, prompt: &str) -> fmt::Result {
        write!(
            f,
            "{}{} {}: ",
            self.pad,
            console::style(">").color256(36).bold(),
            console::style(prompt).white().bold()
        )
    }

    fn format_password_prompt_selection(&self, f: &mut dyn fmt::Write, prompt: &str) -> fmt::Result {
        write!(
            f,
            "{}{} {} {}",
            self.pad,
            console::style("[ok]").color256(79).bold(),
            console::style(prompt).dim(),
            console::style(crate::i18n::tr("init.input.hidden")).dim()
        )
    }

    fn format_select_prompt(&self, f: &mut dyn fmt::Write, prompt: &str) -> fmt::Result {
        write!(
            f,
            "{}{} {}",
            self.pad,
            console::style(">").color256(79).bold(),
            console::style(prompt).white().bold()
        )
    }

    fn format_select_prompt_selection(&self, f: &mut dyn fmt::Write, prompt: &str, sel: &str) -> fmt::Result {
        write!(
            f,
            "{}{} {} {}",
            self.pad,
            console::style("[ok]").color256(79).bold(),
            console::style(prompt).dim(),
            console::style(sel).color256(36)
        )
    }

    fn format_select_prompt_item(&self, f: &mut dyn fmt::Write, text: &str, active: bool) -> fmt::Result {
        if active {
            write!(
                f,
                "{}{} {}",
                self.pad,
                console::style(">").color256(79).bold(),
                console::style(text).white().bold()
            )
        } else {
            write!(f, "{}  {}", self.pad, console::style(text).dim())
        }
    }
}

// ── Low-level Drawing & Typography Helpers ───────────────────────

fn phase_codename(current: u8, total: u8) -> String {
    let key = if total == 1 {
        "init.phase.signal_channels"
    } else {
        match current {
            1 => "init.phase.core_sanctum",
            2 => "init.phase.neural_link",
            3 => "init.phase.signal_channels",
            4 => "init.phase.relay_tunnel",
            5 => "init.phase.tool_matrix",
            6 => "init.phase.memory_lattice",
            7 => "init.phase.guardian_imprint",
            8 => "init.phase.decision_plane",
            9 => "init.phase.core_synthesis",
            _ => "init.phase.alignment",
        }
    };
    crate::i18n::tr(key)
}

const fn logo_row_color(row_idx: usize, palette: Palette) -> Color {
    match row_idx {
        0 | 1 => palette.cyan,
        2 | 3 => palette.azure,
        _ => palette.violet,
    }
}

fn decode_logo_row(row: &str, row_idx: usize, frame: usize, reveal_ratio: usize) -> String {
    let chars: Vec<char> = row.chars().collect();
    let len = chars.len().max(1);
    let mut out = String::with_capacity(row.len());
    for (col_idx, ch) in chars.iter().enumerate() {
        if *ch == ' ' {
            out.push(' ');
            continue;
        }
        let threshold = (col_idx * 100) / len + row_idx * 6;
        if reveal_ratio >= threshold {
            out.push(*ch);
        } else {
            let glyph_idx = (frame + col_idx * 3 + row_idx * 5) % CIPHER_GLYPHS.len();
            out.push(CIPHER_GLYPHS.get(glyph_idx).copied().unwrap_or('░'));
        }
    }
    out
}

fn synaptic_wave(width: usize, tick: usize) -> String {
    let mut wave = String::with_capacity(width * 3);
    for col in 0..width {
        let idx = (col + tick) % WAVE_GLYPHS.len();
        wave.push(WAVE_GLYPHS.get(idx).copied().unwrap_or('⣀'));
    }
    wave
}

fn write_centered_colored(out: &mut Stdout, cols: usize, text: &str, color: Color, bold: bool) -> Result<()> {
    let width = measure_text_width(text);
    let pad = " ".repeat(cols.saturating_sub(width) / 2);
    queue!(out, Print(&pad), SetForegroundColor(color))?;
    if bold {
        queue!(out, SetAttribute(Attribute::Bold))?;
    }
    queue!(out, Print(text), ResetColor, Print("\r\n"))?;
    Ok(())
}

fn write_centered_shimmer_row(
    out: &mut Stdout,
    cols: usize,
    row: &str,
    base_color: Color,
    shimmer_color: Color,
    tick: usize,
    row_idx: usize,
) -> Result<()> {
    let width = measure_text_width(row);
    let pad = " ".repeat(cols.saturating_sub(width) / 2);
    let sweep = (tick.wrapping_add(row_idx * 2)) % 42;
    queue!(out, Print(&pad), SetAttribute(Attribute::Bold))?;
    for (idx, ch) in row.chars().enumerate() {
        let lit = ch != ' ' && (idx == sweep || idx == sweep + 1);
        queue!(
            out,
            SetForegroundColor(if lit { shimmer_color } else { base_color }),
            Print(ch),
        )?;
    }
    queue!(out, ResetColor, Print("\r\n"))?;
    Ok(())
}

fn write_centered_scan_bar(out: &mut Stdout, cols: usize, width: usize, tick: usize, palette: Palette) -> Result<()> {
    let width = width.max(12);
    let span = width.saturating_sub(3).max(1);
    let cycle = span.saturating_mul(2);
    let phase = tick % cycle;
    let pos = if phase < span { phase } else { cycle - phase };
    let pad = " ".repeat(cols.saturating_sub(width) / 2);

    queue!(out, Print(&pad))?;
    for col in 0..width {
        if col == pos || col == pos + 1 || col == pos + 2 {
            let color = if col == pos + 1 { palette.ice } else { palette.cyan };
            queue!(out, SetForegroundColor(color), Print("━"))?;
        } else {
            queue!(out, SetForegroundColor(palette.slate), Print("─"))?;
        }
    }
    queue!(out, ResetColor, Print("\r\n"))?;
    Ok(())
}

fn write_centered_wave(out: &mut Stdout, cols: usize, wave: &str, palette: Palette) -> Result<()> {
    let chars: Vec<char> = wave.chars().collect();
    let pad = " ".repeat(cols.saturating_sub(chars.len()) / 2);
    let len = chars.len().max(1);
    queue!(out, Print(&pad))?;
    for (idx, ch) in chars.iter().enumerate() {
        let color = if idx < len / 3 {
            palette.cyan
        } else if idx < (len * 2) / 3 {
            palette.violet
        } else {
            palette.emerald
        };
        queue!(out, SetForegroundColor(color), Print(*ch))?;
    }
    queue!(out, ResetColor, Print("\r\n"))?;
    Ok(())
}

fn write_evolution_timeline(out: &mut Stdout, cols: usize, snap: &StageSnapshot, palette: Palette) -> Result<()> {
    let total = usize::from(snap.step_total);
    let current = usize::from(snap.step_current);
    let suffix = format!(
        "   {:02}/{:02} · {}",
        snap.step_current, snap.step_total, snap.step_code
    );
    let bar_width = total.saturating_mul(2) + 2;
    let total_width = bar_width + measure_text_width(&suffix);
    let pad = " ".repeat(cols.saturating_sub(total_width) / 2);
    let pulse_active = (snap.tick / 3) % 2 == 0;

    queue!(out, Print(&pad), SetForegroundColor(palette.slate), Print("["))?;
    for step in 1..=total {
        if step < current {
            queue!(out, SetForegroundColor(palette.emerald), Print("━━"))?;
        } else if step == current {
            queue!(
                out,
                SetForegroundColor(if pulse_active { palette.cyan } else { palette.ice }),
                SetAttribute(Attribute::Bold),
                Print(if pulse_active { "━●" } else { "━○" }),
                ResetColor,
            )?;
        } else {
            queue!(out, SetForegroundColor(palette.slate), Print("──"))?;
        }
    }
    queue!(
        out,
        SetForegroundColor(palette.slate),
        Print("]"),
        SetForegroundColor(palette.violet),
        SetAttribute(Attribute::Bold),
        Print(&suffix),
        ResetColor,
        Print("\r\n"),
    )?;
    Ok(())
}

fn write_card_top(out: &mut Stdout, pad: &str, width: usize, title: &str, palette: Palette) -> Result<()> {
    let clean = strip_ansi_codes(title);
    let max_title = width.saturating_sub(6);
    let clipped = truncate_str(clean.trim(), max_title, "…");
    let title_block = format!(" {clipped} ");
    let fill_len = width.saturating_sub(3 + measure_text_width(&title_block));
    queue!(
        out,
        Print(pad),
        SetForegroundColor(palette.slate),
        Print("╭─"),
        SetForegroundColor(palette.cyan),
        SetAttribute(Attribute::Bold),
        Print(&title_block),
        ResetColor,
        SetForegroundColor(palette.slate),
        Print("─".repeat(fill_len)),
        Print("╮"),
        ResetColor,
        Print("\r\n"),
    )?;
    Ok(())
}

fn write_card_bottom(out: &mut Stdout, pad: &str, width: usize, palette: Palette) -> Result<()> {
    queue!(
        out,
        Print(pad),
        SetForegroundColor(palette.slate),
        Print("╰"),
        Print("─".repeat(width.saturating_sub(2))),
        Print("╯"),
        ResetColor,
        Print("\r\n"),
    )?;
    Ok(())
}

fn write_card_blank(out: &mut Stdout, pad: &str, inner: usize, palette: Palette) -> Result<()> {
    queue!(
        out,
        Print(pad),
        SetForegroundColor(palette.slate),
        Print("│ "),
        Print(" ".repeat(inner)),
        Print(" │"),
        ResetColor,
        Print("\r\n"),
    )?;
    Ok(())
}

fn write_card_text(
    out: &mut Stdout,
    pad: &str,
    inner: usize,
    text: &str,
    color: Color,
    palette: Palette,
) -> Result<()> {
    let clipped = truncate_str(text, inner, "…");
    let fill = " ".repeat(inner.saturating_sub(measure_text_width(&clipped)));
    queue!(
        out,
        Print(pad),
        SetForegroundColor(palette.slate),
        Print("│ "),
        SetForegroundColor(color),
        Print(&clipped),
        Print(&fill),
        SetForegroundColor(palette.slate),
        Print(" │"),
        ResetColor,
        Print("\r\n"),
    )?;
    Ok(())
}

fn wrap_text(text: &str, max_width: usize) -> Vec<String> {
    let max_width = max_width.max(12);
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut cur_w = 0usize;

    for word in text.split_whitespace() {
        let word_w = measure_text_width(word);
        if word_w > max_width {
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                cur_w = 0;
            }
            for ch in word.chars() {
                let mut buf = [0u8; 4];
                let ch_w = measure_text_width(ch.encode_utf8(&mut buf));
                if cur_w + ch_w > max_width && !current.is_empty() {
                    lines.push(std::mem::take(&mut current));
                    cur_w = 0;
                }
                current.push(ch);
                cur_w += ch_w;
            }
        } else if current.is_empty() {
            current.push_str(word);
            cur_w = word_w;
        } else if cur_w + 1 + word_w <= max_width {
            current.push(' ');
            current.push_str(word);
            cur_w += 1 + word_w;
        } else {
            lines.push(std::mem::take(&mut current));
            current.push_str(word);
            cur_w = word_w;
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}
