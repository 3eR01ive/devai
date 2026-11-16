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

/// The test IS the human: it asks for the server explicitly (`devai demon`),
/// as the milestone requires — the platform never starts one by itself.
fn start_server(home: &Path) -> std::process::Child {
    let mut child = Command::new(env!("CARGO_BIN_EXE_devai"))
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
        .stderr(Stdio::null())
        .spawn()
        .expect("the server starts");
    let started = Instant::now();
    while !home.join("demon.json").exists() {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "devai demon published no address in 20s"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    child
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
    let mut server = start_server(home.path());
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

    let _ = server.kill();
}

#[test]
fn a_graceful_stop_announces_bye_and_leaves_no_server() {
    // REQ-SRV-02 AC3: a planned stop tells its subscribers, and afterwards
    // every client behaves exactly as if no server had ever been started.
    let home = TempDir::new().unwrap();
    assert!(devai(home.path(), &["init"]).status.success());
    let mut server = start_server(home.path());
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(home.path().join("demon.json")).unwrap()).unwrap();
    let pid = record["pid"].as_u64().expect("the record names the pid");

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
