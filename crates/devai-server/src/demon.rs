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
    home: PathBuf,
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
        let homes = Homes::load(home)?;
        // Ratified OQ2: a run left RUNNING by a crash or a reboot is closed as
        // interrupted WITH its reason, and nothing is restarted. Only provably
        // dead owners are touched; an unprovable row stays for a human.
        let orphans_closed = api.reclaim_dead_runs()?.len();
        Ok(Demon {
            home: home.to_path_buf(),
            actor: actor.to_string(),
            scope,
            rows: published_rows(),
            bound: Mutex::new(None),
            inner: Mutex::new(Inner { api, homes }),
            stream: Stream::new(),
            watch: Mutex::new(None),
            stopping: AtomicBool::new(false),
            orphans_closed,
            started_at_ms: chrono::Utc::now().timestamp_millis(),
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
        let watch = HomeWatch::start(&self.home, self.stream.changes())?;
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
            socket: devai_api::discovery::socket_path(&self.home)
                .display()
                .to_string(),
            pid: std::process::id(),
            home: self.home.display().to_string(),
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
        if who == self.actor && caller.session == SessionKind::Human {
            return dispatch::call(
                &self.rows,
                &mut Call {
                    api,
                    homes,
                    actor: who,
                },
                name,
                args,
            );
        }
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
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Inner { api, .. } = &mut *inner;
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
