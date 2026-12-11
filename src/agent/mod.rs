//! Agent orchestration subsystem: embedded shell, turn engine, prompt compiler, and tool dispatch.

#[cfg_attr(all(), allow(clippy::module_inception))]
pub mod agent;
pub(crate) mod automation;
pub(crate) mod budget_inputs;
pub(crate) mod channel_approval;
pub mod classifier;
pub(crate) mod compaction;
pub(crate) mod context_budget;
pub(crate) mod context_preflight;
pub(crate) mod context_recall;
pub(crate) mod diagnostics;
pub mod dispatcher;
pub(crate) mod document_ingest;
pub(crate) mod embedded_source;
pub(crate) mod entry;
pub(crate) mod execution_policy;
pub(crate) mod history;
pub mod idle;
pub(crate) mod live_frames;
pub mod memory_loader;
pub(crate) mod page_sources;
pub mod prompt;
pub(crate) mod prompt_cache_metrics;
pub(crate) mod provider_round;
pub(crate) mod refusal;
pub(crate) mod response_guard;
pub(crate) mod runtime_prompt;
pub mod sanitize;
pub mod schedule_capability_diag;
pub(crate) mod scheduled_card;
pub(crate) mod scheduled_delivery;
pub(crate) mod scheduled_result;
pub(crate) mod scheduled_source;
pub(crate) mod send_admission;
pub mod stream_buffer;
pub(crate) mod sub_agents;
pub mod terminal;
pub(crate) mod tool_call_parser;
pub(crate) mod tool_evidence;
pub(crate) mod tool_mentions;
pub(crate) mod tool_result_recording;
pub(crate) mod tool_scheduler;
pub(crate) mod turn_context;
pub(crate) mod turn_contracts;
pub(crate) mod turn_engine;
pub(crate) mod turn_history;
pub(crate) mod turn_request;
pub(crate) mod turn_tests;

#[cfg(test)] // test-admission-reexport
pub(crate) use self::turn_tests::admission as test_admission;

#[cfg(test)] // prefix-stability-suite
mod prefix_stability_tests; // prompt-prefix-stability
#[cfg(test)] // embedded-loop-suite
mod tests; // agent-integration-tests

pub(crate) use self::entry::run_with_runtime_envelope;
pub use self::turn_contracts::{ApprovalDecision, ApprovalResolver};
