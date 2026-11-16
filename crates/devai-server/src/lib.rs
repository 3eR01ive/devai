//! `devai demon` — the platform SERVER (REQ-SRV-01/02).
//!
//! The process owns the home, the store and the single write path. Clients
//! (window, phone page, console) never open the home: they call operations by
//! name over this boundary, subscribe to the event stream, and draw. Which
//! operations write, and whether a write is allowed at all, is decided HERE
//! from the published registry class and this server's own scope — a client
//! sends no permission with its call (REQ-SRV-04).
//!
//! The process is started EXPLICITLY, by the operator, and only by that
//! command: no unit, no autostart, no watchdog (REQ-SRV-02 constraints). A
//! second start against the same home is refused with the running address
//! (`<home>/demon.lock`, flock) and never steals the home from the first.

pub mod dispatch;
pub mod openapi;

use std::collections::HashMap;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderValue, Request, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use devai_api::{
    Api, ApiError, Homes, OpClass, SURFACE_VERSION, SessionKind, operations, publication,
};
use devai_client::{DISCOVERY_FILE, ServerInfo};
use futures_util::stream::{self, Stream, StreamExt};
use serde_json::{Value, json};

use dispatch::Failure;

/// How often the subscription sends a snapshot (declared in the OpenAPI
/// document as `tick_ms`, so a client never guesses).
pub const TICK_MS: u64 = 2000;

/// What the server permits. Read scope serves the observation plane only; a
/// Mutation-class call is refused here, by the server, with one code every
/// client reads the same way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Read,
    Write,
}

impl Scope {
    pub fn parse(text: &str) -> Option<Scope> {
        match text {
            "read" | "read-only" | "readonly" => Some(Scope::Read),
            "write" | "read-write" => Some(Scope::Write),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Read => "read",
            Scope::Write => "write",
        }
    }
}

/// Everything the server holds: the ONE write handle, the homes registry, the
/// declared scope and the stop flag the stream watches.
pub struct Demon {
    inner: Mutex<Inner>,
    home: PathBuf,
    actor: String,
    scope: Scope,
    stopping: AtomicBool,
}

struct Inner {
    api: Api,
    homes: Homes,
}

