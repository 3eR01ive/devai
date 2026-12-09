//! Where the server HEARS that its home changed, instead of asking on a timer.
//!
//! The stream's source of truth is the store (`<home>/devai.db` and its WAL
//! sidecars): every fact a subscriber can see — a run starting, a stage
//! passing, a task accepted — is a committed write there. Writes also happen
//! in processes the server spawned (a detached runner owns its run), so the
//! server cannot learn about them from its own dispatch door alone. The kernel
//! is the one witness both paths share, so the watcher waits in `poll(2)` on
//! an inotify watch of the home and turns a burst of store writes into ONE
//! revision bump: no timer, no polling loop, no CPU spent while nothing
//! happens.
//!
//! Only store files count. The home also holds the discovery record, the
//! instance lock, the IPC socket and blob files; a write to any of those does
//! not change what the stream shows, and waking every subscriber for it would
//! turn bookkeeping into traffic.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::RawFd;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use tokio::sync::watch;

use crate::stream::bump;

/// The guard of the running watcher. Dropping it wakes the thread out of
/// `poll(2)` (through an eventfd) and joins it, so no thread outlives the
/// server it belongs to.
pub struct HomeWatch {
    wake: RawFd,
    stopped: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl HomeWatch {
    /// Watch the store of `home` and bump `revision` on every committed write.
    ///
    /// `Err` is a fact the caller reports, not a thing to paper over: a server
    /// whose stream cannot hear the store would show a still picture as live.
    pub fn start(home: &Path, revision: Arc<watch::Sender<u64>>) -> std::io::Result<HomeWatch> {
        let notify = Notify::open(home)?;
        let wake = Wake::open()?;
        let stopped = Arc::new(AtomicBool::new(false));
        let thread = {
            let stopped = Arc::clone(&stopped);
            let wake_fd = wake.fd;
            match std::thread::Builder::new()
                .name("devai-home-watch".into())
                .spawn(move || watch_loop(&notify, wake_fd, &revision, &stopped))
            {
                Ok(thread) => thread,
                Err(error) => {
                    unsafe {
                        libc::close(wake.fd);
                    }
                    return Err(error);
                }
            }
        };
        Ok(HomeWatch {
            // The wake fd is owned by the thread's read side; the writer keeps
            // a copy for the guard to fire once, so it is not closed here.
            wake: wake.fd,
            stopped,
            thread: Some(thread),
        })
    }
}

impl Drop for HomeWatch {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        Wake::fire(self.wake);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        unsafe {
            libc::close(self.wake);
        }
    }
}

/// The inotify watch itself: the fd plus the watch descriptor it registered.
struct Notify {
    fd: RawFd,
}

impl Notify {
    fn open(home: &Path) -> std::io::Result<Notify> {
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let path = CString::new(home.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "путь дома содержит нулевой байт",
            )
        })?;
        // A file inside the directory changes its CONTENT: `IN_MODIFY` and
        // `IN_CLOSE_WRITE` cover an appended WAL and a checkpointed database;
        // create/move cover a database re-created under the watch.
        let mask = libc::IN_MODIFY | libc::IN_CLOSE_WRITE | libc::IN_CREATE | libc::IN_MOVED_TO;
        let watch = unsafe { libc::inotify_add_watch(fd, path.as_ptr(), mask) };
        if watch < 0 {
            let error = std::io::Error::last_os_error();
            unsafe {
                libc::close(fd);
            }
            return Err(error);
        }
        Ok(Notify { fd })
    }
}

impl Drop for Notify {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.fd);
        }
    }
}

/// The eventfd the guard fires to stop the thread: closing the inotify fd from
/// another thread would not reliably interrupt a blocked read, a fired eventfd
/// always wakes `poll(2)`.
struct Wake {
    fd: RawFd,
}

impl Wake {
    fn open() -> std::io::Result<Wake> {
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Wake { fd })
    }

    fn fire(fd: RawFd) {
        let one: u64 = 1;
        unsafe {
            libc::write(fd, (&one as *const u64).cast(), 8);
        }
    }
}

/// How many bytes of queued inotify events one `read(2)` drains at a time.
/// One page is enough for a store burst (a transaction touches the database and
/// its WAL), and a larger batch is read by the next turn of the loop.
const EVENT_BUFFER: usize = 4096;

/// What one wait in the kernel produced.
enum Polled {
    /// A store file changed: the revision moves.
    StoreChanged,
    /// Something happened in the home that the stream does not show.
    Other,
    /// The guard fired (or the descriptor failed): the thread ends.
    Stop,
}

/// The watching thread: wait in the kernel for either a store write or the
/// guard's stop signal, and never spin between them.
fn watch_loop(
    notify: &Notify,
    wake: RawFd,
    revision: &Arc<watch::Sender<u64>>,
    stopped: &AtomicBool,
) {
    let mut fds = [
        libc::pollfd {
            fd: notify.fd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: wake,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let mut buffer = [0u8; EVENT_BUFFER];
    while !stopped.load(Ordering::SeqCst) {
        match wait_once(&mut fds, notify.fd, &mut buffer) {
            Polled::StoreChanged => bump(revision),
            Polled::Other => {}
            Polled::Stop => return,
        }
    }
}

/// One blocking wait plus one drain. Reports `Stop` for the guard's signal and
/// for a descriptor that cannot be read any more (a watcher that cannot hear
/// the store must not pretend to).
fn wait_once(fds: &mut [libc::pollfd; 2], notify: RawFd, buffer: &mut [u8]) -> Polled {
    let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
    if ready < 0 {
        if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            return Polled::Other;
        }
        return Polled::Stop;
    }
    if fds[1].revents != 0 {
        return Polled::Stop;
    }
    if fds[0].revents & libc::POLLIN == 0 {
        return Polled::Other;
    }
    // One read drains the events the kernel queued so far: a transaction
    // that touched the database and its WAL is ONE change, not several.
    let read = unsafe { libc::read(notify, buffer.as_mut_ptr().cast(), buffer.len()) };
    if read <= 0 {
        return Polled::Stop;
    }
    if store_changed(&buffer[..read as usize]) {
        Polled::StoreChanged
    } else {
        Polled::Other
    }
}

/// Does this batch of inotify events contain a write to a store file?
///
/// Names are what inotify appends to each `inotify_event`; an event without a
/// name means the watched directory itself, which only happens on queue
/// overflow — the honest answer there is "something changed".
///
/// The buffer is raw bytes from `read(2)`, so every field is read unaligned.
fn store_changed(events: &[u8]) -> bool {
    const HEADER: usize = std::mem::size_of::<libc::inotify_event>();
    let store = devai_api::DB_FILE_NAME.as_bytes();
    let mut offset = 0usize;
    while events.len() >= offset + HEADER {
        // SAFETY: at least HEADER bytes remain, and `read_unaligned` accepts
        // any address a byte buffer can hold.
        let event = unsafe {
            std::ptr::read_unaligned(events[offset..].as_ptr().cast::<libc::inotify_event>())
        };
        let name_end = offset + HEADER + event.len as usize;
        if name_end > events.len() {
            return true;
        }
        let name = &events[offset + HEADER..name_end];
        // `devai.db`, `devai.db-wal`, `devai.db-shm` — the database and both
        // WAL sidecars, and nothing else in the home.
        if name.starts_with(store) {
            return true;
        }
        offset = name_end;
    }
    false
}
