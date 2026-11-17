//! The platform SERVER as one value: it owns the home, the homes registry, the
//! published operation table and the single write path (REQ-SRV-01).
//!
//! Everything a client may ask for passes through [`Demon::call`]: the class
//! that decides whether a write is allowed is read from the published row, the
//! author is this server's own identity (or an attribution the caller declared,
//! applied for the span of ONE call), and the answer is the row's own typed
//! response model serialized to JSON. No transport decides anything — HTTP and
//! the local IPC door are thin adapters over this one method.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use devai_api::discovery::ServerInfo;
use devai_api::surface::{Call, Row, rows as published_rows};
use devai_api::{Api, ApiError, ApiResult, Homes, OpClass, SURFACE_VERSION, SessionKind};
use serde_json::Value;

use crate::dispatch::{self, Failure};
use crate::events::StreamSnapshot;
use crate::instance::Instance;
use crate::stream::{Stream, bump};
use crate::watch::HomeWatch;

/// What the server permits. Read scope serves the observation plane only; a
/// write-class call is refused HERE, by the server, with one code every client
/// reads the same way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Read,
    Write,
}

impl Scope {
    /// Closed vocabulary: an unrecognised scope is refused by the caller of
    /// this parser (the console), never silently read as the wider one.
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

/// WHO a call says it acts as. Declared by the caller, decided by the server:
/// the session kind keeps the human-only acts exactly as strict through the
/// boundary as they are in process, and the actor is ATTRIBUTION (`--actor`,
/// `<operator> · телефон`), never a permission.
#[derive(Clone, Copy, Debug)]
pub struct Caller<'a> {
    pub session: SessionKind,
    pub actor: Option<&'a str>,
}

impl Caller<'_> {
    /// The operator's own process, no explicit attribution.
    pub const HUMAN: Caller<'static> = Caller {
        session: SessionKind::Human,
        actor: None,
    };
}

pub struct Demon {
    /// The home this server SERVES right now. `home.activate` moves it, so it
    /// is read under its own lock instead of being a launch-time constant.
    home: Mutex<PathBuf>,
    /// The local IPC door this process bound. It belongs to the PROCESS, not to
    /// the home: a home switch never leaves the record naming a dead socket.
    socket: PathBuf,
    actor: String,
    scope: Scope,
    /// The published table, built ONCE: name, class, models, handler. Dispatch
    /// is a lookup here, so a published operation is routed by construction.
    rows: Vec<Row>,
    /// The address this process bound, once it bound one. Session facts and the
    /// OpenAPI `servers[]` entry answer from HERE — a caller's own address is
    /// never published as the server's (corr/spec-fidelity).
    bound: Mutex<Option<String>>,
    /// The ONE write handle of the whole milestone.
    inner: Mutex<Inner>,
    /// The STREAM's own handle: a read-only connection, so a slow read of the
    /// working tree (git) on a change cannot hold the write path that an
    /// interactive call is waiting for (pf/parallelism). Reads never write,
    /// so this is not a second writer.
    reader: Mutex<Api>,
    /// The single-instance guard of the home being served (REQ-SRV-01 AC2).
    /// Swapped, not duplicated, by `home.activate`.
    instance: Mutex<Option<Instance>>,
    /// What the subscription stream shows and who listens to it: the revision
    /// counter, the shared snapshot of that revision, the live subscriber
    /// count (REQ-SRV-06).
    stream: Stream,
    /// The home watcher, once the serving phase started it. Held here so it
    /// lives exactly as long as the server it feeds.
    watch: Mutex<Option<HomeWatch>>,
    stopping: AtomicBool,
    /// Runs the server found provably dead and closed at start (ratified OQ2).
    orphans_closed: usize,
    started_at_ms: i64,
}

struct Inner {
    api: Api,
    homes: Homes,
}

