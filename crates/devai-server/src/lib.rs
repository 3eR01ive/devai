//! `devai demon` — the platform SERVER (REQ-SRV-01/02).
//!
//! The process owns the home, the store and the single write path. Clients
//! (window, phone page, console) never open the home: they call operations by
//! name, subscribe to the event stream, and draw. Which operations write, and
//! whether a write is allowed at all, is decided HERE from the published table
//! and this server's own scope — a client sends no permission with its call
//! (REQ-SRV-04).
//!
//! The process is started EXPLICITLY, by the operator, and only by that
//! command: no unit, no autostart, no watchdog (REQ-SRV-02 constraints). A
//! second start against the same home is refused with the running address
//! (`<home>/demon.lock`, flock) and never steals the home from the first.
//!
//! Two doors, one table (and they answer the same way):
//! * [`ipc`] — a unix socket inside the home. The platform's OWN clients use
//!   it; the server is not a network service of its own.
//! * [`http`] — loopback HTTP. Browser pages (the phone, a webview) and outside
//!   tools use it, and it serves the OpenAPI document a generated client reads.
//!
//! Module map: `demon` holds the ownership and the one dispatch door, `dispatch`
//! the table lookup, `stream` the subscription every client waits on, `watch`
//! the kernel-side wake when the home changes, `events` the typed stream,
//! `instance` the single-instance guard, `http`/`ipc` the two transports,
//! `openapi` the generated document.

pub mod demon;
pub mod dispatch;
pub mod events;
pub mod http;
pub mod instance;
pub mod ipc;
pub mod openapi;
pub mod stream;
pub mod watch;
pub mod wire;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use devai_api::ApiError;

pub use demon::{Caller, Demon, Scope};
pub use events::{KEEP_ALIVE_MS, StreamError, StreamEvent, StreamSnapshot};
pub use http::router;
pub use instance::{Instance, Occupied};
pub use stream::{Stream, Subscription};

/// How long a graceful stop waits for its subscribers to read their `bye`.
/// The wait ends as soon as the last subscriber is gone; the bound only covers
/// a client that stopped reading and would otherwise hold the stop forever.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// What the operator asked for on the command line.
pub struct Options {
    pub home: PathBuf,
    pub actor: Option<String>,
    /// `host:port`; the default is loopback:0 (an ephemeral port the operator
    /// reads on the readiness line).
    pub bind: String,
    pub scope: Scope,
}

/// Why the server did not start. Both are facts the operator acts on, never a
/// stack trace.
#[derive(Debug)]
pub enum ServeError {
    AlreadyRunning(Occupied),
    Io(std::io::Error),
    Api(ApiError),
}

impl std::fmt::Display for ServeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ServeError::AlreadyRunning(o) => write!(f, "{}", crate::instance::occupied_message(o)),
            ServeError::Io(e) => write!(f, "{e}"),
            ServeError::Api(e) => write!(f, "{e}"),
        }
    }
}

impl From<std::io::Error> for ServeError {
    fn from(e: std::io::Error) -> ServeError {
        ServeError::Io(e)
    }
}

/// Start the server and block until it is stopped (Ctrl-C). The readiness line
/// prints the addresses the clients need; the OpenAPI document is served from
/// the same table the calls are dispatched from.
pub fn serve(opts: Options) -> Result<(), ServeError> {
    let actor = opts
        .actor
        .clone()
        .unwrap_or_else(|| std::env::var("USER").unwrap_or_else(|_| "operator".to_string()));
    let instance = match Instance::acquire(&opts.home)? {
        Ok(instance) => instance,
        Err(occupied) => return Err(ServeError::AlreadyRunning(occupied)),
    };
    let demon = Arc::new(Demon::open(&opts.home, &actor, opts.scope).map_err(ServeError::Api)?);
    // The guard belongs to the Demon from here: `home.activate` swaps it for
    // the guard of the home the server serves next.
    demon.hold(instance);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    // The IPC socket is bound INSIDE the runtime: `tokio::net::UnixListener`
    // registers with the reactor at bind time, so binding before `block_on`
    // panics with "there is no reactor running" (found by the real-binary
    // lifecycle test, 01a1e0d0).
    runtime.block_on(run(demon, &opts.bind))
}

/// The serving phase: bind, publish, announce, accept on both doors, and stop
/// gracefully (one `bye` to every subscriber before the sockets close).
async fn run(demon: Arc<Demon>, bind: &str) -> Result<(), ServeError> {
    let listener = ipc::bind(&demon.home())?;
    let tcp = tokio::net::TcpListener::bind(bind).await?;
    let addr = tcp.local_addr()?;
    demon.bind_addr(&addr.to_string());
    // Before the readiness line: a subscriber that arrives after it reads must
    // never have missed a change of the home it asks about.
    demon.watch_home().map_err(ServeError::Io)?;
    demon.publish_record()?;
    print_readiness(&demon, addr);
    tokio::spawn(ipc::serve(demon.clone(), listener));
    let served = axum::serve(tcp, router(demon.clone()).into_make_service())
        .with_graceful_shutdown(announce_stop(demon.clone()))
        .await;
    // The door and the record of the served home go together: a client that
    // looks afterwards finds neither a record nor a socket to dial.
    demon.release_ownership();
    ipc::unbind(demon.socket());
    served.map_err(ServeError::Io)
}

/// The operator's Ctrl-C: announce the stop, then wait for every live
/// subscription to receive its `bye` and close — an event, not a guessed
/// sleep. The wait is bounded so a client that stopped reading cannot hold the
/// stop open forever; after it the sockets close.
async fn announce_stop(demon: Arc<Demon>) {
    // A planned stop is the operator's Ctrl-C OR a SIGTERM from the shell (kill,
    // a session manager): both must leave no server behind, or the next client
    // reads a stale record and has to guess.
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("invariant: SIGTERM is a signal this process can observe");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
    demon.begin_stop();
    // REQ-SRV-07 AC4: the server OWNS the runs. A planned stop aborts the ones
    // this home still has live — with their reason on the row — instead of
    // leaving a detached role working after the platform is gone.
    match demon.abort_live_runs(
        "остановлено вместе с сервером: прогон принадлежит серверу, его остановка обрывает прогон \
         (REQ-SRV-07 AC4)",
    ) {
        Ok(0) => {}
        Ok(n) => {
            println!("devai demon: {n} прогон(ов) оборваны вместе с сервером (причина записана)")
        }
        Err(e) => eprintln!("devai demon: живые прогоны не удалось закрыть: {e}"),
    }
    println!("devai demon: останавливаюсь — подписчики получают `bye`");
    demon.stream().wait_until_idle(STOP_GRACE).await;
}

/// What the operator reads on start: where the server is, what it holds, and
/// what it did to the home before serving it.
fn print_readiness(demon: &Demon, addr: std::net::SocketAddr) {
    println!(
        "devai demon: слушаю http://{addr} (дом: {}, автор записей: {}, область: {})",
        demon.home().display(),
        demon.actor(),
        demon.scope().as_str()
    );
    println!("devai demon: местная дверь — {}", demon.socket().display());
    println!("devai demon: спецификация — http://{addr}/v1/openapi.json");
    if demon.orphans_closed() > 0 {
        println!(
            "devai demon: {} прогон(ов) помечены прерванными (владелец доказанно мёртв; \
             перезапуск — решение человека)",
            demon.orphans_closed()
        );
    }
    println!("devai demon: остановка — Ctrl-C (или SIGTERM)");
}
