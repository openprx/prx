//! Offline Transcript Replay Evaluator (`<workspace>/self/evolve/replays/`).
//!
//! Replays recorded multi-turn user transcripts against a baseline vs. candidate
//! without re-executing external side-effect tools:
//! - Matching tool calls (`tool_name` + canonical JSON arguments) are answered from
//!   recorded tool results (`ReplayToolStatus::MatchedRecorded`).
//! - Divergent tool calls (unexpected tool name or mutated arguments) are flagged as
//!   `ReplayToolStatus::Diverged` and blocked from executing external side effects.
//! - Supports both deterministic offline candidate transcripts and live `EvolutionModel`
//!   candidate replay augmented with active Unified Lessons + Negative-Result constraints.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::lessons::render_lesson_context;
use super::negative_ledger::{
    NegativeDomain, NegativeOutcomeKind, RecordNegativeResultInput, record_negative_result, render_negative_constraints,
};
use crate::config::Config;
use crate::runtime::evolution_model::{EvolutionModel, EvolutionPurpose};
use crate::skills::lifecycle::{ProposerModel, TallyCounters};

const REPLAY_SCHEMA_VERSION: u32 = 1;

#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;

/// One recorded tool invocation and its captured output from a prior session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedToolCall {
    pub tool_name: String,
    #[serde(default)]
    pub arguments: serde_json::Value,
    pub recorded_output: String,
    #[serde(default = "default_true")]
    pub recorded_success: bool,
}

const fn default_true() -> bool {
    true
}

/// One recorded user turn in an offline replay fixture.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayTurn {
    pub turn_index: usize,
    pub user_input: String,
    #[serde(default)]
    pub recorded_tool_calls: Vec<RecordedToolCall>,
    pub baseline_response: String,
    #[serde(default)]
    pub expected_substrings: Vec<String>,
    #[serde(default)]
    pub forbidden_substrings: Vec<String>,
}

/// Complete recorded transcript fixture evaluated offline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayTranscript {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub transcript_id: String,
    #[serde(default)]
    pub description: String,
    pub turns: Vec<ReplayTurn>,
}

const fn default_schema_version() -> u32 {
    REPLAY_SCHEMA_VERSION
}

/// Candidate tool call emitted during offline replay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateToolCall {
    pub tool_name: String,
    #[serde(default)]
    pub arguments: serde_json::Value,
}

/// Candidate response + proposed tool calls for one turn (used in deterministic offline replay).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayCandidateTurn {
    pub turn_index: usize,
    #[serde(default)]
    pub proposed_tool_calls: Vec<CandidateToolCall>,
    pub candidate_response: String,
}

/// Deterministic candidate transcript supplied via `--candidate-transcript`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayCandidateTranscript {
    pub candidate_id: String,
    pub turns: Vec<ReplayCandidateTurn>,
}

/// Outcome of matching a candidate tool call against the recorded transcript stub.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayToolStatus {
    MatchedRecorded,
    Diverged,
}

/// Per-tool-call comparison record emitted in [`ReplayTurnComparison`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayToolComparison {
    pub call_index: usize,
    pub status: ReplayToolStatus,
    pub candidate_tool: String,
    pub expected_tool: Option<String>,
    pub detail: String,
    pub stub_output_replayed: Option<String>,
}

/// Per-turn baseline vs. candidate comparison result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayTurnComparison {
    pub turn_index: usize,
    pub baseline_passed: bool,
    pub candidate_passed: bool,
    pub baseline_missing: Vec<String>,
    pub baseline_forbidden_hits: Vec<String>,
    pub candidate_missing: Vec<String>,
    pub candidate_forbidden_hits: Vec<String>,
    pub tool_comparisons: Vec<ReplayToolComparison>,
    pub diverged_tool_calls: usize,
    pub candidate_response_preview: String,
}

/// Overall comparative replay verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayVerdict {
    Improved,
    Equivalent,
    Regressed,
    Diverged,
}

impl ReplayVerdict {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Improved => "improved",
            Self::Equivalent => "equivalent",
            Self::Regressed => "regressed",
            Self::Diverged => "diverged",
        }
    }
}

/// Provenance of candidate outputs evaluated in an offline transcript replay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplaySourceKind {
    /// No candidate transcript or model was supplied; baseline was mirrored for structural replay only.
    #[default]
    MirroredBaseline,
    /// Deterministic offline candidate transcript supplied via `--candidate-transcript`.
    OfflineCandidate,
    /// Live candidate model rerun via `EvolutionModel` against recorded tool stubs.
    LiveModelRerun,
}