impl Demon {
    /// Open the home and take ownership of it. This is the server's own door:
    /// the ONE place a store handle exists in the whole milestone.
    pub fn open(home: &Path, actor: &str, scope: Scope) -> ApiResult<Demon> {
        let api = Api::open_session(home, actor, SessionKind::Human)?;
        // The stream's reader is a SEPARATE, read-only handle: the write path
        // stays free while a change is being rendered (pf/parallelism).
        let reader = Api::open_observed(home, actor)?;
        let homes = Homes::load(home)?;
        // Ratified OQ2: a run left RUNNING by a crash or a reboot is closed as
        // interrupted WITH its reason, and nothing is restarted. Only provably
        // dead owners are touched; an unprovable row stays for a human.
        let orphans_closed = api.reclaim_dead_runs()?.len();
        Ok(Demon {
            home: Mutex::new(home.to_path_buf()),
            socket: devai_api::discovery::socket_path(home),
            actor: actor.to_string(),
            scope,
            rows: published_rows(),
            bound: Mutex::new(None),
            inner: Mutex::new(Inner { api, homes }),
            reader: Mutex::new(reader),
            instance: Mutex::new(None),
            stream: Stream::new(),
            watch: Mutex::new(None),
            stopping: AtomicBool::new(false),
            orphans_closed,
            started_at_ms: chrono::Utc::now().timestamp_millis(),
        })
    }

    /// Take the single-instance guard this server will hold for the home it
    /// serves. Called by the serving phase after the home opened; `home.activate`
    /// swaps it for the new home's guard in the same act.
    pub fn hold(&self, instance: Instance) {
        *self.instance.lock().unwrap_or_else(|p| p.into_inner()) = Some(instance);
    }

    /// The home being served NOW (a home switch changes what this answers).
    pub fn home(&self) -> PathBuf {
        self.home.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// The local door this process bound — its own fact, not derived from the
    /// home it happens to serve at the moment.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Let the home go on a graceful stop: the discovery record of the served
    /// home disappears, so a client that looks afterwards finds no server.
    pub fn release_ownership(&self) {
        self.instance
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
    }

    /// Write the discovery record of the home served NOW — at start and after
    /// a `home.activate`. A server that holds no guard (a test demon that never
    /// took one) writes nothing, which is honest: it has not claimed a home.
    pub fn publish_record(&self) -> std::io::Result<()> {
        if let Some(guard) = self
            .instance
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            guard.publish(&self.info())?;
        }
        Ok(())
    }

    pub fn actor(&self) -> &str {
        &self.actor
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }

    /// The published table this server dispatches — the registry and the
    /// OpenAPI document are rendered from the SAME rows.
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The live state subscribers wait on.
    pub fn stream(&self) -> &Stream {
        &self.stream
    }

    /// Start hearing the home: every committed store write — this process's own
    /// or a detached runner's — bumps the stream revision. Called by the serving
    /// phase, once, before the readiness line: a subscriber that arrives first
    /// must never miss the first change.
    pub fn watch_home(&self) -> std::io::Result<()> {
        let watch = HomeWatch::start(&self.home(), self.stream.changes())?;
        *self.watch.lock().unwrap_or_else(|p| p.into_inner()) = Some(watch);
        Ok(())
    }

    /// How many provably-dead runs this start closed (printed on readiness: a
    /// fact the operator reads instead of discovering a corpse holding the
    /// single-writer slot).
    pub fn orphans_closed(&self) -> usize {
        self.orphans_closed
    }

    /// Record the HTTP address this process actually bound.
    pub fn bind_addr(&self, addr: &str) {
        *self.bound.lock().unwrap_or_else(|p| p.into_inner()) = Some(addr.to_string());
    }

    /// The address this server answers on. Before the bind it is the address
    /// the operator asked for, never a caller's.
    fn addr(&self) -> String {
        self.bound
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .unwrap_or_else(|| "127.0.0.1:0".to_string())
    }

    /// The session facts a client learns on connect (and on `hello`).
    pub fn info(&self) -> ServerInfo {
        ServerInfo {
            addr: self.addr(),
            socket: self.socket.display().to_string(),
            pid: std::process::id(),
            home: self.home().display().to_string(),
            actor: self.actor.clone(),
            scope: self.scope.as_str().to_string(),
            surface_version: SURFACE_VERSION.to_string(),
            started_at_ms: self.started_at_ms,
        }
    }

    /// The one dispatch door. Two decisions, both small and both named:
    /// authorise (published? may this server run this class?) and run.
    pub fn call(&self, name: &str, args: &Value, caller: Caller<'_>) -> Result<Value, Failure> {
        self.authorise(name)?;
        self.run(name, args, caller)
    }

