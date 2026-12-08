//! Test harness for the server-split CLI (REQ-SRV-02): the console is a thin
//! client, so a test that drives the real `devai` binary needs a real server.
//!
//! The TEST is the human here — it asks for the server explicitly, exactly
//! like the operator does (`devai demon`), and the server is killed with the
//! test process (PDEATHSIG), so no stray platform process outlives a run.
#![allow(dead_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

fn servers() -> &'static Mutex<HashMap<PathBuf, u32>> {
    static SERVERS: OnceLock<Mutex<HashMap<PathBuf, u32>>> = OnceLock::new();
    SERVERS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Start `devai demon` for this home once per test process, when the home has
/// a store to serve. A home without `devai.db` is not initialised yet — the
/// bootstrap pair (`devai init`) runs before any server can exist, so there is
/// nothing to start and the call is a no-op.
pub fn ensure_server(home: &Path) {
    ensure_server_with_env(home, &[]);
}

/// The same start with EXTRA ENVIRONMENT for the server process. A probe or a
/// role launch runs IN THE SERVER (REQ-SRV-01), so a test that fakes a driver
/// binary on `PATH` must hand that PATH to the server — the thin client only
/// forwards the operation and its own environment never reaches the driver.
pub fn ensure_server_with_env(home: &Path, vars: &[(&str, &str)]) {
    if !home.join("devai.db").exists() {
        return;
    }
    let mut guard = servers().lock().unwrap_or_else(|p| p.into_inner());
    if guard.contains_key(home) {
        // A server we started earlier may have been killed by an earlier
        // assertion; re-check the record instead of trusting the map alone.
        if home.join("demon.json").exists() {
            return;
        }
        guard.remove(home);
    }
    // A leftover record from a killed run would point at a dead address.
    let _ = std::fs::remove_file(home.join("demon.json"));
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_devai"));
    cmd.arg("--home")
        .arg(home)
        .arg("--actor")
        .arg("test-harness")
        .arg("demon")
        // The server launches role runs through `runner_exe()`: an ambient
        // `DEVAI_RUNNER` (an installed binary of another build) would make the
        // server hand the role to a command set this tree does not have. The
        // binary under test is the runner here, and the home/evidence doors are
        // the test's own (ts/test-independence).
        .env("DEVAI_RUNNER", env!("CARGO_BIN_EXE_devai"))
        .env_remove("DEVAI_HOME")
        .env_remove("DEVAI_CONFIG")
        .env_remove("DEVAI_EVIDENCE_DIR")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (k, v) in vars {
        cmd.env(k, v);
    }
    // The server must not outlive the test binary: the platform itself has no
    // watchdog (by design), so the harness owns this one.
    #[cfg(target_os = "linux")]
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let child = cmd.spawn().expect("the platform server must start");
    let pid = child.id();
    let started = Instant::now();
    while !home.join("demon.json").exists() {
        if started.elapsed() > Duration::from_secs(30) {
            panic!("devai demon did not publish its address in 30s");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    guard.insert(home.to_path_buf(), pid);
}

/// Poll until the home's server is gone (a test that stops one on purpose).
pub fn stop_server(home: &Path) {
    let mut guard = servers().lock().unwrap_or_else(|p| p.into_inner());
    if let Some(pid) = guard.remove(home) {
        unsafe {
            libc::kill(pid as i32, libc::SIGTERM);
        }
    }
    let started = Instant::now();
    while home.join("demon.json").exists() {
        if started.elapsed() > Duration::from_secs(10) {
            let _ = std::fs::remove_file(home.join("demon.json"));
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Гейт круга: ревью больше не уводит в подпись само. Если открыт вопрос
/// «вернуть в анализ / на подпись» — человек отвечает «на подпись», и только
/// после этого гейт подписи открыт. Нет вопроса — ничего не делаем.
pub fn sign_off_if_asked(home: &std::path::Path, task: &str) {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_devai"))
        .arg("--home")
        .arg(home)
        .arg("question")
        .arg("list")
        .arg(task)
        .arg("--json")
        .output()
        .expect("question list runs");
    if !out.status.success() {
        return;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let Ok(rows) = serde_json::from_str::<serde_json::Value>(text.trim()) else {
        return;
    };
    let Some(list) = rows.as_array() else { return };
    let Some(q) = list.iter().find(|x| x["status"] == "OPEN") else {
        return;
    };
    let options = q["options"].as_array().cloned().unwrap_or_default();
    let is_cycle = options.iter().any(|o| o.as_str() == Some("на подпись"));
    if !is_cycle {
        return;
    }
    let Some(qid) = q["id"].as_str() else { return };
    let _ = std::process::Command::new(env!("CARGO_BIN_EXE_devai"))
        .arg("--home")
        .arg(home)
        .arg("question")
        .arg("answer")
        .arg(qid)
        .arg("--text")
        .arg("на подпись")
        .output();
}
