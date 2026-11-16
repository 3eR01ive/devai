//! The server's live state as TYPED events (REQ-SRV-06).
//!
//! The subscription is part of the API contract: the event names, their payload
//! models and the tick are declared in the OpenAPI document beside the
//! operations, and both transports (SSE for a browser page, the local IPC door
//! for the platform's own clients) deliver exactly these values. Building them
//! here, once, is what keeps the two doors from describing the same run
//! differently.

use devai_api::discovery::ServerInfo;
use devai_api::{ActiveSnapshot, ProgressView};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

/// How often the SSE transport may stay silent before a comment line is sent.
///
/// This is NOT a data tick: a snapshot leaves the server on a CHANGE only
/// (REQ-SRV-06 AC1). A stream with nothing to say is silent, and a proxy in
/// between would eventually drop it, so the transport keeps itself warm with
/// an SSE comment — declared in the OpenAPI document, so a client never reads
/// the comment as an event.
pub const KEEP_ALIVE_MS: u64 = 20_000;

/// A read that failed while building a snapshot: WHICH part, with the
/// platform's own code and sentence.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct StreamError {
    /// `active` | `progress` — the part of the snapshot that could not be read.
    pub part: String,
    pub code: String,
    pub message: String,
}

/// What flows on the subscription: the same shape over SSE and over IPC.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct StreamSnapshot {
    /// Server clock of this snapshot (unix milliseconds).
    pub at: i64,
    /// The task the subscription is about, when one was named.
    pub task: Option<String>,
    /// Progress of that task; absent when no task is named or the read failed.
    pub progress: Option<ProgressView>,
    /// RUNNING work across the home, as the list header shows it.
    pub active: Option<ActiveSnapshot>,
    /// A read that failed. Present means: the picture above is incomplete —
    /// mark the break, do not draw it as current.
    pub error: Option<StreamError>,
}

/// Why the stream closed.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Bye {
    pub code: String,
    pub reason: String,
}

/// One event of the subscription.
#[derive(Debug, Clone)]
pub enum StreamEvent {
    /// Opening the subscription: the server's own facts.
    Hello(ServerInfo),
    /// Current state: sent as soon as the subscription opens, then on every
    /// change of what it shows — a snapshot never repeats itself on a timer.
    Snapshot(StreamSnapshot),
    /// The server is stopping gracefully; the stream ends after this.
    Bye(Bye),
}

impl StreamEvent {
    /// The event name on the wire (`event:` line over SSE, `event` field over
    /// IPC). The names are the contract.
    pub fn name(&self) -> &'static str {
        match self {
            StreamEvent::Hello(_) => "hello",
            StreamEvent::Snapshot(_) => "snapshot",
            StreamEvent::Bye(_) => "bye",
        }
    }

    /// The event payload on the wire.
    pub fn data(&self) -> Value {
        match self {
            StreamEvent::Hello(info) => serde_json::to_value(info.clone()),
            StreamEvent::Snapshot(snapshot) => serde_json::to_value(snapshot.clone()),
            StreamEvent::Bye(bye) => serde_json::to_value(bye.clone()),
        }
        .unwrap_or(Value::Null)
    }
}