impl Demon {
    /// Open the home and take ownership of it. This is the server's own door:
    /// it is the ONE place a store handle exists in the whole milestone.
    pub fn open(home: &Path, actor: &str, scope: Scope) -> devai_api::ApiResult<Demon> {
        let api = Api::open_session(home, actor, SessionKind::Human)?;
        let homes = Homes::load(home)?;
        Ok(Demon {
            inner: Mutex::new(Inner { api, homes }),
            home: home.to_path_buf(),
            actor: actor.to_string(),
            scope,
            stopping: AtomicBool::new(false),
        })
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn actor(&self) -> &str {
        &self.actor
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }

    /// Is the operation a write according to the REGISTRY (never the caller)?
    fn writes(name: &str) -> Option<bool> {
        operations()
            .iter()
            .find(|o| o.name == name)
            .map(|o| o.class != OpClass::Read)
    }

    /// The one dispatch door: refuse what is not published, refuse a write in
    /// read scope, then run the operation.
    ///
    /// `session` is the provenance the CALLER declared about itself
    /// (`human` | `role`). It is not a permission — the write decision is the
    /// registry class plus this server's scope — but it keeps the platform's
    /// human-only gates exactly as strict through the server as they were in
    /// process: a role's shell that reaches the server is still a role.
    pub fn call(
        &self,
        name: &str,
        args: &Value,
        session: SessionKind,
        actor: Option<&str>,
    ) -> Result<Value, Failure> {
        let Some(writes) = Self::writes(name) else {
            return Err(Failure::Unknown);
        };
        if writes && self.scope == Scope::Read {
            return Err(Failure::ReadOnly { class: "mutation" });
        }
        // `home.activate` is the ONE operation whose answer is a NEW handle:
        // it is the server's own session switch, not a client-side reload.
        if name == "home.activate" {
            return self.activate(args);
        }
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Inner { api, homes } = &mut *inner;
        // A caller may declare WHO it acts for (the platform always
        // attributed acts by actor string) and whether it IS a role run.
        // Neither is a permission: the server still decides the write. The
        // handle is opened for the ONE call when the attribution differs from
        // the server's own, so the authored row carries the same name it
        // always did while the server stays the single writer process.
        let declared_actor = actor.filter(|a| !a.is_empty() && *a != self.actor);
        if session == SessionKind::Role || declared_actor.is_some() {
            let who = declared_actor.unwrap_or(self.actor.as_str());
            let mut one = Api::open_session(&self.home, who, session)?;
            return dispatch::call(&mut one, homes, name, args);
        }
        dispatch::call(api, homes, name, args)
    }

    fn activate(&self, args: &Value) -> Result<Value, Failure> {
        let path = args.get("path").and_then(|v| v.as_str()).ok_or_else(|| {
            Failure::Api(ApiError::from_server(
                "invalid_input",
                "в вызове нет обязательного поля `path`",
            ))
        })?;
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let reopened = Api::activate_home(&mut inner.homes, path, &self.actor)?;
        inner.api = reopened;
        Ok(json!({ "home": path }))
    }

    /// The session facts a client learns on connect (and on `hello`).
    pub fn info(&self, addr: &str) -> ServerInfo {
        ServerInfo {
            addr: addr.to_string(),
            pid: std::process::id(),
            home: self.home.display().to_string(),
            actor: self.actor.clone(),
            scope: self.scope.as_str().to_string(),
            surface_version: SURFACE_VERSION.to_string(),
            started_at_ms: chrono::Utc::now().timestamp_millis(),
        }
    }

    /// One streaming snapshot: the task's progress when a task is named, the
    /// cross-task executions always. The client draws; it never reads files.
    fn snapshot(&self, task: Option<&str>) -> Value {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let active = inner.api.task_active().ok();
        let progress = match task {
            Some(t) => inner.api.task_progress(t).ok(),
            None => None,
        };
        let error = match (task, &progress) {
            (Some(t), None) => Some(json!({ "task": t, "code": "not_found" })),
            _ => None,
        };
        json!({
            "at": chrono::Utc::now().timestamp_millis(),
            "task": task,
            "progress": progress,
            "active": active,
            "error": error,
        })
    }

    pub fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    pub fn begin_stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
    }
}

// ---------------------------------------------------------------------------
// HTTP boundary
// ---------------------------------------------------------------------------

fn envelope_error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    let body = json!({ "ok": false, "error": { "code": code, "message": message.into() } });
    (status, axum::Json(body)).into_response()
}

