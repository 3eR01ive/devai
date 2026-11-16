//! The HTTP door of the server: the address a browser page, an outside tool or
//! a generated OpenAPI client reads (REQ-SRV-03).
//!
//! Nothing is decided here. The route names an operation and hands it to
//! [`Demon::call`]; a refusal is the server's own typed error, rendered into
//! the one envelope every client parses. The platform's OWN clients use the
//! local IPC door (`crate::ipc`) instead — same table, same answers.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use devai_api::publication;
use futures_util::stream::{self, Stream};
use serde_json::{Value, json};

use crate::demon::{Caller, Demon};
use crate::dispatch::Failure;
use crate::events::KEEP_ALIVE_MS;
use crate::stream::Subscription;
use crate::wire::{self, ErrorBody};

/// How long the SSE transport may go without a comment line. A stream with no
/// change to report is silent by design; the comment keeps a proxy from
/// mistaking that silence for a dead connection (see [`KEEP_ALIVE_MS`]).
const KEEP_ALIVE: Duration = Duration::from_millis(KEEP_ALIVE_MS);

/// The whole HTTP surface. `demon` is the state every route shares.
pub fn router(demon: Arc<Demon>) -> axum::Router {
    axum::Router::new()
        .route("/v1/health", get(health))
        .route("/v1/session", get(session_info))
        .route("/v1/registry", get(registry_publication))
        .route("/v1/openapi.json", get(openapi_doc))
        .route("/v1/events", get(events))
        .route("/v1/ops/:name", post(op_call))
        .layer(axum::middleware::from_fn(cors))
        .with_state(demon)
}

// ---------------------------------------------------------------------------
// envelopes
// ---------------------------------------------------------------------------

/// A refusal on the wire: the status says HOW the call failed, the body says
/// WHY in the platform's own vocabulary (the body itself lives in [`wire`], so
/// the IPC door writes the same one).
fn refusal(status: StatusCode, body: ErrorBody) -> Response {
    (status, axum::Json(body.envelope())).into_response()
}

/// The envelope of a successful call.
fn envelope_ok(value: Value) -> Response {
    (StatusCode::OK, axum::Json(wire::ok(value))).into_response()
}

/// Turn a refusal into the wire: transport status plus the shared body.
fn failure_response(failure: Failure) -> Response {
    let status = match &failure {
        Failure::Unknown { .. } => StatusCode::NOT_FOUND,
        Failure::ReadOnly { .. } => StatusCode::FORBIDDEN,
        // A domain refusal is a successful round trip: the CLIENT asked a valid
        // question and the platform answered "no" with its own code.
        Failure::Api(_) => StatusCode::OK,
    };
    refusal(status, wire::refusal(failure))
}

// ---------------------------------------------------------------------------
// operations
// ---------------------------------------------------------------------------

async fn op_call(
    State(demon): State<Arc<Demon>>,
    AxumPath(name): AxumPath<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    // The body is read as BYTES and parsed here, not by an extractor: a
    // malformed body must leave through the platform's own envelope with a
    // machine code, not as a transport-level text/plain 400 (rl/edge-cases).
    let args = match read_args(body).await {
        Ok(args) => args,
        Err(message) => {
            return refusal(
                StatusCode::BAD_REQUEST,
                ErrorBody::new("invalid_input", message),
            );
        }
    };
    let caller = match caller_from_headers(&headers) {
        Ok(caller) => caller,
        Err(body) => return refusal(StatusCode::BAD_REQUEST, body),
    };
    match tokio::task::spawn_blocking(move || demon.call(&name, &args, caller)).await {
        Ok(Ok(value)) => envelope_ok(value),
        Ok(Err(failure)) => failure_response(failure),
        Err(e) => refusal(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorBody::new("server_panic", format!("операция упала в сервере: {e}")),
        ),
    }
}

/// The call's arguments: the documented `{"args": {...}}` envelope, or a bare
/// object so a hand-written `curl` stays readable.
async fn read_args(body: Body) -> Result<Value, String> {
    let bytes = axum::body::to_bytes(body, usize::MAX)
        .await
        .map_err(|e| format!("тело запроса не прочиталось: {e}"))?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("тело запроса не JSON: {e}"))?;
    Ok(match value.get("args") {
        Some(inner) => inner.clone(),
        None => value,
    })
}

/// WHO the caller declares itself to be — the shared closed vocabulary, plus
/// the attribution this transport never carries. An absent header is the local
/// shell's own call, and never widens what the server runs: the class decision
/// is the row's either way.
fn caller_from_headers(headers: &HeaderMap) -> Result<Caller<'static>, ErrorBody> {
    let declared = headers.get("x-devai-session").and_then(|v| v.to_str().ok());
    Ok(Caller {
        session: wire::session_of(declared)?,
        actor: None,
    })
}

/// The session facts this server publishes, as the type the contract names.
async fn session_info(State(demon): State<Arc<Demon>>) -> Response {
    axum::Json(demon.info()).into_response()
}

// ---------------------------------------------------------------------------
// server's own documents
// ---------------------------------------------------------------------------

async fn health(State(demon): State<Arc<Demon>>) -> Response {
    axum::Json(json!({
        "ok": !demon.is_stopping(),
        "home": demon.home().display().to_string(),
        "scope": demon.scope().as_str(),
        "surface_version": devai_api::SURFACE_VERSION,
    }))
    .into_response()
}

async fn registry_publication() -> Response {
    axum::Json(publication()).into_response()
}

/// The document generated from the published table, with THIS server's own
/// address in `servers[]` (a caller's ephemeral port must never be published as
/// the address of the server).
async fn openapi_doc(State(demon): State<Arc<Demon>>) -> Response {
    axum::Json(crate::openapi::document(Some(demon.info().addr.as_str()))).into_response()
}

// ---------------------------------------------------------------------------
// the subscription
// ---------------------------------------------------------------------------

async fn events(
    State(demon): State<Arc<Demon>>,
    Query(query): Query<HashMap<String, String>>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let task = query.get("task").cloned();
    let subscription = Subscription::open(demon, task);
    // One event per thing the server says: `hello`, a snapshot when the state
    // changed, `bye` on the graceful stop. The stream ends when the
    // subscription does — there is no ticker to keep it going.
    let events = stream::unfold(subscription, |mut subscription| async move {
        let wire = subscription.next().await?.to_wire();
        let event = Event::default().event(wire.event).data(wire.data);
        Some((Ok(event), subscription))
    });
    Sse::new(events).keep_alive(KeepAlive::new().interval(KEEP_ALIVE))
}

// ---------------------------------------------------------------------------
// CORS
// ---------------------------------------------------------------------------

/// The window's webview and the phone page are different origins from the
/// server, and both must be able to read the API and the stream.
async fn cors(request: Request<Body>, next: axum::middleware::Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("content-type, x-devai-session, x-devai-actor"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    response
}
