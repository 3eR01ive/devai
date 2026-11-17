//! The console as a THIN CLIENT (REQ-SRV-02 AC1/AC2, REQ-SRV-05 AC2,
//! REQ-SRV-06): without a server it says so and names the command; with one,
//! the SAME operations answer and the live stream carries the state — the
//! console holds no home and no rule of its own.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use tempfile::TempDir;

fn devai(home: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_devai"))
        .arg("--home")
        .arg(home)
        .arg("--actor")
        .arg("plane-human")
        .env_remove("DEVAI_HOME")
        .env_remove("DEVAI_CONFIG")
        .env_remove("DEVAI_EVIDENCE_DIR")
        .args(args)
        .output()
        .expect("the devai binary is runnable")
}

/// The server this test started. It is killed on DROP, so a failed assertion
/// never leaves a demon behind (ts/test-independence: the leaks came from
/// tests that only killed the server on their last line).
struct Server(std::process::Child);

impl Server {
    /// The test IS the human: it asks for the server explicitly (`devai demon`),
    /// as the milestone requires — the platform never starts one by itself.
    fn start(home: &Path) -> Server {
        let mut command = Command::new(env!("CARGO_BIN_EXE_devai"));
        command
            .arg("--home")
            .arg(home)
            .arg("--actor")
            .arg("plane-human")
            // Port 0: the kernel picks a free one and the server publishes it in
            // `demon.json`. A pid-derived port made two parallel test runs collide
            // on the same number (ts/test-independence) — a free port cannot.
            .args(["demon", "--addr", "127.0.0.1:0"])
            .env_remove("DEVAI_HOME")
            .env_remove("DEVAI_CONFIG")
            .env_remove("DEVAI_EVIDENCE_DIR")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // A hard-killed test binary must not leave a live server either.
        #[cfg(target_os = "linux")]
        unsafe {
            use std::os::unix::process::CommandExt;
            command.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        let child = command.spawn().expect("the server starts");
        let server = Server(child);
        let started = Instant::now();
        while !home.join("demon.json").exists() {
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "devai demon published no address in 60s"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        server
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }

    fn wait(&mut self) -> std::process::ExitStatus {
        self.0.wait().expect("the server is reaped")
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn a_client_without_a_server_says_so_and_names_the_command() {
    let home = TempDir::new().unwrap();
    // The bootstrap pair runs before any server can exist (ratified OQ-10).
    assert!(devai(home.path(), &["init"]).status.success());
    let out = devai(home.path(), &["task", "list"]);
    assert!(
        !out.status.success(),
        "a data command must not work without a server"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("devai demon"),
        "the refusal names the command that brings the server up: {stderr}"
    );
    assert!(
        stderr.contains("сервер платформы не запущен"),
        "the refusal says the server is absent: {stderr}"
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).trim().is_empty(),
        "no data is presented as if the server were alive"
    );
    assert!(
        !home.path().join("demon.json").exists(),
        "the client did not pretend a server exists"
    );
}

#[test]
fn the_stream_carries_the_state_the_operation_answers() {
    let home = TempDir::new().unwrap();
    assert!(devai(home.path(), &["init"]).status.success());
    let server = Server::start(home.path());
    let created = devai(
        home.path(),
        &[
            "--json",
            "task",
            "new",
            "поток",
            "--description",
            "живой снимок",
        ],
    );
    assert!(
        created.status.success(),
        "task new через сервер: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    let task: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    let id = task["id"].as_str().unwrap().to_string();

    let client = devai_client::Client::connect(home.path()).expect("the published server is found");
    let mut sub = client
        .subscribe(Some(&id))
        .expect("the stream opens on the server");
    let hello = sub
        .next_event()
        .expect("the stream is readable")
        .expect("a hello event");
    assert_eq!(hello.event, "hello");
    assert_eq!(
        hello.json::<devai_client::ServerInfo>().unwrap().home,
        home.path().display().to_string()
    );
    let snapshot = sub
        .next_event()
        .expect("the stream is readable")
        .expect("a snapshot event");
    assert_eq!(snapshot.event, "snapshot");
    let data: serde_json::Value = serde_json::from_str(&snapshot.data).unwrap();
    assert_eq!(
        data["task"].as_str().unwrap(),
        id,
        "the stream is about the task asked for"
    );
    assert!(
        data["progress"]["task"]["id"].is_string(),
        "the snapshot carries the task's progress: {}",
        snapshot.data
    );
    assert!(
        data["active"].is_object() || data["active"].is_null(),
        "the cross-task snapshot rides along"
    );

    // The same state, read as one operation on the SAME server.
    let read = devai(home.path(), &["--json", "task", "status", &id]);
    assert!(read.status.success());
    let status: serde_json::Value = serde_json::from_slice(&read.stdout).unwrap();
    assert_eq!(status["task"]["id"].as_str().unwrap(), id);

    drop(server);
}

#[test]
fn a_graceful_stop_announces_bye_and_leaves_no_server() {
    // REQ-SRV-02 AC3: a planned stop tells its subscribers, and afterwards
    // every client behaves exactly as if no server had ever been started.
    let home = TempDir::new().unwrap();
    assert!(devai(home.path(), &["init"]).status.success());
    let mut server = Server::start(home.path());
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(home.path().join("demon.json")).unwrap()).unwrap();
    let pid = record["pid"].as_u64().expect("the record names the pid");
    assert_eq!(pid, server.pid() as u64, "the record names THIS server");

    let client = devai_client::Client::connect(home.path()).expect("the server is found");
    let mut sub = client.subscribe(None).expect("the stream opens");
    assert_eq!(sub.next_event().unwrap().unwrap().event, "hello");
    assert_eq!(sub.next_event().unwrap().unwrap().event, "snapshot");

    let signalled = Command::new("kill")
        .arg("-INT")
        .arg(pid.to_string())
        .status()
        .expect("the signal is delivered");
    assert!(signalled.success(), "SIGINT reached the server");

    let mut saw_bye = false;
    for _ in 0..6 {
        match sub.next_event() {
            Ok(Some(event)) if event.event == "bye" => {
                saw_bye = true;
                break;
            }
            Ok(Some(_)) => continue,
            Ok(None) | Err(_) => break,
        }
    }
    assert!(saw_bye, "the graceful stop announces `bye` before closing");

    let _ = server.wait();
    let deadline = Instant::now() + Duration::from_secs(10);
    while home.path().join("demon.json").exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !home.path().join("demon.json").exists(),
        "a stopped server removes its discovery record"
    );
    let out = devai(home.path(), &["task", "list"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("сервер платформы не запущен"),
        "after the stop the client says the server is absent"
    );
}

/// `home.activate` over the API is an act of OWNERSHIP, not a client reload
/// (REQ-SRV-01/06, corr/spec-fidelity): the server must MOVE with the home —
/// its write handle, its guard, its record and its stream — instead of keeping
/// the old home's locks and answering from a read-only handle.
#[test]
fn activating_a_home_moves_the_server_write_path_and_its_guard() {
    let a = TempDir::new().unwrap();
    let b = TempDir::new().unwrap();
    assert!(devai(a.path(), &["init"]).status.success());
    assert!(devai(b.path(), &["init"]).status.success());
    let _server = Server::start(a.path());
    let door = devai_client::Client::connect(a.path()).expect("the server is found");

    // The registry lives in the control home (A): register B, then activate it.
    let b_path = b.path().display().to_string();
    let added = door
        .call_raw("home.add", serde_json::json!({ "path": b_path }))
        .expect("B is registered");
    assert_eq!(
        added["path"].as_str(),
        Some(b_path.as_str()),
        "home.add answers B's record"
    );
    let activated = door
        .call_raw("home.activate", serde_json::json!({ "path": b_path }))
        .expect("the server activates B");
    assert_eq!(activated["home"].as_str(), Some(b_path.as_str()));

    // Session facts follow the home; the local DOOR stays the process's own,
    // and the record of B names it truthfully — B's client reaches the server.
    let from_b = devai_client::Client::connect(b.path()).expect("B names the running server");
    assert_eq!(from_b.info().home, b_path);
    assert_eq!(from_b.info().socket, door.info().socket);

    // A WRITE lands in B through the same server: the adopted handle is the
    // home's one writer, not the observation handle the API plane opened.
    let created = devai(
        b.path(),
        &[
            "--json",
            "task",
            "new",
            "после активации",
            "--description",
            "дом B",
        ],
    );
    assert!(
        created.status.success(),
        "запись в B через сервер: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    let task: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    let id = task["id"].as_str().unwrap().to_string();

    // The stream of the SAME server now renders B: a subscriber on B's record
    // gets B's task and its progress.
    let mut sub = from_b.subscribe(Some(&id)).expect("the stream opens");
    assert_eq!(sub.next_event().unwrap().unwrap().event, "hello");
    let snapshot = sub.next_event().unwrap().unwrap();
    let data: serde_json::Value = serde_json::from_str(&snapshot.data).unwrap();
    assert_eq!(
        data["progress"]["task"]["id"].as_str(),
        Some(id.as_str()),
        "the stream renders the home the server now serves: {}",
        snapshot.data
    );

    // The guard moved with the home: a second server on B is refused, naming
    // the running one — not a second writer on the same store.
    let second = Command::new(env!("CARGO_BIN_EXE_devai"))
        .arg("--home")
        .arg(b.path())
        .arg("--actor")
        .arg("plane-human")
        .args(["demon", "--addr", "127.0.0.1:0"])
        .env_remove("DEVAI_HOME")
        .env_remove("DEVAI_CONFIG")
        .env_remove("DEVAI_EVIDENCE_DIR")
        .output()
        .expect("the second start runs");
    assert!(
        !second.status.success(),
        "a second server on the served home must be refused"
    );
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(
        stderr.contains("уже работает") || stderr.contains("держит этот дом"),
        "the refusal names the running server: {stderr}"
    );

    // ...and the OLD home is released: its record is gone, so a client that
    // looks there finds no server instead of dialling this one.
    let old = devai(a.path(), &["task", "list"]);
    assert!(!old.status.success(), "A is no longer served");
    assert!(
        String::from_utf8_lossy(&old.stderr).contains("сервер платформы не запущен"),
        "A's client says the server is absent: {}",
        String::from_utf8_lossy(&old.stderr)
    );
}
