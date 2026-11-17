//! The discovery record the SERVER publishes about itself (REQ-SRV-02 AC1).
//!
//! `devai demon` writes `<home>/demon.json` at start and removes it on a
//! graceful stop. It is the only thing a client needs to find the platform:
//! the local IPC door (the transport every Rust client — window, phone bridge,
//! console — uses) and the HTTP address (the door a browser page or an outside
//! tool uses: OpenAPI, the event stream).
//!
//! The record lives in the API crate, not in the client crate: BOTH sides of
//! the boundary write or read it, so it is shared contract, and the server
//! must not depend on its own client (mt/dependency-direction).

use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The record's file name inside a home.
pub const DISCOVERY_FILE: &str = "demon.json";

/// The local IPC socket's file name inside a home. It is a unix socket, not a
/// port: the platform's own clients talk to the server over local IPC, and
/// nothing of the platform's is reachable as a network service of its own.
pub const IPC_SOCKET_FILE: &str = "demon.sock";

/// What the server published about itself when it started.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
pub struct ServerInfo {
    /// `host:port` the HTTP surface listens on (loopback by default) — the door
    /// the browser page and outside tools use.
    pub addr: String,
    /// Absolute path of the local IPC socket the platform's own clients use.
    pub socket: String,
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
    /// The base URL a browser page (the phone, the webview) subscribes to.
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// The local IPC socket a Rust client connects to.
    pub fn socket_path(&self) -> &Path {
        Path::new(&self.socket)
    }
}

/// The answer to «is a server published for this home?» — three DIFFERENT
/// facts, never one `None` (rel/error-context): a missing record means no
/// server, a record that cannot be read or parsed means the client must say
/// so instead of presenting the home as unserved.
#[derive(Debug, Clone)]
pub enum Discovery {
    /// No record: nobody has started a server on this home.
    Absent,
    /// A record exists but does not parse `k+v` into a server fact.
    Invalid { path: PathBuf, reason: String },
    /// A server published itself.
    Found(Box<ServerInfo>),
}

/// Where the discovery record of a home lives.
pub fn record_path(home: &Path) -> PathBuf {
    home.join(DISCOVERY_FILE)
}

/// Where the local IPC socket of a home lives.
pub fn socket_path(home: &Path) -> PathBuf {
    home.join(IPC_SOCKET_FILE)
}

/// Read the discovery record of a home.
pub fn discover(home: &Path) -> Discovery {
    let path = record_path(home);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Discovery::Absent,
        Err(e) => {
            return Discovery::Invalid {
                path,
                reason: format!("файл обнаружения не читается: {e}"),
            };
        }
    };
    match serde_json::from_str::<ServerInfo>(&text) {
        Ok(info) => Discovery::Found(Box::new(info)),
        Err(e) => Discovery::Invalid {
            path,
            reason: format!("файл обнаружения повреждён: {e}"),
        },
    }
}
