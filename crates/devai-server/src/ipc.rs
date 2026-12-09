//! The local IPC door: how the platform's OWN clients (the window, the phone
//! bridge, the console) reach the server (REQ-SRV-05).
//!
//! It is a unix socket inside the home, not a port: the server of a local-first
//! platform is not a network service of its own, and a client on the same
//! machine needs no address, no CORS and no TLS. The protocol is one JSON
//! object per line, so a client reads it with a buffered reader and nothing
//! else:
//!
//! ```text
//! → {"op": "task.get", "args": {"id_prefix": "01a1"}, "session": "human"}
//! ← {"ok": true, "data": {...}}                      // or {"ok": false, "error": {...}}
//! → {"subscribe": {"task": "01a1"}}
//! ← {"event": "hello", "data": {...}}
//! ← {"event": "snapshot", "data": {...}}             // now, and on every change
//! ← {"event": "bye", "data": {...}}                  // graceful stop, stream ends
//! → {"document": "openapi"}                          // session | registry | openapi
//! ← {"ok": true, "data": {...}}
//! ```
//!
//! Both doors call the SAME [`Demon::call`], so a client cannot get a different
//! answer — or a different permission — by choosing one. The request line is
//! ALSO the published schema (`IpcRequest` in the OpenAPI document), so the
//! wire the clients write and the contract they read cannot drift.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use devai_api::{SessionKind, publication};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use crate::demon::{Caller, Demon};
use crate::stream::Subscription;
use crate::wire::{self, ErrorBody};

/// How long a connection may stay silent before the server closes it: a client
/// that connected and asked nothing must not hold a task forever.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// One request line.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct Request {
    /// The published operation to run.
    pub op: Option<String>,
    /// The operation's declared request model.
    #[serde(default)]
    pub args: Value,
    /// Declared provenance: `human` | `role`. Absent means the operator's own
    /// shell; an unknown value is refused (closed vocabulary).
    pub session: Option<String>,
    /// Declared attribution (`--actor`, `<operator> · телефон`).
    pub actor: Option<String>,
    /// Open a state subscription instead of a call.
    pub subscribe: Option<Subscribe>,
    /// Ask for one of the server's own documents.
    pub document: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct Subscribe {
    pub task: Option<String>,
}