    /// Is the operation published at all, and does this server's scope allow
    /// its class? Nothing here looks at the caller's own claims.
    fn authorise(&self, name: &str) -> Result<OpClass, Failure> {
        let class = dispatch::class_of(&self.rows, name).ok_or_else(|| Failure::Unknown {
            name: name.to_string(),
        })?;
        if class != OpClass::Read && self.scope == Scope::Read {
            return Err(Failure::ReadOnly {
                class: class.token(),
            });
        }
        Ok(class)
    }

    fn run(&self, name: &str, args: &Value, caller: Caller<'_>) -> Result<Value, Failure> {
        // `home.activate` is the ONE call that moves OWNERSHIP, so the new
        // home's guard is taken BEFORE the registry is flipped: a home another
        // server already serves is refused while the old home is still whole
        // (REQ-SRV-01 AC2). The row then performs the API-plane act and
        // [`Demon::adopt`] finishes the server-side move.
        let target = match name {
            "home.activate" => Some(activation_target(args)?),
            _ => None,
        };
        let guard = match target.as_deref() {
            Some(path) if Path::new(path) != self.home().as_path() => {
                Some(self.take_instance(Path::new(path))?)
            }
            _ => None,
        };
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Inner { api, homes } = &mut *inner;
        let who = caller
            .actor
            .filter(|a| !a.is_empty())
            .unwrap_or(self.actor.as_str());
        // Attribution and provenance are per CALL, not per handle: the server
        // keeps ONE store connection and only states who this call acts for
        // (pf/io-churn). A call that declares nothing keeps the server's own
        // identity, so the ordinary path costs no attribution work at all.
        let answer = if who == self.actor && caller.session == SessionKind::Human {
            dispatch::call(
                &self.rows,
                &mut Call {
                    api,
                    homes,
                    actor: who,
                },
                name,
                args,
            )
        } else {
            api.as_caller(who, caller.session, |api| {
                dispatch::call(
                    &self.rows,
                    &mut Call {
                        api,
                        homes,
                        actor: who,
                    },
                    name,
                    args,
                )
            })
        };
        let Some(path) = target else {
            return answer;
        };
        let value = answer?;
        self.adopt(Path::new(&path), guard, api)?;
        Ok(value)
    }

    /// Take the guard of the home about to be served. A home already held by
    /// another process is a REFUSAL with the same wording a second start gets —
    /// the operator reads the running server's address, never a silent second.
    fn take_instance(&self, home: &Path) -> Result<Instance, Failure> {
        match Instance::acquire(home) {
            Ok(Ok(instance)) => Ok(instance),
            Ok(Err(occupied)) => Err(Failure::Api(ApiError::from_server(
                devai_api::codes::SERVER_ALREADY_RUNNING,
                crate::instance::occupied_message(&occupied),
            ))),
            Err(e) => Err(Failure::Api(ApiError::from(e))),
        }
    }

    /// Finish the server-side half of `home.activate`: the store handle (a
    /// WRITE handle — the API-plane activation opened the target for
    /// observation only, and a server that cannot write its own home is not
    /// its owner), the streaming reader, the watcher, the owned home and the
    /// discovery record all move to the target in one act. The local socket
    /// stays where this process bound it: it is the process's door, and the
    /// record of the new home names it truthfully.
    fn adopt(&self, target: &Path, guard: Option<Instance>, api: &mut Api) -> ApiResult<()> {
        // The observation open is the RANK GATE (REQ-HOME-09): a home of
        // another schema rank is refused with its version note instead of being
        // migrated by an activation. It is also the stream's read plane.
        let reader = Api::open_observed(target, &self.actor)?;
        // ...and THIS is the one writer of the home the server serves.
        let reopened = Api::open_session(target, &self.actor, SessionKind::Human)?;
        // The watcher follows the home BEFORE anything is swapped, so the
        // first change of the new home is never missed.
        let watch = HomeWatch::start(target, self.stream.changes()).map_err(ApiError::from)?;
        *self.watch.lock().unwrap_or_else(|p| p.into_inner()) = Some(watch);
        *self.home.lock().unwrap_or_else(|p| p.into_inner()) = target.to_path_buf();
        *self.reader.lock().unwrap_or_else(|p| p.into_inner()) = reader;
        *api = reopened;
        let previous = match guard {
            Some(guard) => self
                .instance
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .replace(guard),
            None => None,
        };
        // The old home's record goes; its SOCKET stays — this process still
        // answers there for the home it now serves.
        drop(previous);
        self.publish_record().map_err(ApiError::from)?;
        // A new home is a new picture: every subscriber re-reads instead of
        // keeping the previous home's snapshot as current (REQ-SRV-06 AC3).
        bump(&self.stream.changes());
        Ok(())
    }

