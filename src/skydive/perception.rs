//! Real-time desktop (`macOS AXUIElement`) and mobile (`Android ViewHierarchy`) perception
//! contracts, privacy stripping, and bounded `DirtyTile` SHA-256 diffing for `PRX-Skydive`.
//!
//! Enforces strict ingress hygiene before any observation reaches `tv serve` or PRX:
//! - Applications listed in [`AxPrivacyFilter::excluded_apps`] are dropped at capture ingress.
//! - Password / secure input elements (`secure_input == true`, `AXSecureTextField`, etc.) have
//!   their text values and labels redacted deterministically.
//! - Visual screen changes are hashed per tile and capped to [`MAX_DIRTY_TILES_PER_FRAME`] so
//!   ephemeral perception rings stay strictly O(1) bounded.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::contracts::{DirtyTileRef, StateTick};

/// Maximum number of dirty visual tiles emitted per perception tick (bounds Zone C KV usage).
pub const MAX_DIRTY_TILES_PER_FRAME: usize = 64;

/// Maximum number of accessibility elements retained in one snapshot or delta payload.
pub const MAX_AX_ELEMENTS_PER_SNAPSHOT: usize = 256;

/// Redaction placeholder replacing stripped secure/password field content.
pub const SECURE_INPUT_REDACTED_PLACEHOLDER: &str = "[REDACTED_SECURE_INPUT]";

/// Axis-aligned screen coordinate bounding box in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Normalized macOS `AXUIElement` accessibility node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AxElementNode {
    pub element_id: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subrole: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<ScreenRect>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub secure_input: bool,
}

const fn default_true() -> bool {
    true
}

impl AxElementNode {
    /// Returns `true` when this element represents a password or secure text input field.
    #[must_use]
    pub fn is_secure_field(&self) -> bool {
        if self.secure_input {
            return true;
        }
        let role_lc = self.role.trim().to_ascii_lowercase();
        let subrole_lc = self
            .subrole
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        role_lc.contains("secure")
            || role_lc.contains("password")
            || subrole_lc.contains("secure")
            || subrole_lc.contains("password")
    }

    /// Return a privacy-sanitized copy where secure/password field text is strictly stripped.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        if !self.is_secure_field() {
            return self.clone();
        }
        Self {
            element_id: self.element_id.clone(),
            role: self.role.clone(),
            subrole: self.subrole.clone(),
            title: None,
            label: None,
            value_preview: Some(SECURE_INPUT_REDACTED_PLACEHOLDER.to_owned()),
            bounds: self.bounds,
            enabled: self.enabled,
            focused: self.focused,
            secure_input: true,
        }
    }
}

/// Captured desktop accessibility tree snapshot for one monotonic `frame_rev`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AxTreeSnapshot {
    pub frame_rev: u64,
    pub app_bundle_id: String,
    pub app_name: String,
    pub window_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_element_id: Option<String>,
    #[serde(default)]
    pub elements: Vec<AxElementNode>,
    pub captured_at_us: u64,
}

/// Ingress privacy filter enforcing `--exclude-app` blocking and password-field stripping.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AxPrivacyFilter {
    #[serde(default)]
    pub excluded_apps: Vec<String>,
    #[serde(default = "default_true")]
    pub redact_secure_fields: bool,
}

impl Default for AxPrivacyFilter {
    fn default() -> Self {
        Self {
            excluded_apps: vec![
                "com.apple.keychainaccess".to_owned(),
                "com.1password.1password".to_owned(),
                "com.bitwarden.desktop".to_owned(),
            ],
            redact_secure_fields: true,
        }
    }
}

/// Reason a perception snapshot was blocked at the privacy boundary.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PerceptionPrivacyError {
    #[error("application `{app}` is blocked by privacy exclusion policy")]
    ExcludedApp { app: String },
}

/// Result of applying [`AxPrivacyFilter`] to an [`AxTreeSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SanitizedAxSnapshot {
    pub snapshot: AxTreeSnapshot,
    pub redacted_secure_count: usize,
    pub truncated_elements_count: usize,
}

impl AxPrivacyFilter {
    /// Returns `true` when `app_bundle_id` or `app_name` matches an excluded application entry.
    #[must_use]
    pub fn is_app_excluded(&self, app_bundle_id: &str, app_name: &str) -> bool {
        let bundle = app_bundle_id.trim();
        let name = app_name.trim();
        self.excluded_apps.iter().any(|entry| {
            let pat = entry.trim();
            !pat.is_empty() && (bundle.eq_ignore_ascii_case(pat) || name.eq_ignore_ascii_case(pat))
        })
    }

