//! The ONE wire vocabulary of the server: the refusal envelope, its renderings
//! for a failure, and the caller's own declared provenance.
//!
//! Both doors — the local IPC socket and loopback HTTP — answer from here, so
//! a refusal cannot exist on one transport and be shaped differently on the
//! other (REQ-SRV-04 AC2: the same act is refused the same way whoever asks).
//! The structs are the models the OpenAPI document publishes, so the document
//! cannot describe an envelope the server does not write.

use devai_api::{ApiError, SessionKind, codes};
use schemars::JsonSchema;
use serde::Serialize;

use crate::dispatch::Failure;

/// A refused or failed call, as the ONE envelope shape every client parses.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ErrorEnvelope {
    pub ok: bool,
    pub error: ErrorBody,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ErrorBody {
    /// Machine token of the refusal.
    pub code: String,
    /// The platform's sentence for a human.
    pub message: String,
    /// Present on `contract_violation`: which contract refused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contract: Option<String>,
    /// Present on `contract_violation`: the full violation list, as data a
    /// client renders, not prose it re-parses.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub violations: Option<Vec<String>>,
}

impl ErrorBody {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> ErrorBody {
        ErrorBody {
            code: code.into(),
            message: message.into(),
            contract: None,
            violations: None,
        }
    }

    /// A domain refusal keeps its STRUCTURED facts (the contract gate's
    /// violation list) beside the machine code and the sentence.
    pub fn from_api(error: ApiError) -> ErrorBody {
        let mut body = ErrorBody::new(error.code().0, error.to_string());
        if let ApiError::ContractRejected {
            contract,
            violations,
        } = &error
        {
            body.contract = Some(contract.clone());
            body.violations = Some(violations.clone());
        }
        body
    }

    pub fn envelope(self) -> ErrorEnvelope {
        ErrorEnvelope {
            ok: false,
            error: self,
        }
    }
}

impl ErrorEnvelope {
    /// The envelope as the raw JSON both doors hand to their transport. The
    /// fallback keeps the refusal shape (a client still reads `ok: false` and a
    /// code) if a future field cannot be serialized.
    pub fn as_value(self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or_else(|e| {
            serde_json::json!({
                "ok": false,
                "error": { "code": "bad_response", "message": format!("отказ не сериализуется: {e}") }
            })
        })
    }
}

/// A successful call's envelope.
pub fn ok(value: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "ok": true, "data": value })
}

/// The body of a failure, in the platform's own vocabulary: an unknown name is
/// NOT the same fact as a domain refusal, and a read-only server says so
/// instead of pretending the operation does not exist.
pub fn refusal(failure: Failure) -> ErrorBody {
    match failure {
        Failure::Unknown { name } => ErrorBody::new(
            codes::UNKNOWN_OPERATION,
            format!(
                "операции `{name}` нет в опубликованном реестре — сервер не догадывается, что имелось в виду"
            ),
        ),
        Failure::ReadOnly { class } => ErrorBody::new(
            codes::READ_ONLY_SERVER,
            format!(
                "сервер запущен в области `read`: операция класса `{class}` здесь не выполняется — \
                 перезапустите сервер с `--scope write`, если запись действительно нужна"
            ),
        ),
        Failure::Api(error) => ErrorBody::from_api(error),
    }
}

/// The provenance a caller declares about itself, parsed from the CLOSED
/// vocabulary (`human` | `role`). An absent value is the operator's own shell;
/// an unknown one is refused instead of being read as the most privileged
/// (REQ-SRV-04 AC1). Declared, never trusted as a permission: the class
/// decision stays on the server.
pub fn session_of(text: Option<&str>) -> Result<SessionKind, ErrorBody> {
    match text {
        None => Ok(SessionKind::Human),
        Some(text) => SessionKind::parse(text).ok_or_else(|| {
            ErrorBody::new(
                "invalid_session",
                format!("неизвестная сессия `{text}`: сервер знает `human` и `role`"),
            )
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unknown_operation_refusal_carries_the_machine_code_and_the_name() {
        let body = refusal(Failure::Unknown {
            name: "task.nope".into(),
        });
        assert_eq!(body.code, codes::UNKNOWN_OPERATION);
        assert!(body.message.contains("task.nope"));
        let wire = serde_json::to_value(body.envelope()).unwrap();
        assert_eq!(wire["ok"], false);
        assert_eq!(wire["error"]["code"], codes::UNKNOWN_OPERATION);
        // Absent optional fields do not appear as nulls: a client that reads
        // `contract` sees "no contract", not an empty string.
        assert!(wire["error"].get("contract").is_none());
    }

    #[test]
    fn the_session_vocabulary_is_closed_and_absent_means_human() {
        assert_eq!(session_of(None).unwrap(), SessionKind::Human);
        assert_eq!(session_of(Some("role")).unwrap(), SessionKind::Role);
        let refused = session_of(Some("admin")).unwrap_err();
        assert_eq!(refused.code, "invalid_session");
    }
}
