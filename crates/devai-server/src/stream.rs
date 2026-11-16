//! The server's live state as a SUBSCRIPTION (REQ-SRV-06).
//!
//! A subscriber hears about a change; it is never asked to re-ask. The server
//! keeps one revision counter ([`Stream`]), bumped by the home watcher when the
//! store changes and by the graceful stop; a subscriber waits on the counter
//! (no timer) and, when it moves, receives a snapshot. The snapshot of a
//! revision is computed ONCE and handed to every subscriber that is about the
//! same task, so a hundred connected clients cost the store one read per
//! change, not one read each.
//!
//! Two facts keep this honest:
//! * the first snapshot follows `hello` immediately — an idle home still shows
//!   its state (the requirement "no polling" is about not asking again, not
//!   about withholding the picture until something happens);
//! * a failed read is a snapshot with `error`, never a silent "nothing".

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{Mutex as AsyncMutex, watch};

use crate::demon::Demon;
use crate::events::{Bye, StreamEvent, StreamSnapshot};

/// The stream's own state: what changed, what a revision looked like, and who
/// is listening.
pub struct Stream {
    /// Bumped by whoever changed what the stream shows. Arc because the home
    /// watcher thread owns the sender it must fire from.
    revision: Arc<watch::Sender<u64>>,
    /// Subscribers alive RIGHT NOW. The count is atomic because two clients
    /// (the window and the phone) join and leave from different tasks: a
    /// read-modify-write pair on a `watch` value let both read `0` and publish
    /// `1`, and the graceful stop then thought one subscriber was the whole
    /// audience. The channel beside it carries the same number to the waiter.
    live: AtomicUsize,
    live_changed: watch::Sender<usize>,
    /// The snapshot of the current revision, per task; cleared when the
    /// revision moves on.
    shared: Mutex<Shared>,
    /// One reader at a time: the subscriber that wakes first computes the
    /// snapshot, the ones that wake with it reuse that work.
    computing: AsyncMutex<()>,
    /// How many snapshots were computed from the store (diagnostics, and the
    /// proof that two subscribers share one read).
    computed: AtomicU64,
}

struct Shared {
    revision: u64,
    by_task: HashMap<Option<String>, Arc<StreamSnapshot>>,
}

impl Stream {
    pub fn new() -> Stream {
        let (live_changed, _) = watch::channel(0usize);
        Stream {
            revision: Arc::new(watch::channel(0u64).0),
            live: AtomicUsize::new(0),
            live_changed,
            shared: Mutex::new(Shared {
                revision: 0,
                by_task: HashMap::new(),
            }),
            computing: AsyncMutex::new(()),
            computed: AtomicU64::new(0),
        }
    }

    /// The sender the home watcher fires, and the one the stop announcement
    /// uses.
    pub fn changes(&self) -> Arc<watch::Sender<u64>> {
        Arc::clone(&self.revision)
    }

