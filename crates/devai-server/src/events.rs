//! The server's live state as TYPED events (REQ-SRV-06).
//!
//! The subscription is part of the API contract: the event names, their payload
//! models and the keep-alive comment are declared in the OpenAPI document
//! beside the operations, and both transports (SSE for a browser page, the
//! local IPC door for the platform's own clients) deliver exactly these values.
//! Building them here, once, is what keeps the two doors from describing the
//! same run differently.

use devai_api::discovery::ServerInfo;
use devai_api::{ActiveSnapshot, LiveWorktreeView, ProgressView};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

/// The event names on the wire. They are the contract, so they are named ONCE
/// and read by both the event encoder and the OpenAPI document — a document
/// that spelled them again could announce a name no transport sends.
pub const HELLO: &str = "hello";
pub const SNAPSHOT: &str = "snapshot";
pub const BYE: &str = "bye";

/// Code of the `bye` that ends a stream whose payload could not be encoded.
/// A client reads it as a break, not as an empty picture (rel/error-context).
pub const SERIALIZE_FAILED: &str = "stream_serialize_failed";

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
    /// `active` | `progress` | `workspace` — the part of the snapshot that
    /// could not be read.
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
    /// The task's working tree as the store and git see it right now (REQ-SRV-06
    /// AC5): the same read `task.workspace_live` publishes, pushed instead of
    /// polled, so the card does not ask for the tree on a timer.
    pub workspace: Option<LiveWorktreeView>,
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
    /// The server is stopping gracefully (or could not encode a payload);
    /// the stream ends after this.
    Bye(Bye),
}

/// An event as the transports write it: the name and the payload text.
#[derive(Debug, Clone)]
pub struct WireEvent {
    pub event: &'static str,
    pub data: String,
}

impl StreamEvent {
    /// The event name on the wire (`event:` line over SSE, `event` field over
    /// IPC). The names are the contract.
    pub fn name(&self) -> &'static str {
        match self {
            StreamEvent::Hello(_) => HELLO,
            StreamEvent::Snapshot(_) => SNAPSHOT,
            StreamEvent::Bye(_) => BYE,
        }
    }

    /// Encode for the wire, or END the stream honestly: a payload the server
    /// cannot serialize becomes a `bye` carrying the failure instead of a
    /// `null` that a client would draw as an empty picture (rel/error-context).
    ///
    /// Serialization of the current models is infallible; the branch exists so
    /// a future model field cannot turn "the server failed" into "there is no
    /// data" without anyone noticing.
    pub fn to_wire(&self) -> WireEvent {
        match self.payload() {
            Ok(data) => WireEvent {
                event: self.name(),
                data,
            },
            Err(error) => {
                let bye = Bye {
                    code: SERIALIZE_FAILED.to_string(),
                    reason: format!(
                        "событие `{}` не сериализуется ({error}) — клиент помечает разрыв",
                        self.name()
                    ),
                };
                WireEvent {
                    event: BYE,
                    data: serde_json::to_string(&bye).unwrap_or_else(|_| {
                        // The fallback is the same fact in plain JSON: `Bye`
                        // holds two strings, so this is reachable only if the
                        // serializer itself is broken.
                        format!(r#"{{"code":"{SERIALIZE_FAILED}","reason":"serialize failed"}}"#)
                    }),
                }
            }
        }
    }

    fn payload(&self) -> Result<String, serde_json::Error> {
        match self {
            StreamEvent::Hello(info) => serde_json::to_string(info),
            StreamEvent::Snapshot(snapshot) => serde_json::to_string(snapshot),
            StreamEvent::Bye(bye) => serde_json::to_string(bye),
        }
    }

    /// The payload as a value (tests and the SSE keep-alive path read it).
    pub fn data(&self) -> Result<Value, serde_json::Error> {
        match self {
            StreamEvent::Hello(info) => serde_json::to_value(info),
            StreamEvent::Snapshot(snapshot) => serde_json::to_value(snapshot),
            StreamEvent::Bye(bye) => serde_json::to_value(bye),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_event_name_is_declared_once_and_read_from_the_encoder() {
        let bye = Bye {
            code: "x".into(),
            reason: "y".into(),
        };
        assert_eq!(StreamEvent::Bye(bye.clone()).name(), BYE);
        let snapshot = StreamSnapshot {
            at: 0,
            task: None,
            progress: None,
            workspace: None,
            active: None,
            error: None,
        };
        assert_eq!(StreamEvent::Snapshot(snapshot).name(), SNAPSHOT);
        let wire = StreamEvent::Bye(bye).to_wire();
        assert_eq!(wire.event, BYE);
        assert!(wire.data.contains("\"code\":\"x\""), "{}", wire.data);
    }
}
