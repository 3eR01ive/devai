//! The client side of the platform split (REQ-SRV-05): one door to
//! `devai demon` for every thin client — the window, the phone bridge and the
//! console.
//!
//! A client here owns NO store handle, NO home path resolution and NO rule
//! about what may be written: it names an operation, sends its declared request
//! model, and draws (or prints) what the server answered. The class of the
//! operation and the right to run it live on the server — the client never
//! declares either (REQ-SRV-04 AC1/AC3).
//!
//! The transport is the server's LOCAL IPC door (a unix socket inside the home,
//! see `devai_api::discovery`), not the network: the platform's own clients are
//! processes on the same machine, and the server is not a network service of
//! its own. The protocol is one JSON object per line — a call, the server's own
//! document, or a subscription that streams the same typed events the HTTP
//! stream carries.
//!
//! Discovery is a file the server itself writes when it starts
//! (`<home>/demon.json`): a client that finds no such file says "сервера нет"
//! and names `devai demon` instead of opening the home behind the server's back
//! (REQ-SRV-02 AC1/AC3). A record that exists but does not parse is a DIFFERENT
//! fact and is reported as such.

pub mod platform;
pub mod remote;

pub use platform::Platform;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use devai_api::discovery::{self, Discovery};
use devai_api::{ApiError, ApiResult, codes};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// The discovery record's file name inside a home (the server's own fact).
pub const DISCOVERY_FILE: &str = discovery::DISCOVERY_FILE;

/// How long a call may take before the client tells the operator the server is
/// not answering (a home with a long-running operation must not look hung).
const CALL_TIMEOUT: Duration = Duration::from_secs(120);

pub use devai_api::discovery::ServerInfo;

/// The server published for this home — or the honest refusal: no server, or a
/// record that cannot be read (two facts, two codes).
///
/// This is the ONLY door that answers «is a server published for this home?».
/// There is deliberately no `Option` shortcut: it would collapse a damaged
/// record into «no server», and a window that did so would draw an absent
/// server where the truth is a file the operator must repair
/// (rl/error-handling).
pub fn server_info(home: &Path) -> ApiResult<ServerInfo> {
    match discovery::discover(home) {
        Discovery::Found(info) => Ok(*info),
        Discovery::Absent => Err(ApiError::no_server(home)),
        Discovery::Invalid { path, reason } => Err(ApiError::from_server(
            codes::SERVER_RECORD_INVALID,
            format!(
                "файл обнаружения сервера {} не читается ({reason}) — это не «сервера нет»: \
                 удалите файл и запустите `devai demon` заново",
                path.display()
            ),
        )),
    }
}

/// One thin client session against `devai demon`.
#[derive(Clone, Debug)]
pub struct Client {
    info: ServerInfo,
    home: PathBuf,
    /// The provenance this process declares about itself (`human` | `role`).
    /// It is NOT a permission: the server records the actor and decides the
    /// right itself; the marker only keeps the platform's human-only gate as
    /// strict through the server as it was in process (a role's shell cannot
    /// sign a spec by calling the server).
    session: &'static str,
    /// The attribution this process declares (`--actor`), when it has one.
    actor: Option<String>,
    /// Не пусто — платформа НА ДРУГОЙ МАШИНЕ: вызовы идут через её дверь
    /// (https + сессия спаривания), а не через локальный сокет дома.
    remote: Option<crate::remote::RemoteDoor>,
}

impl Client {
    /// Connect to the server published for `home`. No server → the typed
    /// `no_server` refusal naming `devai demon`; the home is NOT opened here
    /// (REQ-SRV-02 AC1, REQ-SRV-05 AC1).
    pub fn connect(home: &Path) -> ApiResult<Client> {
        Client::connect_as(home, "human")
    }

    /// The same connect with the calling process's provenance declared.
    pub fn connect_as(home: &Path, session: &'static str) -> ApiResult<Client> {
        let info = server_info(home)?;
        Ok(Client {
            info,
            home: home.to_path_buf(),
            session,
            actor: None,
            remote: None,
        })
    }

