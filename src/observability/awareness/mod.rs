//! Instance-wide real-time operational awareness service (`PRX-REQ-AWARE-01`).
//!
//! Provides one bounded, non-blocking, three-tier scoped read model (`AwarenessHub`)
//! for channels/accounts, correlated message flows (metadata only, zero message body),
//! active vs historical workers, schedules, provider health/latency, memory index metadata,
//! system configuration generations, and observation-pipeline self-health.

pub mod hub;
pub mod observer_bridge;
pub mod scope;
pub mod types;

#[cfg(test)]
mod tests;

pub use hub::{AwarenessHub, AwarenessSubscription, PublishOutcome, SubscribeError};
pub use observer_bridge::AwarenessObserver;
pub use scope::{
    AwarenessAccessTier, AwarenessCallerScope, AwarenessEntityScope, ErasureTag, MAX_AWARENESS_TEXT_CHARS,
    sanitize_awareness_text, sanitize_optional_text,
};
pub use types::{
    AckStatus, AwarenessEnvelope, AwarenessEventKind, AwarenessPublishInput, AwarenessSnapshot, AwarenessStream,
    AwarenessSummaryCounts, ChannelConnectionState, ChannelStateSnapshot, CircuitBreakerState, DEFAULT_RING_CAPACITY,
    DeliveryAckKind, FLOW_TTL_MS, FlowDirection, FlowTerminalOutcome, MAX_RECENT_HISTORY, MAX_SUBSCRIBERS,
    MAX_TRACKED_FLOWS, MemoryIndexOperation, MemoryIndexOutcome, MemoryIndexSnapshot, MessageFlowSnapshot,
    MessageFlowStage, PipelineSelfHealth, ProducerRef, ProviderStateSnapshot, RedactedOperationalState, ResyncReason,
    SCHEMA_VERSION, SUBSCRIBER_QUEUE_CAPACITY, ScheduleEngine, ScheduleRunStatus, ScheduleStateSnapshot,
    ServerAwarenessFrame, SystemStateSnapshot, WorkerLifecycleStatus, WorkerStateSnapshot, format_awareness_cursor,
    parse_awareness_cursor,
};