    /// Filter and sanitize an [`AxTreeSnapshot`] fail-closed before any downstream consumer sees it.
    pub fn sanitize(&self, raw: &AxTreeSnapshot) -> Result<SanitizedAxSnapshot, PerceptionPrivacyError> {
        if self.is_app_excluded(&raw.app_bundle_id, &raw.app_name) {
            return Err(PerceptionPrivacyError::ExcludedApp {
                app: if raw.app_bundle_id.trim().is_empty() {
                    raw.app_name.clone()
                } else {
                    raw.app_bundle_id.clone()
                },
            });
        }
        let capped_len = raw.elements.len().min(MAX_AX_ELEMENTS_PER_SNAPSHOT);
        let truncated_elements_count = raw.elements.len().saturating_sub(capped_len);
        let mut elements = Vec::with_capacity(capped_len);
        let mut redacted_secure_count = 0usize;
        for node in raw.elements.iter().take(capped_len) {
            if self.redact_secure_fields && node.is_secure_field() {
                redacted_secure_count += 1;
                elements.push(node.sanitized());
            } else {
                elements.push(node.clone());
            }
        }
        Ok(SanitizedAxSnapshot {
            snapshot: AxTreeSnapshot {
                frame_rev: raw.frame_rev,
                app_bundle_id: raw.app_bundle_id.clone(),
                app_name: raw.app_name.clone(),
                window_title: raw.window_title.clone(),
                focused_element_id: raw.focused_element_id.clone(),
                elements,
                captured_at_us: raw.captured_at_us,
            },
            redacted_secure_count,
            truncated_elements_count,
        })
    }
}

/// Deterministic minimal diff between two consecutive sanitized [`AxTreeSnapshot`] frames.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AxTreeDelta {
    pub from_frame_rev: Option<u64>,
    pub to_frame_rev: u64,
    pub app_bundle_id: String,
    pub window_title: String,
    pub window_changed: bool,
    pub focus_changed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_element_id: Option<String>,
    #[serde(default)]
    pub added: Vec<AxElementNode>,
    #[serde(default)]
    pub updated: Vec<AxElementNode>,
    #[serde(default)]
    pub removed_ids: Vec<String>,
}

impl AxTreeDelta {
    /// Compute a deterministic delta between `previous` (if any) and `current`.
    #[must_use]
    pub fn compute(previous: Option<&AxTreeSnapshot>, current: &AxTreeSnapshot) -> Self {
        let Some(prev) = previous else {
            return Self {
                from_frame_rev: None,
                to_frame_rev: current.frame_rev,
                app_bundle_id: current.app_bundle_id.clone(),
                window_title: current.window_title.clone(),
                window_changed: true,
                focus_changed: current.focused_element_id.is_some(),
                focused_element_id: current.focused_element_id.clone(),
                added: current.elements.clone(),
                updated: Vec::new(),
                removed_ids: Vec::new(),
            };
        };

        let prev_map: BTreeMap<&str, &AxElementNode> = prev
            .elements
            .iter()
            .map(|node| (node.element_id.as_str(), node))
            .collect();
        let mut curr_ids = BTreeSet::new();
        let mut added = Vec::new();
        let mut updated = Vec::new();

        for node in &current.elements {
            curr_ids.insert(node.element_id.as_str());
            match prev_map.get(node.element_id.as_str()) {
                None => added.push(node.clone()),
                Some(old) if *old != node => updated.push(node.clone()),
                Some(_) => {}
            }
        }

        let removed_ids: Vec<String> = prev
            .elements
            .iter()
            .filter(|node| !curr_ids.contains(node.element_id.as_str()))
            .map(|node| node.element_id.clone())
            .collect();

        let window_changed = prev.app_bundle_id != current.app_bundle_id || prev.window_title != current.window_title;
        let focus_changed = prev.focused_element_id != current.focused_element_id;

        Self {
            from_frame_rev: Some(prev.frame_rev),
            to_frame_rev: current.frame_rev,
            app_bundle_id: current.app_bundle_id.clone(),
            window_title: current.window_title.clone(),
            window_changed,
            focus_changed,
            focused_element_id: current.focused_element_id.clone(),
            added,
            updated,
            removed_ids,
        }
    }

    /// Returns `true` when no UI element, window, or focus state changed.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        !self.window_changed
            && !self.focus_changed
            && self.added.is_empty()
            && self.updated.is_empty()
            && self.removed_ids.is_empty()
    }
}

/// Compact Android/iOS mobile view hierarchy node for unified cross-device perception.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MobileViewNode {
    pub node_id: String,
    pub class_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_desc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default)]
    pub clickable: bool,
    #[serde(default)]
    pub password: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<ScreenRect>,
}

impl MobileViewNode {
    /// Convert a mobile view node into the normalized [`AxElementNode`] representation,
    /// stripping password field text deterministically.
    #[must_use]
    pub fn into_sanitized_ax_node(self) -> AxElementNode {
        let raw = AxElementNode {
            element_id: self.node_id,
            role: self.class_name,
            subrole: self.resource_id,
            title: self.text,
            label: self.content_desc,
            value_preview: None,
            bounds: self.bounds,
            enabled: true,
            focused: false,
            secure_input: self.password,
        };
        raw.sanitized()
    }
}