    /// Клиент к платформе на ДРУГОЙ машине: телефон или окно, у которого дом
    /// живёт не здесь. Дверь — та же, что у страницы телефона (`/rpc`), и
    /// доверие ставит спаривание, а не близость файловой системы.
    pub fn connect_remote(addr: &str, cookie: Option<String>, session: &'static str) -> Client {
        Client {
            // Факты сессии читаются у двери при первом обращении; локального
            // открытия дома здесь нет вовсе, поэтому сведения пустые и честно
            // помечены адресом двери, а не выдуманным домом.
            info: devai_api::discovery::ServerInfo {
                addr: addr.to_string(),
                socket: String::new(),
                pid: 0,
                home: String::new(),
                actor: String::new(),
                scope: "remote".to_string(),
                surface_version: String::new(),
                started_at_ms: 0,
            },
            home: PathBuf::new(),
            session,
            actor: None,
            remote: Some(crate::remote::RemoteDoor::new(addr, cookie)),
        }
    }

    /// Куда этот клиент ходит: имя адреса двери для подписи в интерфейсе.
    pub fn door(&self) -> Option<&str> {
        self.remote.as_ref().map(|r| r.addr.as_str())
    }

    /// Declare the ACTOR this process records its calls under (the same
    /// `--actor` the platform always attributed with). It is attribution, not
    /// permission: the server still decides what may be written.
    pub fn with_actor(mut self, actor: impl Into<String>) -> Client {
        self.actor = Some(actor.into());
        self
    }

    /// The same connect, from an already-read discovery record.
    pub fn from_info(info: ServerInfo, home: &Path) -> Client {
        Client {
            info,
            home: home.to_path_buf(),
            session: "human",
            actor: None,
            remote: None,
        }
    }