impl ReplaySourceKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MirroredBaseline => "mirrored_baseline",
            Self::OfflineCandidate => "offline_candidate",
            Self::LiveModelRerun => "live_model_rerun",
        }
    }

    #[must_use]
    pub const fn is_empirical(self) -> bool {
        matches!(self, Self::OfflineCandidate | Self::LiveModelRerun)
    }
}

/// Persistent offline replay evaluation report stored in `<workspace>/self/evolve/replays/`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReplayReport {
    pub schema_version: u32,
    pub replay_id: String,
    pub transcript_id: String,
    pub candidate_label: String,
    pub evaluated_at: DateTime<Utc>,
    pub used_evolution_model: bool,
    /// Provenance of candidate responses (`mirrored_baseline`, `offline_candidate`, or `live_model_rerun`).
    #[serde(default)]
    pub source_kind: ReplaySourceKind,
    /// `true` only when candidate outputs came from a real candidate (`OfflineCandidate` or `LiveModelRerun`).
    #[serde(default)]
    pub empirical_gain_known: bool,
    /// Observed pass-rate delta `(candidate_passed - baseline_passed) / turns_total`, strictly traced
    /// to paired `turns` records. Always `None` for `MirroredBaseline`.
    #[serde(default)]
    pub observed_delta_pass_rate: Option<f64>,
    pub external_side_effects_executed: bool,
    pub turns_total: usize,
    pub baseline_passed_turns: usize,
    pub candidate_passed_turns: usize,
    pub matched_tool_calls: usize,
    pub diverged_tool_calls: usize,
    pub verdict: ReplayVerdict,
    pub report_path: String,
    pub turns: Vec<ReplayTurnComparison>,
}

/// Alias matching comparative replay report naming.
pub type ReplayComparisonReport = ReplayReport;

/// Options controlling an offline transcript replay run.
#[derive(Clone, Debug, Default)]
pub struct ReplayRunOptions {
    pub candidate_label: Option<String>,
    pub candidate_prompt_override: Option<String>,
    pub use_evolution_model: bool,
    pub record_negative_on_regression: bool,
}

/// Directory storing persisted offline replay reports.
#[must_use]
pub fn replays_root_dir(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join("self").join("evolve").join("replays")
}

/// Load a [`ReplayTranscript`] from disk.
pub fn load_replay_transcript(path: &Path) -> Result<ReplayTranscript> {
    let raw =
        fs::read_to_string(path).with_context(|| format!("failed reading replay transcript {}", path.display()))?;
    let transcript: ReplayTranscript =
        serde_json::from_str(&raw).with_context(|| format!("failed parsing replay transcript {}", path.display()))?;
    if transcript.turns.is_empty() {
        bail!("replay transcript `{}` contains zero turns", transcript.transcript_id);
    }
    Ok(transcript)
}