    /// The snapshot for one REVISION of the home: read once from the store and
    /// shared with every subscriber that is about the same task, so an idle
    /// server does no reads and a busy one reads once per change (REQ-SRV-06).
    pub async fn shared_snapshot(
        &self,
        revision: u64,
        task: Option<String>,
    ) -> Arc<StreamSnapshot> {
        self.stream
            .snapshot(revision, &task, || self.snapshot(task.as_deref()))
            .await
    }

    /// One streaming snapshot: the task's progress when a task is named, the
    /// cross-task executions always. A read that FAILED is reported as a
    /// failure with its reason — never as "there is nothing" (rl/error-handling):
    /// a client that sees `error` marks the break instead of drawing a stale
    /// picture as current.
    fn snapshot(&self, task: Option<&str>) -> StreamSnapshot {
        let reader = self.reader.lock().unwrap_or_else(|p| p.into_inner());
        let api = &*reader;
        let mut snapshot = StreamSnapshot {
            at: chrono::Utc::now().timestamp_millis(),
            task: task.map(str::to_string),
            progress: None,
            workspace: None,
            active: None,
            error: None,
        };
        match api.task_active() {
            Ok(active) => snapshot.active = Some(active),
            Err(e) => snapshot.error = Some(e.into_stream_error("active")),
        }
        if let Some(t) = task {
            match api.task_progress(t) {
                Ok(progress) => snapshot.progress = Some(progress),
                Err(e) => {
                    if snapshot.error.is_none() {
                        snapshot.error = Some(e.into_stream_error("progress"));
                    }
                }
            }
            // The working tree is part of the live picture (REQ-SRV-06 AC5):
            // the card draws it from the SAME snapshot as the progress, so a
            // client never asks git on a timer of its own.
            match api.workspace_live(t) {
                Ok(workspace) => snapshot.workspace = Some(workspace),
                Err(e) => {
                    if snapshot.error.is_none() {
                        snapshot.error = Some(e.into_stream_error("workspace"));
                    }
                }
            }
        }
        snapshot
    }

    pub fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    /// The STOP duty of the process that owns the runs (REQ-SRV-07 AC4): a
    /// planned stop aborts the runs this home still has live, with the reason
    /// recorded, and their owner processes get the platform's own SIGTERM — a
    /// run never outlives the server silently. Nothing unprovable is touched:
    /// a row whose owner cannot be proven alive on this host stays for a human.
    pub fn abort_live_runs(&self, why: &str) -> ApiResult<usize> {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.api.stop_live_runs(why)
    }

    /// Announce the graceful stop. The wake comes BEFORE the streams read the
    /// flag: every subscription waiting on a change is woken by the revision
    /// bump, finds `stopping` set, delivers ONE `bye` with the reason and then
    /// closes, so a client marks the break instead of keeping the last picture
    /// as current (REQ-SRV-02 AC3).
    pub fn begin_stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        bump(&self.stream.changes());
    }
}

/// The `path` a `home.activate` call names, read BEFORE dispatch so the server
/// can take the target's guard first. The declared request model still does the
/// full validation (the row refuses an undeclared key or a missing path); this
/// reads only the one fact the server needs early, and says so if it is absent.
fn activation_target(args: &Value) -> Result<String, Failure> {
    args.get("path")
        .and_then(Value::as_str)
        .filter(|p| !p.trim().is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            Failure::Api(ApiError::from_server(
                "invalid_input",
                "вход `home.activate` требует `path` — дом, который сервер будет обслуживать",
            ))
        })
}

/// A failed stream read as the wire's own shape.
trait IntoStreamError {
    fn into_stream_error(self, part: &str) -> crate::events::StreamError;
}

impl IntoStreamError for ApiError {
    fn into_stream_error(self, part: &str) -> crate::events::StreamError {
        crate::events::StreamError {
            part: part.to_string(),
            code: self.code().0.to_string(),
            message: self.to_string(),
        }
    }
}
