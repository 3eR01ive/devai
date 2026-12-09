//! The phone's door — and nothing else.
//!
//! There is NO catalogue here. Until this milestone the phone kept its own
//! list of 62 commands («имя → обработчик»), plus a test that pinned it to the
//! window's table; that second catalogue WAS the problem the split exists to
//! remove: a surface deciding for itself what may be called. Now the phone
//! forwards ONE published operation, by name, to `devai demon` — the same
//! server the window calls through `platform_call` and the console through
//! `devai task …` (REQ-SRV-05 AC3). Which operations exist, their class and
//! whether a write is allowed is the SERVER's answer; the phone adds only
//! attribution (`<operator> · телефон: …`) so history names the device while
//! the person stays the author (REQ-LAN-06).
//!
//! What does live here is the ACCESS it serves: the five controls of the
//! machine that shares itself (enable/disable/invite/disconnect/status). They
//! are machine state, not platform data, and they stay on this machine.

use tauri::State;

use crate::commands::{AppState, UiError};
use crate::lan::server::{start_access, stop_access};
use crate::lan::state::{DeviceClaim, LanStatus, actor_marker};

/// The HTTP/JSON surface of the phone as ONE recorded shape contract. A second
/// consumer (a generated client, a test) reads this table instead of
/// reverse-engineering the routes.
pub struct SurfaceContract {
    pub surface: &'static str,
    pub version: u32,
    pub shape: &'static str,
}

pub const LAN_SURFACE_CONTRACTS: &[SurfaceContract] = &[
    SurfaceContract {
        surface: "phone-http",
        version: 4,
        shape: "GET / ?token=<invite> | cookie -> 200 shell / 401 / 403; GET /pair[?token] -> 200 {state:paired|invite} / 401 / 403; GET /session -> 200 SessionInfo (факты машины, без домена) / 401; POST /rpc {op,args} -> {ok,data|error} — операция уходит СЕРВЕРУ по имени; GET /events[?task] -> 200 text/event-stream (поток сервера, пересланный как есть) / 401 / 503 сервера нет; GET /*path -> paired asset",
    },
    SurfaceContract {
        surface: "phone-rpc",
        version: 2,
        shape: "one-shot invitation token pairs exactly one device session; session cookie is the only key; disable revokes at once; the body names an operation (`op`) and its declared args (`args`) — no command table, no second permission",
    },
];

/// The field names of the RPC envelope. Pinned against `types.ts` and against
/// the serde shape the phone answers with, so the mirror cannot drift.
pub const RPC_ENVELOPE_FIELDS: &[&str] = &["ok", "data", "error"];

/// The window's one-button switch over the phone access. The state comes
/// from the live server, never from a request flag (REQ-LAN-01 AC4).
#[tauri::command]
pub fn lan_status(state: State<AppState>) -> LanStatus {
    state.lan.status()
}

/// «включить»: bind the machine's home-segment address and start serving.
/// A refusal (no address, port taken) leaves the window honestly «выключен»
/// with the reason (REQ-LAN-01 AC5).
#[tauri::command]
pub fn lan_enable(app: tauri::AppHandle, state: State<AppState>) -> Result<LanStatus, UiError> {
    start_access(app, state.lan.clone())
}

/// «отключить»: state off immediately, every session revoked, the listener
/// asked to stop — the next request from the phone is refused (REQ-LAN-04
/// AC6, REQ-LAN-09 AC4).
#[tauri::command]
pub fn lan_disable(state: State<AppState>) -> LanStatus {
    stop_access(&state.lan)
}

/// Issue a fresh one-time invitation. The PREVIOUS invitation is retired;
/// already paired phones stay connected (ratified Q2 «может», REQ-LAN-04).
#[tauri::command]
pub fn lan_new_invite(state: State<AppState>) -> Result<LanStatus, UiError> {
    state.lan.new_invite()?;
    Ok(state.lan.status())
}

/// Выдать код КОНКРЕТНОЙ просьбе телефона: приглашение выпускается и
/// возвращается в статусе, а просящий телефон получает его со своей стороны
/// опросом — человеку на машине достаточно одного нажатия.
#[tauri::command(rename_all = "snake_case")]
pub fn lan_grant_invite(state: State<AppState>, id: String) -> Result<LanStatus, UiError> {
    state.lan.grant_invite_request(&id)?;
    Ok(state.lan.status())
}

/// Disconnect ONE paired device by the session id the status published.
#[tauri::command(rename_all = "snake_case")]
pub fn lan_disconnect(state: State<AppState>, id: String) -> LanStatus {
    state.lan.disconnect(&id);
    state.lan.status()
}

/// THE phone's one data door: a published operation, by name, forwarded to the
/// server with the device attribution. The answer (or the server's refusal) is
/// returned unchanged — the phone decides nothing about what may be written.
pub fn call_as_phone(
    app: &tauri::AppHandle,
    device: &DeviceClaim,
    operation: &str,
    args: &serde_json::Value,
) -> Result<serde_json::Value, UiError> {
    use tauri::Manager;
    let (home, base) = {
        let state = app.state::<AppState>();
        let info = state.session();
        (std::path::PathBuf::from(&info.home), info.actor.clone())
    };
    let client = devai_client::Platform::new(home, actor_marker(&base, device));
    Ok(client.call::<serde_json::Value>(operation, args.clone())?)
}

/// The machine's own session facts — the status bar of the page, not domain
/// data: which home this machine watches and which registry it belongs to.
/// Served on its own route (`GET /session`), never through the operation door.
pub fn session_facts(app: &tauri::AppHandle) -> crate::session::SessionInfo {
    use tauri::Manager;
    let state = app.state::<AppState>();
    state.session().clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frontend(rel: &str) -> String {
        let dir = env!("CARGO_MANIFEST_DIR");
        std::fs::read_to_string(format!("{dir}/frontend/src/{rel}")).unwrap()
    }

    /// The phone surface is ONE contract: the HTTP shape and the JSON envelope
    /// the page parses are declared once, here, and this test reads both sides
    /// so a route that disappears or an envelope field that is renamed fails
    /// before the phone does (ux/contract-stability).
    #[test]
    fn the_phone_surface_is_declared_once_and_matches_the_page() {
        let http = LAN_SURFACE_CONTRACTS
            .iter()
            .find(|c| c.surface == "phone-http")
            .expect("the phone's HTTP surface is registered");
        for route in ["GET /", "/pair", "/session", "POST /rpc", "/events"] {
            assert!(
                http.shape.contains(route),
                "the surface record must name `{route}`: {}",
                http.shape
            );
        }
        assert!(
            http.shape.contains("{op,args}"),
            "the one data door names an OPERATION and its args: {}",
            http.shape
        );

        // The envelope fields are the page's, not a second opinion.
        let types = frontend("types.ts");
        let envelope = types
            .split("export interface RpcResponse<T> {")
            .nth(1)
            .expect("the page declares the RPC envelope");
        for field in RPC_ENVELOPE_FIELDS {
            assert!(
                envelope.contains(&format!("{field}")),
                "RpcResponse must carry `{field}`: {envelope}"
            );
        }
        // And the request body names the operation, not a command.
        let request = types
            .split("export interface RpcRequest {")
            .nth(1)
            .expect("the page declares the RPC request");
        assert!(request.contains("op: string"), "{request}");
        assert!(request.contains("args:"), "{request}");
        assert!(
            !request.contains("command"),
            "a command field is a catalogue: {request}"
        );
    }
}