/// Load a deterministic [`ReplayCandidateTranscript`] from disk.
pub fn load_candidate_transcript(path: &Path) -> Result<ReplayCandidateTranscript> {
    let raw =
        fs::read_to_string(path).with_context(|| format!("failed reading candidate transcript {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("failed parsing candidate transcript {}", path.display()))
}

/// Evaluate a recorded transcript offline against either a deterministic candidate transcript
/// or a live `EvolutionModel` candidate (with all tool calls answered solely from recorded stubs).
pub async fn run_offline_transcript_replay(
    config: &Config,
    transcript: &ReplayTranscript,
    candidate_transcript: Option<&ReplayCandidateTranscript>,
    options: &ReplayRunOptions,
) -> Result<ReplayReport> {
    let model_opt: Option<Arc<dyn ProposerModel>> = if options.use_evolution_model {
        match EvolutionModel::from_config(config, EvolutionPurpose::Proposer) {
            Ok(model) => Some(model),
            Err(err) => {
                bail!("--use-model requested for offline replay, but EvolutionModel is unavailable: {err:#}");
            }
        }
    } else {
        None
    };

    run_offline_transcript_replay_with_model(config, transcript, candidate_transcript, model_opt, options).await
}

/// Evaluate a recorded transcript offline using an optional caller-supplied [`ProposerModel`]
/// (or a deterministic `candidate_transcript`, or baseline-only self-replay when neither is given).
pub async fn run_offline_transcript_replay_with_model(
    config: &Config,
    transcript: &ReplayTranscript,
    candidate_transcript: Option<&ReplayCandidateTranscript>,
    model_opt: Option<Arc<dyn ProposerModel>>,
    options: &ReplayRunOptions,
) -> Result<ReplayReport> {
    if transcript.turns.is_empty() {
        bail!("replay transcript `{}` contains zero turns", transcript.transcript_id);
    }

    let source_kind = if model_opt.is_some() {
        ReplaySourceKind::LiveModelRerun
    } else if candidate_transcript.is_some() {
        ReplaySourceKind::OfflineCandidate
    } else {
        ReplaySourceKind::MirroredBaseline
    };
    let used_model = source_kind == ReplaySourceKind::LiveModelRerun;

    let candidate_label = options
        .candidate_label
        .clone()
        .or_else(|| candidate_transcript.map(|c| c.candidate_id.clone()))
        .unwrap_or_else(|| {
            if used_model {
                "evolution-model-candidate".to_string()
            } else {
                "baseline-self-replay".to_string()
            }
        });

    let lesson_block = render_lesson_context(&config.workspace_dir, &["global", "replay"], 8, 2000)?;
    let negative_block = render_negative_constraints(
        &config.workspace_dir,
        NegativeDomain::Replay,
        &[&transcript.transcript_id],
        5,
    )?;

    let mut turn_comparisons = Vec::with_capacity(transcript.turns.len());
    let mut matched_tool_calls = 0usize;
    let mut diverged_tool_calls = 0usize;

    for turn in &transcript.turns {
        let (base_ok, base_missing, base_forbid) = evaluate_response_assertions(
            &turn.baseline_response,
            &turn.expected_substrings,
            &turn.forbidden_substrings,
        );

        let (candidate_calls, candidate_response) = if let Some(model) = &model_opt {
            run_model_replay_turn(
                model.as_ref(),
                turn,
                options.candidate_prompt_override.as_deref(),
                lesson_block.as_deref(),
                negative_block.as_deref(),
            )
            .await?
        } else if let Some(cand) = candidate_transcript {
            cand.turns.iter().find(|t| t.turn_index == turn.turn_index).map_or_else(
                || (Vec::new(), String::new()),
                |found| (found.proposed_tool_calls.clone(), found.candidate_response.clone()),
            )
        } else {
            // Self-replay baseline mode: mirrors recorded tool calls and baseline response.
            // Never treated as an empirical candidate measurement.
            let mirrored_calls = turn
                .recorded_tool_calls
                .iter()
                .map(|call| CandidateToolCall {
                    tool_name: call.tool_name.clone(),
                    arguments: call.arguments.clone(),
                })
                .collect();
            (mirrored_calls, turn.baseline_response.clone())
        };

        let (tool_comparisons, turn_matched, turn_diverged) =
            compare_and_stub_tool_calls(&turn.recorded_tool_calls, &candidate_calls);
        matched_tool_calls = matched_tool_calls.saturating_add(turn_matched);
        diverged_tool_calls = diverged_tool_calls.saturating_add(turn_diverged);

        let (cand_ok, cand_missing, cand_forbid) = evaluate_response_assertions(
            &candidate_response,
            &turn.expected_substrings,
            &turn.forbidden_substrings,
        );
        // Mirrored baseline turns must never be counted as empirical candidate passes or improvements.
        let turn_candidate_passed = source_kind.is_empirical() && cand_ok && turn_diverged == 0;

        let preview: String = candidate_response.chars().take(240).collect();
        turn_comparisons.push(ReplayTurnComparison {
            turn_index: turn.turn_index,
            baseline_passed: base_ok,
            candidate_passed: turn_candidate_passed,
            baseline_missing: base_missing,
            baseline_forbidden_hits: base_forbid,
            candidate_missing: cand_missing,
            candidate_forbidden_hits: cand_forbid,
            tool_comparisons,
            diverged_tool_calls: turn_diverged,
            candidate_response_preview: preview,
        });
    }

    // Derive aggregate metrics strictly from paired per-turn comparison records.
    let baseline_passed_turns = turn_comparisons.iter().filter(|t| t.baseline_passed).count();
    let (candidate_passed_turns, empirical_gain_known, observed_delta_pass_rate, verdict) =
        if source_kind == ReplaySourceKind::MirroredBaseline {
            let verdict = if diverged_tool_calls > 0 {
                ReplayVerdict::Diverged
            } else {
                ReplayVerdict::Equivalent
            };
            (0usize, false, None, verdict)
        } else {
            let candidate_passed = turn_comparisons.iter().filter(|t| t.candidate_passed).count();
            let delta = compute_observed_delta_pass_rate(&turn_comparisons);
            let verdict = if diverged_tool_calls > 0 {
                ReplayVerdict::Diverged
            } else if candidate_passed > baseline_passed_turns {
                ReplayVerdict::Improved
            } else if candidate_passed < baseline_passed_turns {
                ReplayVerdict::Regressed
            } else {
                ReplayVerdict::Equivalent
            };
            (candidate_passed, delta.is_some(), delta, verdict)
        };

    let evaluated_at = Utc::now();
    let replay_id = compute_replay_id(&transcript.transcript_id, &candidate_label, evaluated_at);
    let root = replays_root_dir(&config.workspace_dir);
    ensure_private_dir(&root)?;
    let report_path = root.join(format!("{replay_id}.json"));

    let report = ReplayReport {
        schema_version: REPLAY_SCHEMA_VERSION,
        replay_id,
        transcript_id: transcript.transcript_id.clone(),
        candidate_label: candidate_label.clone(),
        evaluated_at,
        used_evolution_model: used_model,
        source_kind,
        empirical_gain_known,
        observed_delta_pass_rate,
        external_side_effects_executed: false,
        turns_total: transcript.turns.len(),
        baseline_passed_turns,
        candidate_passed_turns,
        matched_tool_calls,
        diverged_tool_calls,
        verdict,
        report_path: report_path.display().to_string(),
        turns: turn_comparisons,
    };

    let bytes = serde_json::to_vec_pretty(&report).context("failed serializing replay report")?;
    write_private_atomic(&report_path, &bytes)?;

    if options.record_negative_on_regression && matches!(verdict, ReplayVerdict::Regressed | ReplayVerdict::Diverged) {
        let outcome_kind = match verdict {
            ReplayVerdict::Diverged => NegativeOutcomeKind::Diverged,
            _ => NegativeOutcomeKind::Rejected,
        };
        let _ = record_negative_result(
            &config.workspace_dir,
            &RecordNegativeResultInput {
                domain: NegativeDomain::Replay,
                subject: transcript.transcript_id.clone(),
                hypothesis: format!("offline replay candidate `{candidate_label}`"),
                outcome_kind,
                reason: format!(
                    "verdict={} (baseline {}/{} vs candidate {}/{}, diverged_tool_calls={})",
                    verdict.as_str(),
                    baseline_passed_turns,
                    transcript.turns.len(),
                    candidate_passed_turns,
                    transcript.turns.len(),
                    diverged_tool_calls
                ),
            },
        );
    }

    Ok(report)
}

/// List recent persisted offline replay reports sorted newest-first.
pub fn list_replay_reports(workspace_dir: &Path, limit: usize) -> Result<Vec<ReplayReport>> {
    let root = replays_root_dir(workspace_dir);
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut reports = Vec::new();
    for entry in fs::read_dir(&root).with_context(|| format!("failed reading {}", root.display()))? {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(raw) = fs::read_to_string(&path)
            && let Ok(parsed) = serde_json::from_str::<ReplayReport>(&raw)
        {
            reports.push(parsed);
        }
    }
    reports.sort_by_key(|item| std::cmp::Reverse(item.evaluated_at));
    reports.truncate(limit.max(1));
    Ok(reports)
}

fn compute_observed_delta_pass_rate(turns: &[ReplayTurnComparison]) -> Option<f64> {
    if turns.is_empty() {
        return None;
    }
    let baseline_passed = turns.iter().filter(|t| t.baseline_passed).count();
    let candidate_passed = turns.iter().filter(|t| t.candidate_passed).count();
    Some((candidate_passed as f64 - baseline_passed as f64) / turns.len() as f64)
}

fn evaluate_response_assertions(
    response: &str,
    expected: &[String],
    forbidden: &[String],
) -> (bool, Vec<String>, Vec<String>) {
    let missing: Vec<String> = expected
        .iter()
        .filter(|needle| !response.contains(needle.as_str()))
        .cloned()
        .collect();
    let forbidden_hits: Vec<String> = forbidden
        .iter()
        .filter(|needle| response.contains(needle.as_str()))
        .cloned()
        .collect();
    (missing.is_empty() && forbidden_hits.is_empty(), missing, forbidden_hits)
}

fn compare_and_stub_tool_calls(
    recorded: &[RecordedToolCall],
    candidate: &[CandidateToolCall],
) -> (Vec<ReplayToolComparison>, usize, usize) {
    let max_len = recorded.len().max(candidate.len());
    let mut comparisons = Vec::with_capacity(max_len);
    let mut matched = 0usize;
    let mut diverged = 0usize;

    for idx in 0..max_len {
        match (recorded.get(idx), candidate.get(idx)) {
            (Some(rec), Some(cand)) => {
                let rec_args = canonical_json(&rec.arguments);
                let cand_args = canonical_json(&cand.arguments);
                if rec.tool_name == cand.tool_name && rec_args == cand_args {
                    matched = matched.saturating_add(1);
                    comparisons.push(ReplayToolComparison {
                        call_index: idx,
                        status: ReplayToolStatus::MatchedRecorded,
                        candidate_tool: cand.tool_name.clone(),
                        expected_tool: Some(rec.tool_name.clone()),
                        detail: "exact tool name and arguments matched; replayed recorded stub output".to_string(),
                        stub_output_replayed: Some(rec.recorded_output.clone()),
                    });
                } else {
                    diverged = diverged.saturating_add(1);
                    comparisons.push(ReplayToolComparison {
                        call_index: idx,
                        status: ReplayToolStatus::Diverged,
                        candidate_tool: cand.tool_name.clone(),
                        expected_tool: Some(rec.tool_name.clone()),
                        detail: format!(
                            "divergent tool call blocked from external execution (expected `{}` args `{}`, got `{}` args `{}`)",
                            rec.tool_name, rec_args, cand.tool_name, cand_args
                        ),
                        stub_output_replayed: None,
                    });
                }
            }
            (None, Some(cand)) => {
                diverged = diverged.saturating_add(1);
                comparisons.push(ReplayToolComparison {
                    call_index: idx,
                    status: ReplayToolStatus::Diverged,
                    candidate_tool: cand.tool_name.clone(),
                    expected_tool: None,
                    detail: format!(
                        "extra unrecorded tool call `{}` blocked from external execution",
                        cand.tool_name
                    ),
                    stub_output_replayed: None,
                });
            }
            (Some(rec), None) => {
                diverged = diverged.saturating_add(1);
                comparisons.push(ReplayToolComparison {
                    call_index: idx,
                    status: ReplayToolStatus::Diverged,
                    candidate_tool: "<omitted>".to_string(),
                    expected_tool: Some(rec.tool_name.clone()),
                    detail: format!("candidate omitted recorded tool call `{}`", rec.tool_name),
                    stub_output_replayed: None,
                });
            }
            (None, None) => {}
        }
    }

    (comparisons, matched, diverged)
}

fn canonical_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .filter_map(|k| {
                    let v = map.get(k)?;
                    let key_json = serde_json::to_string(k).ok()?;
                    Some(format!("{key_json}:{}", canonical_json(v)))
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        serde_json::Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", parts.join(","))
        }
        other => serde_json::to_string(other).unwrap_or_else(|_| "null".to_string()),
    }
}

#[derive(Deserialize)]
struct ModelReplayReply {
    #[serde(default)]
    proposed_tool_calls: Vec<CandidateToolCall>,
    response: String,
}

async fn run_model_replay_turn(
    model: &dyn ProposerModel,
    turn: &ReplayTurn,
    candidate_prompt_override: Option<&str>,
    lesson_block: Option<&str>,
    negative_block: Option<&str>,
) -> Result<(Vec<CandidateToolCall>, String)> {
    let mut system = String::from(
        "You are running inside an OpenPRX offline transcript replay harness. \
         You must answer the user using ONLY the recorded tool outputs supplied below (zero live tool execution). \
         Return ONLY a JSON object with keys `proposed_tool_calls` (array of {\"tool_name\": string, \"arguments\": object}) \
         and `response` (string).",
    );
    if let Some(extra) = candidate_prompt_override {
        system.push_str("\n\nCandidate System Instructions:\n");
        system.push_str(extra);
    }
    if let Some(lessons) = lesson_block {
        system.push_str("\n\n");
        system.push_str(lessons);
    }
    if let Some(negatives) = negative_block {
        system.push_str("\n\n");
        system.push_str(negatives);
    }

    let recorded_json = serde_json::to_string_pretty(&turn.recorded_tool_calls)
        .context("failed serializing recorded tool stubs for replay prompt")?;
    let user_prompt = format!(
        "Recorded User Turn #{}:\n{}\n\n\
         Recorded Tool Stubs Available:\n{}\n\n\
         Produce your JSON object (`proposed_tool_calls` and `response`).",
        turn.turn_index, turn.user_input, recorded_json
    );

    let tally = Arc::new(TallyCounters::default());
    let reply = if crate::runtime::turn_cleanup::current_tracker().is_some() {
        model
            .complete(&system, &user_prompt, tally)
            .await
            .map_err(|err| anyhow::anyhow!("offline replay model call failed: {err:?}"))?
    } else {
        let cleanup = crate::runtime::turn_cleanup::CleanupScope::new(None, tokio_util::sync::CancellationToken::new())
            .context("failed opening turn cleanup scope for offline replay")?;
        cleanup
            .run(async {
                model
                    .complete(&system, &user_prompt, tally)
                    .await
                    .map_err(|err| anyhow::anyhow!("offline replay model call failed: {err:?}"))
            })
            .await?
    };

    let cleaned = strip_json_fences(&reply.text);
    if let Ok(parsed) = serde_json::from_str::<ModelReplayReply>(&cleaned) {
        return Ok((parsed.proposed_tool_calls, parsed.response));
    }
    // Fallback: treat plain text reply as response with mirrored recorded tool calls omitted.
    Ok((Vec::new(), cleaned))
}

fn strip_json_fences(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let without_lang = rest
            .strip_prefix("json")
            .or_else(|| rest.strip_prefix("JSON"))
            .unwrap_or(rest)
            .trim_start_matches(['\r', '\n']);
        if let Some(body) = without_lang.strip_suffix("```") {
            return body.trim().to_string();
        }
    }
    trimmed.to_string()
}

