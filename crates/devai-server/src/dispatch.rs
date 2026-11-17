//! The server's operation door: ONE lookup in the published table.
//!
//! There is no name-keyed match here any more. The table (`devai_api::surface`)
//! carries, per published operation, the request model, the response model and
//! the code that runs it, so this module only has to find the row and run it:
//! a published operation is routed BY CONSTRUCTION, and the class a caller is
//! judged by comes from the row, never from the caller (REQ-SRV-04 AC5).

use devai_api::surface::{Call, Row};
use devai_api::{ApiError, OpClass};
use serde_json::Value;

/// Why a call did not produce a value. The distinction is the wire contract:
/// an unknown name is NOT the same fact as a domain refusal, and a read-only
/// server says so instead of pretending the operation does not exist.
#[derive(Debug)]
pub enum Failure {
    /// Not in the published registry at all.
    Unknown { name: String },
    /// Published, and the server's own scope refuses its class.
    ReadOnly { class: &'static str },
    /// The operation ran and refused (or failed) — the platform's own error.
    Api(ApiError),
}

impl From<ApiError> for Failure {
    fn from(e: ApiError) -> Failure {
        Failure::Api(e)
    }
}

/// The class of a published operation, or `None` when the name is not in the
/// table at all.
pub fn class_of(rows: &[Row], name: &str) -> Option<OpClass> {
    rows.iter()
        .find(|row| row.name == name)
        .map(|row| row.class)
}

/// Run one published operation. `call` carries the home handle, the homes
/// registry and the author the write is recorded under; the row does the rest.
///
/// A refusal leaves the door as the platform's OWN error, unrewritten: the
/// domain sentence is what the operator already reads from the console, and
/// which call failed is carried by the machine code plus the single-operation
/// shape of the call itself. Re-wrapping it with the operation name would
/// break the CLI output contract the parity tests pin (ux/cli-contract-break,
/// REQ-MUT-08).
pub fn call(rows: &[Row], call: &mut Call<'_>, name: &str, args: &Value) -> Result<Value, Failure> {
    let row = rows
        .iter()
        .find(|row| row.name == name)
        .ok_or_else(|| Failure::Unknown {
            name: name.to_string(),
        })?;
    (row.run)(call, &row.name, args).map_err(Failure::Api)
}