fn failure_response(failure: Failure) -> Response {
    match failure {
        Failure::Unknown => envelope_error(
            StatusCode::NOT_FOUND,
            devai_api::codes::UNKNOWN_OPERATION,
            "операции нет в опубликованном реестре — сервер не догадывается, что имелось в виду",
        ),
        Failure::ReadOnly { class } => envelope_error(
            StatusCode::FORBIDDEN,
            devai_api::codes::READ_ONLY_SERVER,
            format!(
                "сервер запущен в области `read`: операция класса `{class}` здесь не выполняется — \
                 перезапустите сервер с `--scope write`, если запись действительно нужна"
            ),
        ),
        Failure::NotImplemented => envelope_error(
            StatusCode::OK,
            devai_api::codes::NOT_IMPLEMENTED,
            "операция объявлена в реестре, но в этой сборке сервера маршрута ещё нет",
        ),
        Failure::Api(e) => {
            // A refusal that carries STRUCTURED facts keeps them on the wire:
            // the contract gate publishes the full violation list, and a
            // client renders it as the platform always did (REQ-FG-08). The
            // text alone would make a second consumer parse prose.
            let mut error = json!({
                "code": e.code().0,
                "message": e.to_string(),
            });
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
    }
}

async fn op_call(
    State(demon): State<Arc<Demon>>,
    AxumPath(name): AxumPath<String>,
    headers: axum::http::HeaderMap,
    body: Option<axum::Json<Value>>,
) -> Response {
    let args = body
        .map(|axum::Json(v)| match v.get("args") {
            // The client sends `{ "args": {...} }`; a bare object is accepted
            // as the args themselves so a hand-written curl stays readable.
            Some(inner) => inner.clone(),
            None => v,
        })
        .unwrap_or_else(|| json!({}));
    let session = match headers.get("x-devai-session").and_then(|v| v.to_str().ok()) {
        Some("role") => SessionKind::Role,
        _ => SessionKind::Human,
    };
    let actor = headers
        .get("x-devai-actor")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let demon2 = demon.clone();
    let result =
        tokio::task::spawn_blocking(move || demon2.call(&name, &args, session, actor.as_deref()))
            .await
            .unwrap_or_else(|e| {
                Err(Failure::Api(ApiError::from_server(
                    "server_panic",
                    format!("операция упала в сервере: {e}"),
                )))
            });
    match result {
        Ok(value) => (
            StatusCode::OK,
            axum::Json(json!({ "ok": true, "data": value })),
        )
            .into_response(),
        Err(f) => failure_response(f),
    }
}

async fn session_info(
    State(demon): State<Arc<Demon>>,
    addr: axum::extract::ConnectInfo<SocketAddr>,
) -> Response {
    axum::Json(demon.info(&addr.0.to_string())).into_response()
}

async fn registry_publication() -> Response {
    axum::Json(publication()).into_response()
}

async fn openapi_doc(addr: axum::extract::ConnectInfo<SocketAddr>) -> Response {
    axum::Json(openapi::document(&addr.0.to_string())).into_response()
}

async fn health(State(demon): State<Arc<Demon>>) -> Response {
    axum::Json(json!({
        "ok": !demon.is_stopping(),
        "home": demon.home().display().to_string(),
        "scope": demon.scope().as_str(),
        "surface_version": SURFACE_VERSION,
    }))
    .into_response()
}

async fn events(
    State(demon): State<Arc<Demon>>,
    Query(query): Query<HashMap<String, String>>,
) -> Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>> {
    let task = query.get("task").cloned();
    let hello = Event::default()
        .event("hello")
        .json_data(demon.info("local"))
        .unwrap_or_else(|_| Event::default().event("hello").data("{}"));
    let seed = stream::once(async move { Ok(hello) });
    let body = stream::unfold(
        (demon.clone(), task, 0usize),
        |(demon, task, tick)| async move {
            // `usize::MAX` is the "the `bye` was already delivered" marker:
            // the stream ENDS here instead of repeating the same stop event
            // on every tick until the socket closes.
            if tick == usize::MAX {
                return None;
            }
            if tick > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(TICK_MS)).await;
            }
            let stopping = demon.is_stopping();
            if stopping {
                // One last event, then the stream closes: the client marks
                // the break instead of showing a stale picture as current.
                let data = json!({
                    "reason": "сервер штатно остановлен",
                    "code": devai_api::codes::NO_SERVER
                });
                let event = Event::default()
                    .event("bye")
                    .json_data(data)
                    .unwrap_or_else(|_| Event::default().event("bye").data("{}"));
                return Some((Ok(event), (demon, task, usize::MAX)));
            }
            let data = demon.snapshot(task.as_deref());
            let event = Event::default()
                .event("snapshot")
                .json_data(data)
                .unwrap_or_else(|_| Event::default().event("snapshot").data("{}"));
            Some((Ok(event), (demon, task, tick + 1)))
        },
    );
    Sse::new(seed.chain(body)).keep_alive(KeepAlive::default())
}