    pub fn info(&self) -> &ServerInfo {
        &self.info
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Call one operation BY NAME. The server decides whether the caller may
    /// write; the client sends no permission of its own.
    pub fn call_raw(&self, operation: &str, args: Value) -> ApiResult<Value> {
        if let Some(remote) = &self.remote {
            let answer = remote
                .call(operation, &args)
                .map_err(|e| ApiError::from_server("no_server", e))?;
            return read_envelope(answer);
        }
        let line = self.request_line(Some(operation), args);
        let answer = self.exchange(&line)?;
        read_envelope(answer)
    }

    /// The TYPED form: the request model goes out, the response model comes
    /// back, both the server's own (REQ-SRV-03). A client that compiles against
    /// the API cannot send a shape the contract never declared.
    pub fn call<T: DeserializeOwned>(&self, operation: &str, args: Value) -> ApiResult<T> {
        let value = self.call_raw(operation, args)?;
        serde_json::from_value(value).map_err(|e| {
            ApiError::from_server(
                "bad_response",
                format!("ответ `{operation}` не разобрался как объявленная модель: {e}"),
            )
        })
    }

    /// One published operation through its published request model.
    pub fn op<Req: Serialize, Res: DeserializeOwned>(
        &self,
        operation: &str,
        request: &Req,
    ) -> ApiResult<Res> {
        let args = serde_json::to_value(request).map_err(|e| {
            ApiError::from_server(
                "invalid_input",
                format!("вход `{operation}` не сериализуется: {e}"),
            )
        })?;
        self.call(operation, args)
    }

    /// One of the server's own documents: `session`, `registry`, `openapi`.
    pub fn document(&self, name: &str) -> ApiResult<Value> {
        let line = json!({ "document": name }).to_string();
        let answer = self.exchange(&line)?;
        read_envelope(answer)
    }

    /// Open the streaming subscription of the server (REQ-SRV-06): task
    /// progress when a task ref is given, the cross-task snapshot otherwise.
    ///
    /// No read timeout is set on purpose: the stream speaks on a CHANGE and is
    /// silent otherwise, so a quiet minute is normal, not a symptom. The end of
    /// the stream is the server's own fact — `bye` before a graceful stop, or
    /// the socket closing when the process is gone.
    pub fn subscribe(&self, task: Option<&str>) -> ApiResult<Subscription> {
        let line = json!({ "subscribe": { "task": task } }).to_string();
        let mut stream = self.connect_socket()?;
        stream
            .set_write_timeout(Some(CALL_TIMEOUT))
            .map_err(|e| self.unreachable(e))?;
        stream
            .write_all(format!("{line}\n").as_bytes())
            .map_err(|e| self.unreachable(e))?;
        Ok(Subscription {
            reader: BufReader::new(stream),
        })
    }

    /// The request line, with the provenance this process declares.
    fn request_line(&self, operation: Option<&str>, args: Value) -> String {
        let mut request = json!({
            "session": self.session,
            "args": args,
        });
        if let Some(op) = operation {
            request["op"] = json!(op);
        }
        if let Some(actor) = &self.actor {
            request["actor"] = json!(actor);
        }
        request.to_string()
    }

    /// Send one line, read one line.
    fn exchange(&self, line: &str) -> ApiResult<Value> {
        let mut stream = self.connect_socket()?;
        stream
            .set_write_timeout(Some(CALL_TIMEOUT))
            .and_then(|()| stream.set_read_timeout(Some(CALL_TIMEOUT)))
            .map_err(|e| self.unreachable(e))?;
        stream
            .write_all(format!("{line}\n").as_bytes())
            .map_err(|e| self.unreachable(e))?;
        let mut reader = BufReader::new(stream);
        let mut answer = String::new();
        reader
            .read_line(&mut answer)
            .map_err(|e| self.unreachable(e))?;
        if answer.is_empty() {
            return Err(self.unreachable(std::io::Error::other(
                "сервер закрыл соединение, не ответив",
            )));
        }
        serde_json::from_str(&answer).map_err(|e| {
            ApiError::from_server(
                "bad_response",
                format!("сервер ответил не JSON ({e}): {}", first_line(&answer)),
            )
        })
    }

    fn connect_socket(&self) -> ApiResult<UnixStream> {
        UnixStream::connect(self.info.socket_path()).map_err(|e| self.unreachable(e))
    }

    fn unreachable(&self, e: std::io::Error) -> ApiError {
        // The published record is stale or the process died: the honest answer
        // is still "no server", never a silent fallback to a local home.
        ApiError::from_server(
            codes::NO_SERVER,
            format!(
                "сервер платформы не отвечает по двери {} — проверьте `devai demon` в доме {} ({e})",
                self.info.socket_path().display(),
                self.home.display()
            ),
        )
    }
}

/// Unwrap the server's envelope into the answer, or the platform's own error.
fn read_envelope(answer: Value) -> ApiResult<Value> {
    if answer.get("ok").and_then(Value::as_bool) == Some(true) {
        return Ok(answer.get("data").cloned().unwrap_or(Value::Null));
    }
    let code = answer
        .pointer("/error/code")
        .and_then(Value::as_str)
        .unwrap_or(codes::UNKNOWN_OPERATION);
    let message = answer
        .pointer("/error/message")
        .and_then(Value::as_str)
        .unwrap_or("сервер отказал без объяснения");
    // A structured refusal keeps its structure across the boundary: the
    // contract gate's violation list is data the console formats, not prose it
    // re-parses.
    if code == "contract_violation"
        && let (Some(contract), Some(violations)) = (
            answer.pointer("/error/contract").and_then(Value::as_str),
            answer
                .pointer("/error/violations")
                .and_then(Value::as_array),
        )
    {
        return Err(ApiError::ContractRejected {
            contract: contract.to_string(),
            violations: violations
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
        });
    }
    // The refusal keeps the server's OWN sentence: the console renders it
    // byte-identically to the pre-split one (REQ-MUT-08), while the "no
    // server" and "unreachable" facts name the home themselves.
    Err(ApiError::from_server(code, message))
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("").trim()
}

/// One open subscription: yields the server's events as they arrive.
pub struct Subscription {
    reader: BufReader<UnixStream>,
}

impl Subscription {
    /// The next event, blocking until the server sends one or the stream
    /// closes. `None` means the server closed the stream (a graceful stop is
    /// announced by the server's own `bye` event before this).
    pub fn next_event(&mut self) -> std::io::Result<Option<ServerEvent>> {
        let mut line = String::new();
        let read = self.reader.read_line(&mut line)?;
        if read == 0 {
            return Ok(None);
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            return Ok(None);
        }
        let value: Value = serde_json::from_str(line).map_err(std::io::Error::other)?;
        Ok(Some(ServerEvent {
            event: value
                .get("event")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            data: value
                .get("data")
                .map(|data| data.to_string())
                .unwrap_or_default(),
        }))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerEvent {
    pub event: String,
    pub data: String,
}

impl ServerEvent {
    pub fn json<T: DeserializeOwned>(&self) -> Option<T> {
        serde_json::from_str(&self.data).ok()
    }
}
