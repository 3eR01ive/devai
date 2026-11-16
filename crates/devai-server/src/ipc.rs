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
//! ← {"event": "snapshot", "data": {...}}             // then once per tick
//! ← {"event": "bye", "data": {...}}                  // graceful stop, stream ends
//! → {"document": "openapi"}                          // session | registry | openapi
//! ← {"ok": true, "data": {...}}
//! ```
//!
//! Both doors call the SAME [`Demon::call`], so a client cannot get a different
//! answer — or a different permission — by choosing one.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use devai_api::{SessionKind, codes, publication};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use crate::demon::{Caller, Demon};
use crate::dispatch::Failure;
use crate::events::{StreamEvent, TICK_MS};

/// How long a connection may stay silent before the server closes it: a client
/// that connected and asked nothing must not hold a task forever.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// One request line.
#[derive(Debug, Deserialize)]
struct Request {
    /// The published operation to run.
    op: Option<String>,
    #[serde(default)]
    args: Value,
    /// Declared provenance: `human` | `role`. Absent means the operator's own
    /// shell; an unknown value is refused (closed vocabulary).
    session: Option<String>,
    /// Declared attribution (`--actor`, `<operator> · телефон`).
    actor: Option<String>,
    /// Open a state subscription instead of a call.
    subscribe: Option<Subscribe>,
    /// Ask for one of the server's own documents.
    document: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Subscribe {
    task: Option<String>,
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
            write_line(&mut write_half, refusal("invalid_request", &e.to_string())).await?;
            return Ok(());
        }
    };
    let caller = match caller_of(&request) {
        Ok(caller) => caller,
        Err(message) => {
            write_line(&mut write_half, refusal("invalid_session", &message)).await?;
            return Ok(());
        }
    };
    if let Some(subscription) = request.subscribe {
        return stream_events(demon, subscription, write_half).await;
    }
    let answer = answer(&demon, &request, caller).await;
    write_line(&mut write_half, answer).await
}

/// A caller owned by the task that runs the call.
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

/// The caller a request declares. Same closed vocabulary as the HTTP door.
fn caller_of(request: &Request) -> Result<Caller<'_>, String> {
    let session = match request.session.as_deref() {
        None => SessionKind::Human,
        Some(text) => SessionKind::parse(text)
            .ok_or_else(|| format!("неизвестная сессия `{text}`: сервер знает `human` и `role`"))?,
    };
    Ok(Caller {
        session,
        actor: request.actor.as_deref(),
    })
}

/// One request → one envelope. A call, or one of the server's own documents.
async fn answer(demon: &Arc<Demon>, request: &Request, caller: Caller<'_>) -> Value {
    if let Some(document) = request.document.as_deref() {
        return document_envelope(demon, document);
    }
    let Some(op) = request.op.as_deref() else {
        return refusal(
            "invalid_request",
            "запрос не назвал ни операцию (`op`), ни `subscribe`, ни `document`",
        );
    };
    let op = op.to_string();
    let args = request.args.clone();
    // The blocking task owns its caller: attribution is two values, not a
    // borrow of the request line.
    let caller = OwnedCaller {
        session: caller.session,
        actor: caller.actor.map(str::to_string),
    };
    let demon = demon.clone();
    match tokio::task::spawn_blocking(move || demon.call(&op, &args, caller.as_caller())).await {
        Ok(Ok(value)) => json!({ "ok": true, "data": value }),
        Ok(Err(failure)) => failure_envelope(failure),
        Err(e) => refusal("server_panic", &format!("операция упала в сервере: {e}")),
    }
}

/// The server's own documents over IPC — the same documents HTTP serves.
fn document_envelope(demon: &Arc<Demon>, document: &str) -> Value {
    match document {
        "session" => json!({ "ok": true, "data": demon.info() }),
        "registry" => json!({ "ok": true, "data": publication() }),
        "openapi" => json!({
            "ok": true,
            "data": crate::openapi::document(demon.info().addr.as_str()),
        }),
        other => refusal(
            "unknown_document",
            &format!("документа `{other}` сервер не публикует"),
        ),
    }
}

/// A refusal as the SAME envelope shape HTTP answers with.
fn failure_envelope(failure: Failure) -> Value {
    match failure {
        Failure::Unknown { name } => refusal(
            codes::UNKNOWN_OPERATION,
            &format!("операции `{name}` нет в опубликованном реестре"),
        ),
        Failure::ReadOnly { class } => refusal(
            codes::READ_ONLY_SERVER,
            &format!("сервер запущен в области `read`: класс `{class}` здесь не выполняется"),
        ),
        Failure::Api(e) => {
            let mut error = json!({ "code": e.code().0, "message": e.to_string() });
            if let devai_api::ApiError::ContractRejected {
                contract,
                violations,
            } = &e
            {
                error["contract"] = json!(contract);
                error["violations"] = json!(violations);
            }
            json!({ "ok": false, "error": error })
        }
    }
}

fn refusal(code: &str, message: &str) -> Value {
    json!({ "ok": false, "error": { "code": code, "message": message } })
}

/// The state subscription: the same typed events the HTTP stream carries.
async fn stream_events(
    demon: Arc<Demon>,
    subscription: Subscribe,
    mut write_half: tokio::net::unix::OwnedWriteHalf,
) -> std::io::Result<()> {
    write_event(&mut write_half, &StreamEvent::Hello(demon.info())).await?;
    let task = subscription.task;
    loop {
        tokio::time::sleep(Duration::from_millis(TICK_MS)).await;
        if demon.is_stopping() {
            write_event(
                &mut write_half,
                &StreamEvent::Bye(crate::events::Bye {
                    code: codes::NO_SERVER.to_string(),
                    reason: "сервер штатно остановлен".to_string(),
                }),
            )
            .await?;
            return Ok(());
        }
        let snapshot = StreamEvent::Snapshot(demon.snapshot(task.as_deref()));
        write_event(&mut write_half, &snapshot).await?;
    }
}

async fn write_event(
    write_half: &mut tokio::net::unix::OwnedWriteHalf,
    event: &StreamEvent,
) -> std::io::Result<()> {
    let line = json!({ "event": event.name(), "data": event.data() });
    write_line(write_half, line).await
}

async fn write_line(
    write_half: &mut tokio::net::unix::OwnedWriteHalf,
    value: Value,
) -> std::io::Result<()> {
    let mut text = value.to_string();
    text.push('\n');
    write_half.write_all(text.as_bytes()).await?;
    write_half.flush().await
}