/// CORS: the window's webview and the phone page are different origins from
/// the server, and both must be able to read the API and the stream.
async fn cors(request: Request<Body>, next: axum::middleware::Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("content-type"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    response
}

/// The whole server boundary. `demon` is the state every route shares.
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
// single instance (REQ-SRV-01 AC2, REQ-SRV-02 AC2)
// ---------------------------------------------------------------------------

/// The running server, as the second start finds it.
#[derive(Clone, Debug)]
pub struct Occupied {
    pub info: Option<ServerInfo>,
}

/// The guard the running process holds for its whole life: the flock on
/// `<home>/demon.lock` is what makes a second start impossible, and the
/// discovery record is what makes the first one findable.
pub struct Instance {
    _lock: std::fs::File,
    record: PathBuf,
}

impl Instance {
    /// Take the home. `Ok(Err(Occupied))` means another process already holds
    /// it.
    pub fn acquire(home: &Path) -> std::io::Result<Result<Instance, Occupied>> {
        std::fs::create_dir_all(home)?;
        let lock_path = home.join("demon.lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)?;
        use std::os::unix::io::AsRawFd;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let info = devai_client::discovery(home);
            return Ok(Err(Occupied { info }));
        }
        Ok(Ok(Instance {
            _lock: file,
            record: home.join(DISCOVERY_FILE),
        }))
    }

    /// Publish the address every client reads. Written once, at start.
    pub fn publish(&self, info: &ServerInfo) -> std::io::Result<()> {
        let mut f = std::fs::File::create(&self.record)?;
        f.write_all(serde_json::to_string_pretty(info)?.as_bytes())?;
        f.sync_all()?;
        Ok(())
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        // A graceful stop removes the record: the next client to look finds
        // no server and says so (REQ-SRV-02 AC3) instead of dialling a dead
        // address.
        let _ = std::fs::remove_file(&self.record);
    }
}

// ---------------------------------------------------------------------------
// serve
// ---------------------------------------------------------------------------

/// What the operator asked for on the command line.
pub struct Options {
    pub home: PathBuf,
    pub actor: Option<String>,
    /// `host:port`; the default is loopback:0 (an ephemeral port the operator
    /// reads on the readiness line).
    pub bind: String,
    pub scope: Scope,
}

/// Why the server did not start. Both are facts the operator acts on, never
/// a stack trace.
#[derive(Debug)]
pub enum ServeError {
    AlreadyRunning(Occupied),
    Io(std::io::Error),
    Api(ApiError),
}

impl std::fmt::Display for ServeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ServeError::AlreadyRunning(o) => match &o.info {
                Some(info) => write!(
                    f,
                    "сервер платформы уже работает на http://{} (pid {}, дом {}) — второй на этот дом не поднимается",
                    info.addr, info.pid, info.home
                ),
                None => write!(
                    f,
                    "другой процесс уже держит этот дом — второй сервер не поднимается"
                ),
            },
            ServeError::Io(e) => write!(f, "{e}"),
            ServeError::Api(e) => write!(f, "{e}"),
        }
    }
}

/// Start the server and block until it is stopped (Ctrl-C). The readiness
/// line prints the address and the OpenAPI document the clients need.
pub fn serve(opts: Options) -> Result<(), ServeError> {
    let actor = opts
        .actor
        .clone()
        .unwrap_or_else(|| std::env::var("USER").unwrap_or_else(|_| "operator".to_string()));
    let instance = match Instance::acquire(&opts.home).map_err(ServeError::Io)? {
        Ok(i) => i,
        Err(occupied) => return Err(ServeError::AlreadyRunning(occupied)),
    };
    let demon = Arc::new(Demon::open(&opts.home, &actor, opts.scope).map_err(ServeError::Api)?);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(ServeError::Io)?;
    runtime.block_on(async move {
        let listener = tokio::net::TcpListener::bind(&opts.bind)
            .await
            .map_err(ServeError::Io)?;
        let addr = listener.local_addr().map_err(ServeError::Io)?;
        let info = demon.info(&addr.to_string());
        instance.publish(&info).map_err(ServeError::Io)?;
        println!(
            "devai demon: слушаю http://{addr} (дом: {}, автор записей: {}, область: {})",
            opts.home.display(),
            actor,
            opts.scope.as_str()
        );
        println!("devai demon: спецификация — http://{addr}/v1/openapi.json");
        println!("devai demon: остановка — Ctrl-C");

        let stop = {
            let demon = demon.clone();
            async move {
                let _ = tokio::signal::ctrl_c().await;
                demon.begin_stop();
                println!("devai demon: останавливаюсь — подписчики получают `bye`");
                // One tick lets every live subscription deliver its last
                // event before the connections close.
                tokio::time::sleep(std::time::Duration::from_millis(TICK_MS + 200)).await;
            }
        };
        let served = axum::serve(
            listener,
            router(demon).into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(stop)
        .await;
        drop(instance);
        served.map_err(ServeError::Io)
    })
}