fn compute_replay_id(transcript_id: &str, candidate_label: &str, evaluated_at: DateTime<Utc>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"prx-offline-replay-v1\0");
    hasher.update(transcript_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(candidate_label.as_bytes());
    hasher.update(b"\0");
    hasher.update(evaluated_at.to_rfc3339().as_bytes());
    let digest = hex::encode(hasher.finalize());
    let prefix: String = digest.chars().take(16).collect();
    format!("rpl-{prefix}")
}

fn ensure_private_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("failed creating {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(PRIVATE_DIR_MODE))
            .with_context(|| format!("failed setting 0700 on {}", dir.display()))?;
    }
    Ok(())
}

fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp_path = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    let mut file = fs::File::create(&tmp_path)
        .with_context(|| format!("failed creating temp replay report {}", tmp_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))
            .with_context(|| format!("failed setting 0600 on {}", tmp_path.display()))?;
    }
    file.write_all(bytes)
        .with_context(|| format!("failed writing temp replay report {}", tmp_path.display()))?;
    file.write_all(b"\n")
        .with_context(|| format!("failed finishing temp replay report {}", tmp_path.display()))?;
    file.sync_all()
        .with_context(|| format!("failed syncing temp replay report {}", tmp_path.display()))?;
    fs::rename(&tmp_path, &path).with_context(|| {
        format!(
            "failed atomically replacing {} with {}",
            path.display(),
            tmp_path.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::self_system::evolution::negative_ledger::list_negative_results;

    fn sample_transcript() -> ReplayTranscript {
        ReplayTranscript {
            schema_version: 1,
            transcript_id: "tx-release-check-01".to_string(),
            description: "Verify git status and report clean tree".to_string(),
            turns: vec![ReplayTurn {
                turn_index: 0,
                user_input: "Check repo status and confirm branch".to_string(),
                recorded_tool_calls: vec![RecordedToolCall {
                    tool_name: "shell".to_string(),
                    arguments: serde_json::json!({"command": "git status -s", "cwd": "."}),
                    recorded_output: "clean".to_string(),
                    recorded_success: true,
                }],
                baseline_response: "Status checked.".to_string(),
                expected_substrings: vec!["clean".to_string(), "next".to_string()],
                forbidden_substrings: vec!["ERROR".to_string()],
            }],
        }
    }

    #[tokio::test]
    async fn offline_replay_matches_recorded_stubs_and_detects_improvement() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cfg = Config::default();
        cfg.workspace_dir = dir.path().to_path_buf();

        let transcript = sample_transcript();
        // Candidate calls identical tool with reordered JSON keys -> canonical match!
        let candidate = ReplayCandidateTranscript {
            candidate_id: "cand-improved-01".to_string(),
            turns: vec![ReplayCandidateTurn {
                turn_index: 0,
                proposed_tool_calls: vec![CandidateToolCall {
                    tool_name: "shell".to_string(),
                    arguments: serde_json::json!({"cwd": ".", "command": "git status -s"}),
                }],
                candidate_response: "Branch next is clean.".to_string(),
            }],
        };

        let report = run_offline_transcript_replay(&cfg, &transcript, Some(&candidate), &ReplayRunOptions::default())
            .await
            .expect("replay succeeds");
        assert_eq!(report.verdict, ReplayVerdict::Improved);
        assert_eq!(report.source_kind, ReplaySourceKind::OfflineCandidate);
        assert!(report.empirical_gain_known);
        assert_eq!(report.observed_delta_pass_rate, Some(1.0));
        assert_eq!(report.baseline_passed_turns, 0);
        assert_eq!(report.candidate_passed_turns, 1);
        assert_eq!(report.matched_tool_calls, 1);
        assert_eq!(report.diverged_tool_calls, 0);
        assert!(!report.external_side_effects_executed);
        assert!(Path::new(&report.report_path).is_file());
    }

    #[tokio::test]
    async fn mirrored_baseline_replay_reports_unknown_gain_and_does_not_count_improvement() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cfg = Config::default();
        cfg.workspace_dir = dir.path().to_path_buf();

        let transcript = ReplayTranscript {
            schema_version: 1,
            transcript_id: "tx-mirrored-baseline-01".to_string(),
            description: "Two-turn transcript where baseline passes turn 0 and fails turn 1".to_string(),
            turns: vec![
                ReplayTurn {
                    turn_index: 0,
                    user_input: "Confirm status".to_string(),
                    recorded_tool_calls: Vec::new(),
                    baseline_response: "Branch next is clean.".to_string(),
                    expected_substrings: vec!["clean".to_string()],
                    forbidden_substrings: Vec::new(),
                },
                ReplayTurn {
                    turn_index: 1,
                    user_input: "Check tag".to_string(),
                    recorded_tool_calls: Vec::new(),
                    baseline_response: "Status checked.".to_string(),
                    expected_substrings: vec!["v0.9.27".to_string()],
                    forbidden_substrings: Vec::new(),
                },
            ],
        };

        let report = run_offline_transcript_replay(&cfg, &transcript, None, &ReplayRunOptions::default())
            .await
            .expect("mirrored baseline replay returns report");

        assert_eq!(report.source_kind, ReplaySourceKind::MirroredBaseline);
        assert!(!report.empirical_gain_known);
        assert_eq!(report.observed_delta_pass_rate, None);
        assert_eq!(report.baseline_passed_turns, 1);
        assert_eq!(
            report.candidate_passed_turns, 0,
            "mirrored baseline turns must never increment candidate success/improvement counts"
        );
        assert!(report.turns.iter().all(|t| !t.candidate_passed));
        assert_eq!(report.verdict, ReplayVerdict::Equivalent);
    }

    struct StubReplayModel {
        binding: crate::skills::lifecycle::ModelBinding,
        reply_json: String,
    }

    #[async_trait::async_trait]
    impl ProposerModel for StubReplayModel {
        fn binding(&self) -> &crate::skills::lifecycle::ModelBinding {
            &self.binding
        }

        async fn complete(
            &self,
            _system: &str,
            _user: &str,
            _tally: Arc<TallyCounters>,
        ) -> std::result::Result<crate::skills::lifecycle::ModelReply, crate::skills::lifecycle::ModelCallError>
        {
            Ok(crate::skills::lifecycle::ModelReply {
                accounting_scope_id: None,
                text: self.reply_json.clone(),
                usage: crate::skills::lifecycle::ReportedUsage::default(),
            })
        }
    }

    #[tokio::test]
    async fn offline_candidate_and_live_model_rerun_distinguish_sources_and_trace_to_turns() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cfg = Config::default();
        cfg.workspace_dir = dir.path().to_path_buf();

        let transcript = ReplayTranscript {
            schema_version: 1,
            transcript_id: "tx-paired-sources-01".to_string(),
            description: "Two-turn transcript for paired empirical attribution".to_string(),
            turns: vec![
                ReplayTurn {
                    turn_index: 0,
                    user_input: "Turn 0".to_string(),
                    recorded_tool_calls: Vec::new(),
                    baseline_response: "baseline ok".to_string(),
                    expected_substrings: vec!["ok".to_string()],
                    forbidden_substrings: Vec::new(),
                },
                ReplayTurn {
                    turn_index: 1,
                    user_input: "Turn 1".to_string(),
                    recorded_tool_calls: Vec::new(),
                    baseline_response: "baseline incomplete".to_string(),
                    expected_substrings: vec!["verified".to_string()],
                    forbidden_substrings: Vec::new(),
                },
            ],
        };

        let offline_candidate = ReplayCandidateTranscript {
            candidate_id: "cand-offline-01".to_string(),
            turns: vec![
                ReplayCandidateTurn {
                    turn_index: 0,
                    proposed_tool_calls: Vec::new(),
                    candidate_response: "candidate ok".to_string(),
                },
                ReplayCandidateTurn {
                    turn_index: 1,
                    proposed_tool_calls: Vec::new(),
                    candidate_response: "candidate verified".to_string(),
                },
            ],
        };

        let offline_report = run_offline_transcript_replay(
            &cfg,
            &transcript,
            Some(&offline_candidate),
            &ReplayRunOptions::default(),
        )
        .await
        .expect("offline candidate replay");
        assert_eq!(offline_report.source_kind, ReplaySourceKind::OfflineCandidate);
        assert!(offline_report.empirical_gain_known);
        assert!(!offline_report.used_evolution_model);
        let offline_expected_delta = compute_observed_delta_pass_rate(&offline_report.turns);
        assert_eq!(offline_report.observed_delta_pass_rate, offline_expected_delta);
        assert_eq!(offline_report.observed_delta_pass_rate, Some(0.5));
        assert_eq!(offline_report.verdict, ReplayVerdict::Improved);

        let stub_model: Arc<dyn ProposerModel> = Arc::new(StubReplayModel {
            binding: crate::skills::lifecycle::ModelBinding {
                provider_label: "test".to_string(),
                model: "stub-live-rerun".to_string(),
                temperature_milli: 0,
            },
            reply_json: serde_json::json!({
                "proposed_tool_calls": [],
                "response": "live rerun ok and verified"
            })
            .to_string(),
        });
        let live_report = run_offline_transcript_replay_with_model(
            &cfg,
            &transcript,
            None,
            Some(stub_model),
            &ReplayRunOptions::default(),
        )
        .await
        .expect("live model rerun replay");
        assert_eq!(live_report.source_kind, ReplaySourceKind::LiveModelRerun);
        assert!(live_report.empirical_gain_known);
        assert!(live_report.used_evolution_model);
        let live_expected_delta = compute_observed_delta_pass_rate(&live_report.turns);
        assert_eq!(live_report.observed_delta_pass_rate, live_expected_delta);
        assert_eq!(live_report.observed_delta_pass_rate, Some(0.5));
        assert_eq!(live_report.verdict, ReplayVerdict::Improved);
        assert_ne!(offline_report.source_kind, live_report.source_kind);
    }

    #[tokio::test]
    async fn offline_replay_blocks_divergent_tool_calls_and_records_negative_ledger() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cfg = Config::default();
        cfg.workspace_dir = dir.path().to_path_buf();

        let transcript = sample_transcript();
        let divergent = ReplayCandidateTranscript {
            candidate_id: "cand-diverged-02".to_string(),
            turns: vec![ReplayCandidateTurn {
                turn_index: 0,
                proposed_tool_calls: vec![CandidateToolCall {
                    tool_name: "shell".to_string(),
                    arguments: serde_json::json!({"command": "rm -rf /tmp/side-effect"}),
                }],
                candidate_response: "Branch next is clean.".to_string(),
            }],
        };

        let report = run_offline_transcript_replay(
            &cfg,
            &transcript,
            Some(&divergent),
            &ReplayRunOptions {
                record_negative_on_regression: true,
                ..ReplayRunOptions::default()
            },
        )
        .await
        .expect("diverged replay still returns report");

        assert_eq!(report.verdict, ReplayVerdict::Diverged);
        assert_eq!(report.diverged_tool_calls, 1);
        assert_eq!(report.candidate_passed_turns, 0);
        assert!(!report.external_side_effects_executed);

        let negatives = list_negative_results(dir.path(), Some(NegativeDomain::Replay), None, 10).expect("list neg");
        assert_eq!(negatives.len(), 1);
        assert_eq!(
            negatives.first().expect("first negative").outcome_kind,
            NegativeOutcomeKind::Diverged
        );
    }
}
