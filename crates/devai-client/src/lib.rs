//! The client side of the platform split (REQ-SRV-05): one door to `devai
//! demon` for every thin client — the window, the phone page and the console.
//!
//! A client here owns NO store handle, NO home path resolution and NO rule
//! about what may be written: it names an operation, sends its input, and
//! draws (or prints) what the server answered. The class of the operation
//! (read / mutation / registry) and the right to run it live on the server
//! — the client never declares either (REQ-SRV-04 AC1/AC3).
//!
//! Discovery is a file the server itself writes when it starts
//! (`<home>/demon.json`, beside `<home>/demon.lock`): a client that finds no
//! such file says "сервера нет" and names `devai demon` instead of opening
//! the home behind the server's back (REQ-SRV-02 AC1/AC3).
//!
//! The transport is a plain HTTP/1.1 request over a socket — the server
//! answers a single `Connection: close` response, so the client needs no
//! connection pool, no TLS and no third-party runtime. The SSE subscription
//! reads the event lines as they arrive, so a live card updates without a
//! re-request (REQ-SRV-06).

pub mod platform;

pub use platform::Platform;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use devai_api::{ApiError, ApiResult};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// The discovery record the server writes on start and removes on a graceful
/// stop (`<home>/demon.json`). It is the ONLY thing a client needs to find
/// the platform: address, pid, home, actor and the declared scope.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ServerInfo {
    /// `host:port` the server is listening on (loopback by default).
    pub addr: String,
    pub pid: u32,
    pub home: String,
    /// The server's OWN actor identity — the single author every write is
    /// recorded under (REQ-SRV-01 AC3).
    pub actor: String,
    /// `read` or `write`: what the server permits at all (REQ-SRV-04 AC1).
    pub scope: String,
    /// The published surface version the server runs.
    pub surface_version: String,
    /// Unix milliseconds the server started at.
    pub started_at_ms: i64,
}

impl ServerInfo {
    /// The base URL a browser page (the phone, the webview) can subscribe to.
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

/// The discovery file name inside a home.
pub const DISCOVERY_FILE: &str = "demon.json";

/// Read the discovery record of a home, if a server published one.
pub fn discovery(home: &Path) -> Option<ServerInfo> {
    let text = std::fs::read_to_string(home.join(DISCOVERY_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Is a server published for this home at all? A cheap question the clients
/// ask before they claim anything about the platform.
pub fn server_info(home: &Path) -> ApiResult<ServerInfo> {
    discovery(home).ok_or_else(|| ApiError::no_server(home))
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
        })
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
    pub fn call_raw(
        &self,
        operation: &str,
        args: serde_json::Value,
    ) -> ApiResult<serde_json::Value> {
        let body = serde_json::json!({ "args": args }).to_string();
        let (status, text) = self
            .request("POST", &format!("/v1/ops/{operation}"), Some(&body))
            .map_err(|e| unreachable_server(&self.home, &self.info.addr, e))?;
        let envelope: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
            ApiError::from_server(
                "bad_response",
                format!("сервер ответил не JSON ({e}): {}", first_line(&text)),
            )
        })?;
        if envelope.get("ok").and_then(|v| v.as_bool()) == Some(true) {
            return Ok(envelope
                .get("data")
                .cloned()
                .unwrap_or(serde_json::Value::Null));
        }
        let code = envelope
            .pointer("/error/code")
            .and_then(|v| v.as_str())
            .unwrap_or(if status == 404 {
                devai_api::codes::UNKNOWN_OPERATION
            } else {
                "server_refused"
            });
        let message = envelope
            .pointer("/error/message")
            .and_then(|v| v.as_str())
            .unwrap_or("сервер отказал без объяснения");
        // A structured refusal keeps its structure across the boundary: the
        // contract gate's violation list is data the console formats, not
        // prose it re-parses.
        if code == "contract_violation" {
            if let (Some(contract), Some(violations)) = (
                envelope.pointer("/error/contract").and_then(|v| v.as_str()),
                envelope
                    .pointer("/error/violations")
                    .and_then(|v| v.as_array()),
            ) {
                return Err(ApiError::ContractRejected {
                    contract: contract.to_string(),
                    violations: violations
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect(),
                });
            }
        }
        Err(ApiError::from_server(code, message))
    }

    /// The typed form of [`Client::call_raw`].
    pub fn call<T: DeserializeOwned>(
        &self,
        operation: &str,
        args: serde_json::Value,
    ) -> ApiResult<T> {
        let value = self.call_raw(operation, args)?;
        serde_json::from_value(value).map_err(|e| {
            ApiError::from_server(
                "bad_response",
                format!("ответ `{operation}` не разобрался как {e}"),
            )
        })
    }

