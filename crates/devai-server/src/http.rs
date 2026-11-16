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
use devai_api::{ApiError, SessionKind, codes, publication};
use futures_util::stream::{self, Stream, StreamExt};
use serde_json::{Value, json};

use crate::demon::{Caller, Demon};
use crate::dispatch::Failure;
use crate::events::{StreamEvent, TICK_MS};

/// How long a keep-alive comment may be absent before the browser gives up on
/// the stream. Shorter than the tick is useless, longer than a stop takes to
/// announce is a lie; one tick is the honest bound.
const KEEP_ALIVE: Duration = Duration::from_secs(TICK_MS);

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

/// A refused or failed call, as the ONE envelope shape every client parses.
pub fn envelope_error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    let body = json!({ "ok": false, "error": { "code": code, "message": message.into() } });
    (status, axum::Json(body)).into_response()
}

/// The envelope of a successful call.
fn envelope_ok(value: Value) -> Response {
    (
        StatusCode::OK,
        axum::Json(json!({ "ok": true, "data": value })),
    )
        .into_response()
}

/// Turn a refusal into the wire: the status says how the call failed, the body
/// says WHY in the platform's own vocabulary.
fn failure_response(failure: Failure) -> Response {
    match failure {
        Failure::Unknown { name } => envelope_error(
            StatusCode::NOT_FOUND,
            codes::UNKNOWN_OPERATION,
            format!(
                "операции `{name}` нет в опубликованном реестре — сервер не догадывается, что имелось в виду"
            ),
        ),
        Failure::ReadOnly { class } => envelope_error(
            StatusCode::FORBIDDEN,
            codes::READ_ONLY_SERVER,
            format!(
                "сервер запущен в области `read`: операция класса `{class}` здесь не выполняется — \
                 перезапустите сервер с `--scope write`, если запись действительно нужна"
            ),
        ),
        Failure::Api(e) => envelope_api_error(e),
    }
}

/// A domain refusal keeps its STRUCTURED facts on the wire (the contract
/// gate's violation list is data a client renders, not prose it re-parses);
/// the text alone would make a second consumer parse sentences.
fn envelope_api_error(e: ApiError) -> Response {
    let mut error = json!({ "code": e.code().0, "message": e.to_string() });
    if let ApiError::ContractRejected {
        contract,
        violations,
    } = &e
    {
        error["contract"] = json!(contract);
        error["violations"] = json!(violations);
    }
    (
        StatusCode::OK,
        axum::Json(json!({ "ok": false, "error": error })),
    )
        .into_response()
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
        Err(message) => return envelope_error(StatusCode::BAD_REQUEST, "invalid_input", message),
    };
    let caller = match caller_from_headers(&headers) {
        Ok(caller) => caller,
        Err(message) => return envelope_error(StatusCode::BAD_REQUEST, "invalid_session", message),
    };
    match tokio::task::spawn_blocking(move || demon.call(&name, &args, caller)).await {
        Ok(Ok(value)) => envelope_ok(value),
        Ok(Err(failure)) => failure_response(failure),
        Err(e) => envelope_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_panic",
            format!("операция упала в сервере: {e}"),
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

/// WHO the caller declares itself to be. The vocabulary is CLOSED (REQ-SRV-04
/// AC1): `human` and `role` are the two provenances the platform knows, and an
/// unrecognised value is refused instead of being read as the most privileged
/// one. An absent header is the local shell's own call — the same rule the
/// console applies to its own process — and never widens what the server runs:
/// the class decision is the row's either way.
fn caller_from_headers(headers: &HeaderMap) -> Result<Caller<'static>, String> {
    let session = match headers.get("x-devai-session").and_then(|v| v.to_str().ok()) {
        None => SessionKind::Human,
        Some(text) => SessionKind::parse(text)
            .ok_or_else(|| format!("неизвестная сессия `{text}`: сервер знает `human` и `role`"))?,
    };
    Ok(Caller {
        session,
        actor: None,
    })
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

async fn session_info(State(demon): State<Arc<Demon>>) -> Response {
    axum::Json(demon.info()).into_response()
}

async fn registry_publication() -> Response {
    axum::Json(publication()).into_response()
}

/// The document generated from the published table, with THIS server's own
/// address in `servers[]` (a caller's ephemeral port must never be published as
/// the address of the server).
async fn openapi_doc(State(demon): State<Arc<Demon>>) -> Response {
    axum::Json(crate::openapi::document(demon.info().addr.as_str())).into_response()
}

// ---------------------------------------------------------------------------
// the subscription
// ---------------------------------------------------------------------------

async fn events(
    State(demon): State<Arc<Demon>>,
    Query(query): Query<HashMap<String, String>>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let task = query.get("task").cloned();
    let hello = StreamEvent::Hello(demon.info());
    let opening = stream::once(async move { Ok(sse_event(&hello)) });
    let ticks = stream::unfold((demon, task, 0usize), |(demon, task, tick)| async move {
        next_tick(demon, task, tick).await
    });
    Sse::new(opening.chain(ticks)).keep_alive(KeepAlive::new().interval(KEEP_ALIVE))
}

/// One tick of the subscription: sleep, then either the graceful-stop `bye`
/// (once, after which the stream ends) or the current snapshot.
async fn next_tick(
    demon: Arc<Demon>,
    task: Option<String>,
    tick: usize,
) -> Option<(
    Result<Event, Infallible>,
    (Arc<Demon>, Option<String>, usize),
)> {
    // `STOP_SENTINEL` is the "the `bye` was already delivered" marker: the
    // stream ENDS there instead of repeating the stop event until the socket
    // closes.
    const STOP_SENTINEL: usize = usize::MAX;
    if tick == STOP_SENTINEL {
        return None;
    }
    if tick > 0 {
        tokio::time::sleep(Duration::from_millis(TICK_MS)).await;
    }
    if demon.is_stopping() {
        let bye = StreamEvent::Bye(crate::events::Bye {
            code: codes::NO_SERVER.to_string(),
            reason: "сервер штатно остановлен".to_string(),
        });
        return Some((Ok(sse_event(&bye)), (demon, task, STOP_SENTINEL)));
    }
    let snapshot = StreamEvent::Snapshot(demon.snapshot(task.as_deref()));
    Some((Ok(sse_event(&snapshot)), (demon, task, tick + 1)))
}

fn sse_event(event: &StreamEvent) -> Event {
    Event::default()
        .event(event.name())
        .json_data(event.data())
        .unwrap_or_else(|_| Event::default().event(event.name()).data("{}"))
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
