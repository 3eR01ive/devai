//! The single-instance guard of a home (REQ-SRV-01 AC2, REQ-SRV-02 AC2).
//!
//! One process owns a home: the flock on `<home>/demon.lock` is what makes a
//! second start impossible, and the discovery record written beside it is what
//! makes the first one findable. A record left behind by a crashed server is
//! NOT trusted — the lock decides, and the record only says WHERE the holder
//! is when the lock is taken.

use std::io::Write;
use std::path::{Path, PathBuf};

use devai_api::discovery::{self, ServerInfo};

/// The running server, as the second start finds it.
#[derive(Clone, Debug)]
pub struct Occupied {
    pub info: Option<ServerInfo>,
}

/// The guard the running process holds for its whole life.
pub struct Instance {
    _lock: std::fs::File,
    record: PathBuf,
    home: PathBuf,
}

impl Instance {
    /// Take the home. `Ok(Err(Occupied))` means another process already holds
    /// it — a fact the operator reads, never a silent second server.
    pub fn acquire(home: &Path) -> std::io::Result<Result<Instance, Occupied>> {
        std::fs::create_dir_all(home)?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(home.join("demon.lock"))?;
        use std::os::unix::io::AsRawFd;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            // The holder published its address; a stale record is possible, so
            // the caller reports «someone holds this home» even without it.
            let info = match discovery::discover(home) {
                discovery::Discovery::Found(info) => Some(*info),
                _ => None,
            };
            return Ok(Err(Occupied { info }));
        }
        Ok(Ok(Instance {
            _lock: file,
            record: discovery::record_path(home),
            home: home.to_path_buf(),
        }))
    }

    /// Publish the facts every client reads. Written once, at start, and synced
    /// before the readiness line is printed — a client that sees the record
    /// can connect immediately.
    pub fn publish(&self, info: &ServerInfo) -> std::io::Result<()> {
        let mut file = std::fs::File::create(&self.record)?;
        file.write_all(serde_json::to_string_pretty(info)?.as_bytes())?;
        file.sync_all()
    }

    /// The home this guard holds.
    pub fn home(&self) -> &Path {
        &self.home
    }
}

/// The ONE sentence about a home another process holds (mt/dry): the second
/// start and a `home.activate` aimed at a served home read the same words.
pub fn occupied_message(occupied: &Occupied) -> String {
    match &occupied.info {
        Some(info) => format!(
            "сервер платформы уже работает на http://{} (pid {}, дом {}) — второй на этот дом не \
             поднимается",
            info.addr, info.pid, info.home
        ),
        None => "другой процесс уже держит этот дом — второй сервер не поднимается".to_string(),
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        // A graceful stop removes the record: the next client to look finds no
        // server and says so (REQ-SRV-02 AC3) instead of dialling a dead
        // address. The SOCKET is the process's own door, not the home's: it is
        // removed by the stop (`ipc::unbind`) and NEVER by a home that is only
        // being given up — a `home.activate` moves the home while this process
        // keeps answering on the door it bound.
        let _ = std::fs::remove_file(&self.record);
    }
}