    /// Fetch one of the server's own documents (`/v1/session`, `/v1/health`,
    /// `/v1/openapi.json`, `/v1/registry`).
    pub fn get_raw(&self, path: &str) -> ApiResult<serde_json::Value> {
        let (_status, text) = self
            .request("GET", path, None)
            .map_err(|e| unreachable_server(&self.home, &self.info.addr, e))?;
        serde_json::from_str(&text).map_err(|e| {
            ApiError::from_server("bad_response", format!("{path}: ответ не JSON ({e})"))
        })
    }

    /// Open the streaming subscription of the server (REQ-SRV-06): task
    /// events when a task ref is given, the cross-task snapshot otherwise.
    pub fn subscribe(&self, task: Option<&str>) -> ApiResult<Subscription> {
        let path = match task {
            Some(t) => format!("/v1/events?task={}", url_encode(t)),
            None => "/v1/events".to_string(),
        };
        let mut stream = TcpStream::connect(&self.info.addr)
            .map_err(|e| unreachable_server(&self.home, &self.info.addr, e))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3600)));
        let actor_header = match &self.actor {
            Some(a) => format!("X-Devai-Actor: {a}\r\n"),
            None => String::new(),
        };
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {}\r\nAccept: text/event-stream\r\n{actor_header}Connection: close\r\n\r\n",
            self.info.addr
        );
        stream
            .write_all(request.as_bytes())
            .map_err(|e| unreachable_server(&self.home, &self.info.addr, e))?;
        Ok(Subscription {
            reader: BufReader::new(stream),
        })
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> std::io::Result<(u16, String)> {
        let mut stream = TcpStream::connect(&self.info.addr)?;
        stream.set_read_timeout(Some(Duration::from_secs(120)))?;
        stream.set_write_timeout(Some(Duration::from_secs(120)))?;
        let actor_header = match &self.actor {
            Some(a) => format!("X-Devai-Actor: {a}\r\n"),
            None => String::new(),
        };
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nAccept: application/json\r\nX-Devai-Session: {}\r\n{actor_header}Connection: close\r\n",
            self.info.addr, self.session
        );
        if let Some(body) = body {
            request.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                body.len()
            ));
        }
        request.push_str("\r\n");
        if let Some(body) = body {
            request.push_str(body);
        }
        stream.write_all(request.as_bytes())?;
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw)?;
        let text = String::from_utf8_lossy(&raw).to_string();
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text.as_str(), ""));
        let status = head
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);
        Ok((status, decode_chunked(head, body)))
    }
}

fn unreachable_server(home: &Path, addr: &str, e: std::io::Error) -> ApiError {
    // The published record is stale or the process died: the honest answer is
    // still "no server", never a silent fallback to a local home.
    ApiError::from_server(
        devai_api::codes::NO_SERVER,
        format!(
            "сервер платформы не отвечает по адресу {addr} — проверьте `devai demon` в доме {} ({e})",
            home.display()
        ),
    )
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("").trim()
}

/// Undo `Transfer-Encoding: chunked` when the server used it (a streamed
/// response), leaving a plain body untouched otherwise. Framing bytes are the
/// transport's, never the payload's.
fn decode_chunked(head: &str, body: &str) -> String {
    let chunked = head.lines().any(|l| {
        l.to_ascii_lowercase()
            .contains("transfer-encoding: chunked")
    });
    if !chunked {
        return body.to_string();
    }
    let bytes = body.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let line_end = match body[i..].find("\r\n") {
            Some(n) => i + n,
            None => break,
        };
        let size_txt = body[i..line_end].split(';').next().unwrap_or("").trim();
        let size = match usize::from_str_radix(size_txt, 16) {
            Ok(n) => n,
            Err(_) => break,
        };
        if size == 0 {
            break;
        }
        let start = line_end + 2;
        let end = (start + size).min(bytes.len());
        out.extend_from_slice(&bytes[start..end]);
        i = end + 2;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// One open SSE subscription: yields the server's events as they arrive.
pub struct Subscription {
    reader: BufReader<TcpStream>,
}

impl Subscription {
    /// The next event, blocking until the server sends one or the stream
    /// closes. `None` means the server closed the stream (a graceful stop is
    /// announced by the server's own `bye` event before this).
    pub fn next_event(&mut self) -> std::io::Result<Option<ServerEvent>> {
        let mut event = String::new();
        let mut data = String::new();
        loop {
            let mut line = String::new();
            let n = self.reader.read_line(&mut line)?;
            if n == 0 {
                return Ok(None);
            }
            let line = line.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                if data.is_empty() && event.is_empty() {
                    continue;
                }
                return Ok(Some(ServerEvent { event, data }));
            }
            if let Some(v) = line.strip_prefix("event:") {
                event = v.trim().to_string();
            } else if let Some(v) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(v.trim_start());
            }
            // Any other line (comment/heartbeat, chunk framing) is transport
            // noise and is ignored on purpose.
        }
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

/// Percent-encode the characters a query value cannot carry literally.
fn url_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