/// Input tile slice fed into [`DirtyTileTracker::diff_tiles`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawTileFrame<'a> {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub pixels: &'a [u8],
}

/// Configuration bounding dirty-tile differential visual encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirtyTileConfig {
    pub max_tiles_per_frame: usize,
}

impl Default for DirtyTileConfig {
    fn default() -> Self {
        Self {
            max_tiles_per_frame: MAX_DIRTY_TILES_PER_FRAME,
        }
    }
}

/// Stateful per-tile SHA-256 tracker emitting only changed screen regions per frame.
#[derive(Clone, Debug, Default)]
pub struct DirtyTileTracker {
    config: DirtyTileConfig,
    previous_digests: BTreeMap<(u32, u32, u32, u32), String>,
}

impl DirtyTileTracker {
    #[must_use]
    pub fn new(config: DirtyTileConfig) -> Self {
        Self {
            config: DirtyTileConfig {
                max_tiles_per_frame: config.max_tiles_per_frame.clamp(1, MAX_DIRTY_TILES_PER_FRAME),
            },
            previous_digests: BTreeMap::new(),
        }
    }

    /// Hash `tiles` and return only those whose SHA-256 changed since the prior frame,
    /// clamped to `max_tiles_per_frame`.
    pub fn diff_tiles(&mut self, tiles: &[RawTileFrame<'_>]) -> Vec<DirtyTileRef> {
        let cap = self.config.max_tiles_per_frame.min(MAX_DIRTY_TILES_PER_FRAME);
        let mut dirty = Vec::with_capacity(tiles.len().min(cap));
        for tile in tiles {
            let key = (tile.x, tile.y, tile.width, tile.height);
            let digest = hex::encode(Sha256::digest(tile.pixels));
            let changed = self.previous_digests.get(&key).is_none_or(|prev| prev != &digest);
            if changed {
                self.previous_digests.insert(key, digest.clone());
                if dirty.len() < cap {
                    dirty.push(DirtyTileRef {
                        x: tile.x,
                        y: tile.y,
                        width: tile.width,
                        height: tile.height,
                        tile_sha256: digest,
                    });
                }
            }
        }
        dirty
    }

    /// Clear cached tile digests (for example when switching foreground windows or resetting Zone C).
    pub fn reset(&mut self) {
        self.previous_digests.clear();
    }
}

/// Stateful edge perception pipeline combining [`AxPrivacyFilter`], [`AxTreeDelta`],
/// and [`DirtyTileTracker`] to produce monotonic [`StateTick`] frames.
#[derive(Clone, Debug, Default)]
pub struct PerceptionPipeline {
    privacy_filter: AxPrivacyFilter,
    tile_tracker: DirtyTileTracker,
    last_snapshot: Option<AxTreeSnapshot>,
    next_frame_rev: u64,
}

impl PerceptionPipeline {
    #[must_use]
    pub fn new(privacy_filter: AxPrivacyFilter, tile_config: DirtyTileConfig) -> Self {
        Self {
            privacy_filter,
            tile_tracker: DirtyTileTracker::new(tile_config),
            last_snapshot: None,
            next_frame_rev: 0,
        }
    }

    #[must_use]
    pub const fn last_snapshot(&self) -> Option<&AxTreeSnapshot> {
        self.last_snapshot.as_ref()
    }

    #[must_use]
    pub const fn current_frame_rev(&self) -> u64 {
        self.next_frame_rev
    }

    /// Process a captured desktop/mobile accessibility snapshot, raw tile batch, and optional
    /// partial ASR transcript into a privacy-checked [`StateTick`] and [`AxTreeDelta`].
    pub fn ingest_observation(
        &mut self,
        raw_snapshot: &AxTreeSnapshot,
        raw_tiles: &[RawTileFrame<'_>],
        audio_partial: Option<String>,
        six_clocks_t0_us: u64,
    ) -> Result<(StateTick, AxTreeDelta, usize), PerceptionPrivacyError> {
        let sanitized = self.privacy_filter.sanitize(raw_snapshot)?;
        let mut snapshot = sanitized.snapshot;
        let frame_rev = self.next_frame_rev.saturating_add(1).max(snapshot.frame_rev);
        snapshot.frame_rev = frame_rev;
        self.next_frame_rev = frame_rev;

        let delta = AxTreeDelta::compute(self.last_snapshot.as_ref(), &snapshot);
        if delta.window_changed {
            self.tile_tracker.reset();
        }
        let dirty_tiles = self.tile_tracker.diff_tiles(raw_tiles);
        let ax_tree_delta = serde_json::to_string(&delta).ok();
        self.last_snapshot = Some(snapshot);

        let tick = StateTick {
            frame_rev,
            audio_partial,
            ax_tree_delta,
            dirty_tiles,
            six_clocks_t0_us,
        };
        Ok((tick, delta, sanitized.redacted_secure_count))
    }
}