    /// A receiver that hears every following change (the current value counts
    /// as already seen: a subscriber is created for a caller that will read
    /// the state itself first).
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.revision.subscribe()
    }

    /// The snapshot for `revision`, computed from the home at most once for
    /// every subscriber about the same task.
    pub async fn snapshot(
        &self,
        revision: u64,
        task: &Option<String>,
        read: impl FnOnce() -> StreamSnapshot,
    ) -> Arc<StreamSnapshot> {
        if let Some(hit) = self.hit(revision, task) {
            return hit;
        }
        let _one_reader = self.computing.lock().await;
        // A subscriber that waited for the reader to finish reuses its work:
        // the same revision is read once, however many subscribers woke.
        if let Some(hit) = self.hit(revision, task) {
            return hit;
        }
        let fresh = Arc::new(read());
        self.computed.fetch_add(1, Ordering::Relaxed);
        self.remember(revision, task, &fresh);
        fresh
    }

    fn hit(&self, revision: u64, task: &Option<String>) -> Option<Arc<StreamSnapshot>> {
        let shared = self.shared.lock().unwrap_or_else(|p| p.into_inner());
        if shared.revision != revision {
            return None;
        }
        shared.by_task.get(task).cloned()
    }

    fn remember(&self, revision: u64, task: &Option<String>, snapshot: &Arc<StreamSnapshot>) {
        let mut shared = self.shared.lock().unwrap_or_else(|p| p.into_inner());
        // A slower reader may finish for an OLDER revision than the cache
        // holds: its subscriber gets the answer, the cache keeps the newer one.
        if revision < shared.revision {
            return;
        }
        if revision > shared.revision {
            shared.revision = revision;
            shared.by_task.clear();
        }
        shared.by_task.insert(task.clone(), Arc::clone(snapshot));
    }

    /// How many snapshots this server computed from the store.
    pub fn computed(&self) -> u64 {
        self.computed.load(Ordering::Relaxed)
    }

    fn join(&self) {
        let count = self.live.fetch_add(1, Ordering::SeqCst) + 1;
        self.live_changed.send_replace(count);
    }

    fn leave(&self) {
        let count = self.live.fetch_sub(1, Ordering::SeqCst).saturating_sub(1);
        self.live_changed.send_replace(count);
    }

    /// How many subscriptions are open right now (tests: the counter is the
    /// fact the graceful stop trusts).
    pub fn live(&self) -> usize {
        self.live.load(Ordering::SeqCst)
    }

    /// Wait (up to `grace`) for every subscriber to release its stream. Used
    /// by the graceful stop: each live subscription delivers its `bye` and
    /// closes, and the wait ends when the last one has — an event, not a
    /// guessed sleep.
    pub async fn wait_until_idle(&self, grace: Duration) {
        let mut live = self.live_changed.subscribe();
        if self.live.load(Ordering::SeqCst) == 0 {
            return;
        }
        let idle = live.wait_for(|count| *count == 0);
        let _ = tokio::time::timeout(grace, idle).await;
    }
}

impl Default for Stream {
    fn default() -> Self {
        Stream::new()
    }
}

/// One open subscription: `hello`, then a snapshot on every change, then `bye`.
pub struct Subscription {
    demon: Arc<Demon>,
    /// The task the caller asked about (`None` — the cross-task picture).
    task: Option<String>,
    revision: watch::Receiver<u64>,
    /// The revision already delivered. `None` before the first snapshot, so
    /// the opening snapshot never waits for a change.
    delivered: Option<u64>,
    greeted: bool,
    said_bye: bool,
}

impl Subscription {
    /// Open the subscription. The subscriber counts as live from here until it
    /// is dropped, so a graceful stop knows whom to wait for.
    pub fn open(demon: Arc<Demon>, task: Option<String>) -> Subscription {
        let revision = demon.stream().subscribe();
        demon.stream().join();
        Subscription {
            demon,
            task,
            revision,
            delivered: None,
            greeted: false,
            said_bye: false,
        }
    }

    /// The next event of the subscription, waiting for the server to say
    /// something happened. `None` means the stream is over.
    pub async fn next(&mut self) -> Option<StreamEvent> {
        if !self.greeted {
            self.greeted = true;
            return Some(self.emit(StreamEvent::Hello(self.demon.info())));
        }
        loop {
            if self.demon.is_stopping() {
                if self.said_bye {
                    return None;
                }
                return Some(self.emit(StreamEvent::Bye(Bye {
                    code: devai_api::codes::NO_SERVER.to_string(),
                    reason: "сервер штатно остановлен".to_string(),
                })));
            }
            let revision = *self.revision.borrow_and_update();
            if self.delivered != Some(revision) {
                let snapshot = self
                    .demon
                    .shared_snapshot(revision, self.task.clone())
                    .await;
                self.delivered = Some(revision);
                return Some(self.emit(StreamEvent::Snapshot((*snapshot).clone())));
            }
            // Nothing new: hang on the revision until the server fires it.
            if self.revision.changed().await.is_err() {
                return None;
            }
        }
    }

    /// Hand the event out, ending the stream after a `bye` — including the
    /// `bye` the encoder substitutes when a payload cannot be serialized, so a
    /// client never keeps reading after the break it was told about.
    fn emit(&mut self, event: StreamEvent) -> StreamEvent {
        if event.to_wire().event == crate::events::BYE {
            self.said_bye = true;
        }
        event
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.demon.stream().leave();
    }
}

/// Fire the revision counter: everything waiting on it wakes, everything that
/// never asked costs nothing.
pub fn bump(revision: &watch::Sender<u64>) {
    let next = *revision.borrow() + 1;
    revision.send_replace(next);
}