/// Bind the IPC socket of the home. A stale socket file from a crashed server
/// is removed first — the flock on `demon.lock` already proved no live server
/// holds this home.
pub fn bind(home: &Path) -> std::io::Result<UnixListener> {
    let path = devai_api::discovery::socket_path(home);
    if path.exists() {
        std::fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(&path)?;
    // Owner-only: the platform's clients are this user's processes.
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Remove the socket file on a graceful stop, so the next start binds cleanly
/// and a client that looked meanwhile finds no server instead of a dead socket.
pub fn unbind(home: &Path) {
    let _ = std::fs::remove_file(devai_api::discovery::socket_path(home));
}

/// Accept connections until the process ends.
pub async fn serve(demon: Arc<Demon>, listener: UnixListener) {
    loop {
        match listener.accept().await {
            Ok((stream, _addr)) => {
                let demon = demon.clone();
                tokio::spawn(async move {
                    let _ = handle(demon, stream).await;
                });
            }
            Err(e) => {
                // A refused connection is the client's business; the listener
                // itself failing is ours, and it is not worth spinning on.
                eprintln!("devai demon: IPC accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

async fn handle(demon: Arc<Demon>, stream: UnixStream) -> std::io::Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut lines = BufReader::new(read_half).lines();
    let line = match tokio::time::timeout(IDLE_TIMEOUT, lines.next_line()).await {
        Ok(Ok(Some(line))) => line,
        // Idle, or a connection that closed without asking: nothing to answer.
        Ok(Ok(None)) => return Ok(()),
        Ok(Err(e)) => return Err(e),
        Err(_) => return Ok(()),
    };
    let request: Request = match serde_json::from_str(&line) {
        Ok(request) => request,
        Err(e) => {
            write_line(
                &mut write_half,
                ErrorBody::new("invalid_request", e.to_string()).envelope(),
            )
            .await?;
            return Ok(());
        }
    };
    let caller = match wire::session_of(request.session.as_deref()) {
        Ok(session) => OwnedCaller {
            session,
            actor: request.actor.clone(),
        },
        Err(body) => {
            write_line(&mut write_half, body.envelope()).await?;
            return Ok(());
        }
    };
    if let Some(subscription) = request.subscribe {
        return stream_events(demon, subscription, write_half).await;
    }
    let answer = answer(&demon, &request, &caller).await;
    write_line(&mut write_half, answer).await
}

/// A caller owned by the task that runs the call: attribution is two values,
/// not a borrow of the request line.
struct OwnedCaller {
    session: SessionKind,
    actor: Option<String>,
}

impl OwnedCaller {
    fn as_caller(&self) -> Caller<'_> {
        Caller {
            session: self.session,
            actor: self.actor.as_deref(),
        }
    }
}

/// One request → one envelope. A call, or one of the server's own documents.
///
/// The answer is a [`Value`] built from the SAME envelope types HTTP writes
/// (`wire`), so a client parses one shape whichever door it used.
async fn answer(demon: &Arc<Demon>, request: &Request, caller: &OwnedCaller) -> Value {
    if let Some(document) = request.document.as_deref() {
        return document_envelope(demon, document);
    }
    let Some(op) = request.op.as_deref() else {
        return ErrorBody::new(
            "invalid_request",
            "запрос не назвал ни операцию (`op`), ни `subscribe`, ни `document`",
        )
        .envelope()
        .as_value();
    };
    let op = op.to_string();
    let args = request.args.clone();
    let caller = OwnedCaller {
        session: caller.session,
        actor: caller.actor.clone(),
    };
    let demon = demon.clone();
    match tokio::task::spawn_blocking(move || demon.call(&op, &args, caller.as_caller())).await {
        Ok(Ok(value)) => wire::ok(value),
        Ok(Err(failure)) => wire::refusal(failure).envelope().as_value(),
        Err(e) => ErrorBody::new("server_panic", format!("операция упала в сервере: {e}"))
            .envelope()
            .as_value(),
    }
}

/// The server's own documents over IPC — the same documents HTTP serves.
fn document_envelope(demon: &Arc<Demon>, document: &str) -> Value {
    match document {
        "session" => wire::ok(json!(demon.info())),
        "registry" => wire::ok(json!(publication())),
        "openapi" => wire::ok(crate::openapi::document(Some(demon.info().addr.as_str()))),
        other => ErrorBody::new(
            "unknown_document",
            format!("документа `{other}` сервер не публикует"),
        )
        .envelope()
        .as_value(),
    }
}

/// The state subscription: the same typed events the HTTP stream carries, and
/// the same source — the events the server says happened, one line each, and
/// nothing at all while the home stands still.
async fn stream_events(
    demon: Arc<Demon>,
    subscription: Subscribe,
    mut write_half: tokio::net::unix::OwnedWriteHalf,
) -> std::io::Result<()> {
    let mut events = Subscription::open(demon, subscription.task);
    while let Some(event) = events.next().await {
        let wire = event.to_wire();
        // The line carries the payload as the JSON VALUE the client parses
        // (the encoder already substituted a `bye` for anything it could not
        // encode, so a parse failure here is the same class of break).
        let Ok(data) = serde_json::from_str::<Value>(&wire.data) else {
            let bye = json!({
                "event": crate::events::BYE,
                "data": { "code": crate::events::SERIALIZE_FAILED,
                          "reason": "событие сервера не разобралось на двери" }
            });
            write_line(&mut write_half, bye).await?;
            return Ok(());
        };
        write_line(
            &mut write_half,
            json!({ "event": wire.event, "data": data }),
        )
        .await?;
    }
    Ok(())
}

async fn write_line(
    write_half: &mut tokio::net::unix::OwnedWriteHalf,
    value: impl Serialize,
) -> std::io::Result<()> {
    // An envelope that cannot be serialized would leave the client waiting for
    // an answer that never comes; it becomes the honest internal refusal.
    let line = serde_json::to_string(&value).unwrap_or_else(|e| {
        format!(r#"{{"ok":false,"error":{{"code":"bad_response","message":"{e}"}}}}"#)
    });
    write_half.write_all(line.as_bytes()).await?;
    write_half.write_all(b"\n").await?;
    write_half.flush().await
}
