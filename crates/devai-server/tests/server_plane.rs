//! The server plane as a CONTRACT (REQ-SRV-02/03/04): what the OpenAPI
//! document promises, what the boundary refuses, and the single-instance
//! guard. These tests drive the real `axum` router — no socket, no display.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use devai_server::{Caller, Demon, Instance, Scope, StreamEvent, Subscription};
use tower::ServiceExt;

fn home(dir: &std::path::Path) {
    // The store the server owns; a real home, created by the platform's own
    // bootstrap door.
    devai_api::Api::open(dir, "tester").expect("a home can be created");
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a test runtime")
}

async fn call(
    demon: Arc<Demon>,
    name: &str,
    args: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let request = Request::builder()
        .method("POST")
        .uri(format!("/v1/ops/{name}"))
        .header("content-type", "application/json")
        .body(Body::from(serde_json::json!({ "args": args }).to_string()))
        .expect("a request");
    let response = devai_server::router(demon)
        .oneshot(request)
        .await
        .expect("the router answers");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("the response body is readable");
    let body = serde_json::from_slice(&bytes).expect("the boundary answers JSON");
    (status, body)
}

#[test]
fn the_specification_describes_every_published_operation() {
    // REQ-SRV-03 AC1/AC3: the document is generated from the registry, so the
    // two lists cannot drift — every published operation has a path, and the
    // version is the registry's single stamp.
    let doc = devai_server::openapi::document(Some("127.0.0.1:9"));
    let paths = doc["paths"].as_object().expect("paths");
    for op in devai_api::operations() {
        let path = format!("/v1/ops/{}", op.name);
        let entry = paths.get(&path).unwrap_or_else(|| {
            panic!("{path} is published in the registry but missing in the spec")
        });
        let class = entry["post"]["x-op-class"].as_str().expect("class token");
        let expected = match op.class {
            devai_api::OpClass::Read => "read",
            devai_api::OpClass::Mutation => "mutation",
            devai_api::OpClass::Registry => "registry",
        };
        assert_eq!(
            class, expected,
            "{}: the spec must publish the registry class",
            op.name
        );
        assert!(
            entry["post"]["x-output-model"]
                .as_str()
                .is_some_and(|s| s == op.output),
            "{}: the declared output MODEL is the registry's",
            op.name
        );
        // The request body is the MODEL's own schema, not a generic bag: a
        // generator reading this document knows the fields a call carries.
        let body = &entry["post"]["requestBody"]["content"]["application/json"]["schema"];
        assert!(
            body["properties"].get("args").is_none(),
            "{}: the generic args bag is not a contract",
            op.name
        );
        if op.input == "NoArgs" {
            // An argument-less operation declares no fields at all, and the
            // server refuses any argument sent to it.
            assert!(
                body["properties"].as_object().is_none_or(|p| p.is_empty()),
                "{}: an argument-less model declares nothing",
                op.name
            );
        } else {
            assert!(
                body["properties"]
                    .as_object()
                    .is_some_and(|p| !p.is_empty()),
                "{}: the request body must publish the model's fields",
                op.name
            );
        }
    }
    assert_eq!(
        doc["info"]["version"].as_str().unwrap(),
        devai_api::SURFACE_VERSION,
        "one version, taken from the registry"
    );
    // The event contract rides the SAME document (spec open question 3).
    let events = &doc["x-devai-events"];
    assert_eq!(events["address"].as_str().unwrap(), "/v1/events");
    let names: Vec<&str> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"snapshot") && names.contains(&"bye"));
}

#[test]
fn an_unpublished_operation_is_refused_instead_of_guessed() {
    let dir = tempfile::TempDir::new().unwrap();
    home(dir.path());
    let demon = Arc::new(Demon::open(dir.path(), "tester", Scope::Write).unwrap());
    let rt = runtime();
    let (status, body) = rt.block_on(call(demon, "task.magic", serde_json::json!({})));
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["ok"], false);
    assert_eq!(
        body["error"]["code"].as_str().unwrap(),
        devai_api::codes::UNKNOWN_OPERATION
    );
}

#[test]
fn a_read_only_server_refuses_a_mutation_and_still_serves_reads() {
    // REQ-SRV-04 AC1/AC2: the decision is the server's, taken from the
    // registry class — the caller sends no permission of its own.
    let dir = tempfile::TempDir::new().unwrap();
    home(dir.path());
    let demon = Arc::new(Demon::open(dir.path(), "tester", Scope::Read).unwrap());
    let rt = runtime();
    let (status, body) = rt.block_on(call(
        demon.clone(),
        "task.create",
        serde_json::json!({ "title": "nope", "description": "x", "project_id": null }),
    ));
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body["error"]["code"].as_str().unwrap(),
        devai_api::codes::READ_ONLY_SERVER
    );
    let (status, body) = rt.block_on(call(demon, "task.list", serde_json::json!({})));
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
    assert!(body["data"].is_array());
}

#[test]
fn the_same_home_cannot_be_taken_by_a_second_server() {
    // REQ-SRV-01 AC2 / REQ-SRV-02 AC2: the flock is the guard; the second
    // start gets a typed occupied answer, never a second writer.
    let dir = tempfile::TempDir::new().unwrap();
    home(dir.path());
    let first = Instance::acquire(dir.path()).unwrap();
    assert!(first.is_ok(), "the first server takes the home");
    let second = Instance::acquire(dir.path()).unwrap();
    assert!(second.is_err(), "a second server must be refused");
    drop(first);
    // The guard is the kernel's: `close` releases it. This loop only absorbs
    // the moment the release becomes visible to a NEW open file description on
    // a machine running many test threads (observed once in ~70 full-suite
    // runs); it is bounded, so a guard that is NOT released still fails here.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let third = loop {
        let taken = Instance::acquire(dir.path()).unwrap();
        if taken.is_ok() || std::time::Instant::now() >= deadline {
            break taken;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(third.is_ok(), "the guard is released with the process");
}

// ---------------------------------------------------------------------------
// the boundary's own contract: typed input, honest envelopes, one route per
// published operation (rl/input-validation, rl/edge-cases, mt/change-isolation)
// ---------------------------------------------------------------------------

async fn call_with(
    demon: Arc<Demon>,
    name: &str,
    body: &str,
    session: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut request = Request::builder()
        .method("POST")
        .uri(format!("/v1/ops/{name}"))
        .header("content-type", "application/json");
    if let Some(session) = session {
        request = request.header("x-devai-session", session);
    }
    let request = request
        .body(Body::from(body.to_string()))
        .expect("a request");
    let response = devai_server::router(demon)
        .oneshot(request)
        .await
        .expect("the router answers");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("readable body");
    let value = serde_json::from_slice(&bytes).expect("the boundary answers JSON");
    (status, value)
}

#[test]
fn an_undeclared_argument_is_refused_by_the_declared_model() {
    // The accepted keys come from the request MODEL's own schema, so a client
    // cannot smuggle a field the contract never declared (REQ-SRV-04 AC1).
    let dir = tempfile::TempDir::new().unwrap();
    home(dir.path());
    let demon = Arc::new(Demon::open(dir.path(), "tester", Scope::Write).unwrap());
    let rt = runtime();
    let (status, body) = rt.block_on(call_with(
        demon,
        "task.get",
        r#"{"args": {"id_prefix": "01a1", "anything_else": 1}}"#,
        None,
    ));
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["code"].as_str().unwrap(), "invalid_input");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("anything_else"),
        "the refusal names the undeclared field: {body}"
    );
}

#[test]
fn a_malformed_body_answers_the_platform_envelope() {
    // A broken body must not escape as transport text/plain: a client parses
    // ONE envelope, so even this failure carries a machine code.
    let dir = tempfile::TempDir::new().unwrap();
    home(dir.path());
    let demon = Arc::new(Demon::open(dir.path(), "tester", Scope::Write).unwrap());
    let rt = runtime();
    let (status, body) = rt.block_on(call_with(demon, "task.get", "not json at all", None));
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"].as_str().unwrap(), "invalid_input");
}

#[test]
fn an_unknown_session_value_is_refused_instead_of_becoming_the_operator() {
    // The vocabulary is closed: an unrecognised provenance never widens into
    // the most privileged one (REQ-SRV-04 AC1, log/completeness).
    let dir = tempfile::TempDir::new().unwrap();
    home(dir.path());
    let demon = Arc::new(Demon::open(dir.path(), "tester", Scope::Write).unwrap());
    let rt = runtime();
    let (status, body) = rt.block_on(call_with(
        demon,
        "task.list",
        r#"{"args": {}}"#,
        Some("operator"),
    ));
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"].as_str().unwrap(), "invalid_session");
}

#[test]
fn every_published_operation_has_a_route() {
    // The dispatch table and the publication are ONE table, so a published
    // operation that the server cannot route cannot exist. This drives the
    // router for every row: none of them may answer `unknown_operation`.
    let dir = tempfile::TempDir::new().unwrap();
    home(dir.path());
    let demon = Arc::new(Demon::open(dir.path(), "tester", Scope::Read).unwrap());
    let rt = runtime();
    for op in devai_api::operations() {
        let (status, body) = rt.block_on(call(Arc::clone(&demon), &op.name, serde_json::json!({})));
        let code = body
            .pointer("/error/code")
            .and_then(|c| c.as_str())
            .unwrap_or("");
        assert_ne!(
            code,
            devai_api::codes::UNKNOWN_OPERATION,
            "{}: published but unroutable ({status})",
            op.name
        );
    }
}

#[test]
fn the_document_publishes_the_servers_own_address_not_a_callers() {
    // corr/spec-fidelity: `servers[]` names the address the SERVER bound. A
    // generated client that took the caller's ephemeral port would dial a dead
    // port.
    let doc = devai_server::openapi::document(Some("127.0.0.1:4242"));
    assert_eq!(
        doc["servers"][0]["url"].as_str().unwrap(),
        "http://127.0.0.1:4242"
    );
    assert_eq!(
        doc["info"]["version"].as_str().unwrap(),
        devai_api::SURFACE_VERSION
    );
}

#[test]
fn the_server_marks_a_provably_dead_run_interrupted_on_start() {
    // Ratified OQ2: a run left RUNNING by a crash or reboot is closed WITH its
    // reason at server start, and nothing restarts it.
    let dir = tempfile::TempDir::new().unwrap();
    let api = devai_api::Api::open(dir.path(), "tester").expect("a home");
    let task = api
        .task_create(devai_api::TaskCreateReq {
            title: "orphan owner".into(),
            project_id: None,
            description: "a run whose owner is gone".into(),
            parent: Vec::new(),
            blocked_by: Vec::new(),
            idempotency_key: None,
        })
        .expect("a task");
    let host = std::process::Command::new("hostname")
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
    // A pid far above the kernel's maximum: provably absent from /proc.
    let row = devai_core::types::RoleExecution {
        id: devai_core::types::new_id(),
        task_id: task.task.id,
        role_slug: "stand-in".into(),
        role_version: 1,
        agent_name: Some("mock".into()),
        status: devai_core::types::ExecutionStatus::Running,
        inputs: Vec::new(),
        summary: None,
        error: None,
        started_at: chrono::Utc::now(),
        finished_at: None,
        workspace_revision: None,
        attempt: 1,
        parent_execution: None,
        failure_class: None,
        owner_pid: Some(4_000_000),
        owner_host: host,
        owner_process_start: None,
        bundle: None,
        run_id: None,
    };
    devai_store::Store::open(dir.path())
        .expect("the store the server will own")
        .start_execution(&row)
        .expect("the RUNNING row");

    let demon = Demon::open(dir.path(), "tester", Scope::Write).expect("the server opens");
    assert_eq!(
        demon.orphans_closed(),
        1,
        "the server closes the run whose owner is provably gone"
    );
    let closed = Arc::new(Demon::open(dir.path(), "tester", Scope::Write).unwrap());
    drop(closed);
    let (_, body) = {
        let rt = runtime();
        rt.block_on(call(
            Arc::new(demon),
            "exec.get",
            serde_json::json!({ "exec_id": row.id.to_string() }),
        ))
    };
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(
        body["data"]["status"].as_str().unwrap(),
        "FAILED",
        "the interrupted run is closed, never silently gone: {body}"
    );
}

// ---------------------------------------------------------------------------
// the subscription: on a CHANGE, not on a timer (REQ-SRV-06)
// ---------------------------------------------------------------------------

/// Create a task through the server's own door — a real store write, which is
/// what the stream is supposed to hear.
fn create_task(demon: &Demon, title: &str) -> String {
    let value = demon
        .call(
            "task.create",
            &serde_json::json!({
                "title": title,
                "description": "живой снимок",
                "project_id": null,
                "parent": [],
                "blocked_by": [],
            }),
            Caller::HUMAN,
        )
        .expect("the server runs its own published operation");
    value["task"]["id"]
        .as_str()
        .expect("the created task carries its id")
        .to_string()
}

#[test]
fn a_store_write_wakes_the_subscription_without_any_tick() {
    // REQ-SRV-06 AC1: the subscriber waits for the server to say something
    // happened. Nothing here calls the stream directly — the write goes to the
    // store, the home watcher hears the kernel, and the event follows.
    let dir = tempfile::TempDir::new().unwrap();
    home(dir.path());
    let demon = Arc::new(Demon::open(dir.path(), "tester", Scope::Write).unwrap());
    demon.watch_home().expect("the home watcher starts");
    let rt = runtime();
    create_task(&demon, "первая");

    let mut subscription = Subscription::open(Arc::clone(&demon), None);
    let opened = rt.block_on(async {
        let hello = subscription.next().await;
        let snapshot = subscription.next().await;
        (hello, snapshot)
    });
    assert!(matches!(opened.0, Some(StreamEvent::Hello(_))));
    assert!(
        matches!(opened.1, Some(StreamEvent::Snapshot(_))),
        "opening the subscription delivers the current picture at once"
    );

    let second = create_task(&demon, "вторая");
    let woken = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(20), subscription.next()).await
    });
    let event = woken.expect("a store write wakes the subscriber");
    match event {
        Some(StreamEvent::Snapshot(snapshot)) => assert!(
            snapshot.at > 0,
            "the woken snapshot is the server's own picture (task {second})"
        ),
        other => panic!("a change must deliver a snapshot, got {}", describe(&other)),
    }
}

#[test]
fn an_idle_home_sends_nothing_between_changes() {
    // REQ-SRV-06 AC1: no timer. A subscription to a home nobody writes to is
    // silent after the opening snapshot — the old tick used to send the same
    // picture every couple of seconds forever.
    let dir = tempfile::TempDir::new().unwrap();
    home(dir.path());
    let demon = Arc::new(Demon::open(dir.path(), "tester", Scope::Write).unwrap());
    demon.watch_home().expect("the home watcher starts");
    let rt = runtime();

    let mut subscription = Subscription::open(Arc::clone(&demon), None);
    rt.block_on(async {
        assert!(subscription.next().await.is_some(), "hello");
        assert!(subscription.next().await.is_some(), "the opening snapshot");
    });
    let quiet = rt.block_on(async {
        tokio::time::timeout(Duration::from_millis(2500), subscription.next()).await
    });
    assert!(
        quiet.is_err(),
        "an idle subscription must receive nothing, got {}",
        match &quiet {
            Ok(event) => describe(event),
            Err(_) => "nothing".to_string(),
        }
    );
}

#[test]
fn one_snapshot_read_is_shared_by_every_subscriber_of_the_revision() {
    // The store is read once per change, not once per subscriber: two clients
    // on the same task and the same revision get the SAME computed picture.
    let dir = tempfile::TempDir::new().unwrap();
    home(dir.path());
    let demon = Arc::new(Demon::open(dir.path(), "tester", Scope::Write).unwrap());
    let rt = runtime();
    let task = create_task(&demon, "shared");

    let before = demon.stream().computed();
    let (first, second) = rt.block_on(async {
        let first = demon.shared_snapshot(7, Some(task.clone())).await;
        let second = demon.shared_snapshot(7, Some(task.clone())).await;
        (first, second)
    });
    assert_eq!(
        demon.stream().computed(),
        before + 1,
        "the revision is read from the store once, however many subscribers ask"
    );
    assert_eq!(
        first.at, second.at,
        "both subscribers receive the same computed snapshot"
    );
}

#[test]
fn the_graceful_stop_wakes_the_waiting_subscriber_with_bye() {
    // REQ-SRV-02 AC3: a planned stop is announced to a subscriber that is
    // waiting for a change — the announcement itself is a change, not a tick.
    let dir = tempfile::TempDir::new().unwrap();
    home(dir.path());
    let demon = Arc::new(Demon::open(dir.path(), "tester", Scope::Write).unwrap());
    demon.watch_home().expect("the home watcher starts");
    let rt = runtime();

    let mut subscription = Subscription::open(Arc::clone(&demon), None);
    rt.block_on(async {
        assert!(subscription.next().await.is_some(), "hello");
        assert!(subscription.next().await.is_some(), "the opening snapshot");
        demon.begin_stop();
        let bye = tokio::time::timeout(Duration::from_secs(10), subscription.next())
            .await
            .expect("the stop wakes the waiting subscription");
        match bye {
            Some(StreamEvent::Bye(bye)) => assert_eq!(
                bye.code,
                devai_api::codes::NO_SERVER,
                "the stop announces the platform's own code"
            ),
            other => panic!("the stop must deliver `bye`, got {}", describe(&other)),
        }
        assert!(
            subscription.next().await.is_none(),
            "the stream ends after the single `bye`"
        );
    });
}

#[test]
fn a_stopped_server_waits_for_its_subscribers_instead_of_sleeping() {
    // The wait is an event: with no subscriber it returns at once, with one it
    // holds until that subscriber released the stream.
    let dir = tempfile::TempDir::new().unwrap();
    home(dir.path());
    let demon = Arc::new(Demon::open(dir.path(), "tester", Scope::Write).unwrap());
    let rt = runtime();

    rt.block_on(async {
        tokio::time::timeout(
            Duration::from_millis(100),
            demon.stream().wait_until_idle(Duration::from_secs(30)),
        )
        .await
        .expect("an idle stream returns immediately");
    });

    let subscription = Subscription::open(Arc::clone(&demon), None);
    let busy = rt.block_on(async {
        tokio::time::timeout(
            Duration::from_millis(100),
            demon.stream().wait_until_idle(Duration::from_secs(30)),
        )
        .await
    });
    assert!(
        busy.is_err(),
        "a live subscriber keeps the stop waiting for its `bye`"
    );
    drop(subscription);
    rt.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(2),
            demon.stream().wait_until_idle(Duration::from_secs(30)),
        )
        .await
        .expect("releasing the subscription ends the wait")
    });
}

#[test]
fn a_stop_waits_for_every_subscriber_not_only_the_first() {
    // rl/idempotency: the live count is atomic, so two clients (the window and
    // the phone) that join at the same instant are TWO subscribers. The stop
    // must not end while the second one still draws the picture.
    let dir = tempfile::TempDir::new().unwrap();
    home(dir.path());
    let demon = Arc::new(Demon::open(dir.path(), "tester", Scope::Write).unwrap());
    let rt = runtime();

    let first = Subscription::open(Arc::clone(&demon), None);
    let second = Subscription::open(Arc::clone(&demon), None);
    assert_eq!(demon.stream().live(), 2, "both subscribers are counted");

    drop(first);
    assert_eq!(demon.stream().live(), 1);
    let still_busy = rt.block_on(async {
        tokio::time::timeout(
            Duration::from_millis(150),
            demon.stream().wait_until_idle(Duration::from_secs(30)),
        )
        .await
    });
    assert!(
        still_busy.is_err(),
        "one subscriber is still live: the stop must wait for it"
    );

    drop(second);
    assert_eq!(demon.stream().live(), 0);
    rt.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(2),
            demon.stream().wait_until_idle(Duration::from_secs(30)),
        )
        .await
        .expect("the last release ends the wait")
    });
}

#[test]
fn a_write_from_another_process_wakes_the_subscription() {
    // REQ-SRV-06 AC1/AC4: a detached runner owns its run and writes the store
    // from ANOTHER process; the subscriber must hear that write too. The probe
    // is a real committed write by a separate `sqlite3` process — not the
    // server's own dispatch door, which the test above already covers.
    let dir = tempfile::TempDir::new().unwrap();
    home(dir.path());
    if std::process::Command::new("sqlite3")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("sqlite3 отсутствует: пробу записи другим процессом снять нельзя");
        return;
    }
    let demon = Arc::new(Demon::open(dir.path(), "tester", Scope::Write).unwrap());
    demon.watch_home().expect("the home watcher starts");
    let rt = runtime();

    let mut subscription = Subscription::open(Arc::clone(&demon), None);
    rt.block_on(async {
        assert!(subscription.next().await.is_some(), "hello");
        assert!(subscription.next().await.is_some(), "the opening snapshot");
    });

    let db = dir.path().join(devai_api::DB_FILE_NAME);
    let write = std::process::Command::new("sqlite3")
        .arg(&db)
        .arg("CREATE TABLE IF NOT EXISTS watch_probe(x); INSERT INTO watch_probe VALUES(1);")
        .output()
        .expect("the probe process runs");
    assert!(
        write.status.success(),
        "probe write failed: {}",
        String::from_utf8_lossy(&write.stderr)
    );

    let woken = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(20), subscription.next()).await
    });
    assert!(
        matches!(woken, Ok(Some(StreamEvent::Snapshot(_)))),
        "a store write by another process must wake the subscriber"
    );
}

#[test]
fn the_event_contract_declares_change_driven_delivery() {
    // corr/spec-fidelity: the document says WHEN an event leaves the server.
    // A timer in the contract is a promise of polling; there is none.
    let doc = devai_server::openapi::document(Some("127.0.0.1:1"));
    let events = &doc["x-devai-events"];
    assert!(
        events["tick_ms"].is_null(),
        "a tick is not the contract: {events}"
    );
    assert_eq!(
        events["keep_alive_ms"].as_u64().unwrap(),
        devai_server::KEEP_ALIVE_MS,
        "the transport's own heartbeat is declared"
    );
    assert!(
        events["delivery"]
            .as_str()
            .unwrap()
            .contains("по факту изменения"),
        "the contract names the delivery rule: {events}"
    );
}

// ---------------------------------------------------------------------------
// the stop aborts the runs the server owns (REQ-SRV-07 AC4)
// ---------------------------------------------------------------------------

#[test]
fn the_stop_closes_and_signals_the_runs_the_server_owns() {
    // REQ-SRV-07 AC4: a run belongs to the server, so stopping the server is the
    // ONE way it is cut — the row is closed with the reason (visible as an
    // interruption) and the platform's own runner gets the signal, so no role
    // keeps working after the platform is gone. A process the server CANNOT name
    // as its runner is never signalled.
    let dir = tempfile::TempDir::new().unwrap();
    let api = devai_api::Api::open(dir.path(), "tester").expect("a home");
    let task = api
        .task_create(devai_api::TaskCreateReq {
            title: "живой прогон".into(),
            project_id: None,
            description: "прогон, который оборвёт остановка сервера".into(),
            parent: Vec::new(),
            blocked_by: Vec::new(),
            idempotency_key: None,
        })
        .expect("a task");
    let host = std::process::Command::new("hostname")
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());

    // A stand-in for the platform's runner: its argv[0] IS the runner arm, which
    // is exactly the fact the stop proves before it signals anything.
    let mut runner = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!(
            "exec -a {} sleep 60",
            devai_runtime::launch::RUNNER_SUBCOMMAND
        ))
        .spawn()
        .expect("the stand-in runner starts");
    let runner_pid = runner.id() as i64;
    let row = devai_core::types::RoleExecution {
        id: devai_core::types::new_id(),
        task_id: task.task.id,
        role_slug: "stand-in".into(),
        role_version: 1,
        agent_name: Some("mock".into()),
        status: devai_core::types::ExecutionStatus::Running,
        inputs: Vec::new(),
        summary: None,
        error: None,
        started_at: chrono::Utc::now(),
        finished_at: None,
        workspace_revision: None,
        attempt: 1,
        parent_execution: None,
        failure_class: None,
        owner_pid: Some(runner_pid),
        owner_host: host,
        owner_process_start: None,
        bundle: None,
        run_id: None,
    };
    devai_store::Store::open(dir.path())
        .expect("the store the server will own")
        .start_execution(&row)
        .expect("the RUNNING row");

    let demon = Demon::open(dir.path(), "tester", Scope::Write).expect("the server opens");
    assert_eq!(
        demon.orphans_closed(),
        0,
        "a run with a live owner is not an orphan"
    );
    assert_eq!(
        demon
            .abort_live_runs("остановлено вместе с сервером: прогон принадлежит серверу")
            .expect("the stop closes the live runs"),
        1,
        "the ONE live run of the home is closed"
    );

    // The row says WHAT happened, and the runner is gone — not left working.
    let rt = runtime();
    let (_, body) = rt.block_on(call(
        Arc::new(demon),
        "exec.get",
        serde_json::json!({ "exec_id": row.id.to_string() }),
    ));
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(
        body["data"]["status"].as_str().unwrap(),
        "CANCELLED",
        "the interrupted run is closed as cancelled: {body}"
    );
    assert!(
        body["data"]["summary"]
            .as_str()
            .unwrap_or_default()
            .contains("остановлено вместе с сервером"),
        "the row carries the reason of the cut: {body}"
    );
    let mut gone = false;
    for _ in 0..50 {
        if runner
            .try_wait()
            .expect("the stand-in is reapable")
            .is_some()
        {
            gone = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(gone, "the run's own process is stopped with the server");
}

/// A readable rendering of an event for a failing assertion (the event type is
/// a wire value, not a Debug-friendly struct).
fn describe(event: &Option<StreamEvent>) -> String {
    match event {
        Some(StreamEvent::Hello(_)) => "hello".to_string(),
        Some(StreamEvent::Snapshot(_)) => "snapshot".to_string(),
        Some(StreamEvent::Bye(_)) => "bye".to_string(),
        None => "end of stream".to_string(),
    }
}

// ---------------------------------------------------------------------------
// the same act twice, and two clients on ONE run (REQ-SRV-06/08)
// ---------------------------------------------------------------------------

/// A RUNNING row the server owns, without a live process (no signal is sent).
/// Written AFTER the server opened: a row that exists before the start is
/// provably dead and the server closes it at start (Q2).
fn running_row(
    dir: &std::path::Path,
    task_id: devai_core::types::Id,
) -> devai_core::types::RoleExecution {
    let row = devai_core::types::RoleExecution {
        id: devai_core::types::new_id(),
        task_id,
        role_slug: "stand-in".into(),
        role_version: 1,
        agent_name: Some("mock".into()),
        status: devai_core::types::ExecutionStatus::Running,
        inputs: Vec::new(),
        summary: None,
        error: None,
        started_at: chrono::Utc::now(),
        finished_at: None,
        workspace_revision: None,
        attempt: 1,
        parent_execution: None,
        failure_class: None,
        owner_pid: None,
        owner_host: None,
        owner_process_start: None,
        bundle: None,
        run_id: None,
    };
    devai_store::Store::open(dir)
        .expect("the store the server owns")
        .start_execution(&row)
        .expect("the RUNNING row");
    row
}

#[test]
fn the_same_act_twice_through_the_server_writes_once() {
    // REQ-SRV-08 AC2 + rl/idempotency: the server is the single write path and
    // one act stays one row. A second `exec.cancel` is refused by the state it
    // already wrote (`execution_not_running`) — it does not close the row a
    // second time and does not replace the recorded cause.
    let dir = tempfile::TempDir::new().unwrap();
    home(dir.path());
    let demon = Arc::new(Demon::open(dir.path(), "tester", Scope::Write).unwrap());
    let rt = runtime();
    let task = create_task(&demon, "повтор акта");
    let row = running_row(dir.path(), task.parse().expect("the created id"));

    let exec_id = row.id.to_string();
    let (_, first) = rt.block_on(call(
        Arc::clone(&demon),
        "exec.cancel",
        serde_json::json!({ "exec_id": exec_id, "reason": "первая остановка" }),
    ));
    assert_eq!(first["ok"], true, "{first}");
    let first_summary = first["data"]["summary"].as_str().unwrap().to_string();
    assert_eq!(first["data"]["status"].as_str(), Some("CANCELLED"));

    let (status, second) = rt.block_on(call(
        Arc::clone(&demon),
        "exec.cancel",
        serde_json::json!({ "exec_id": exec_id, "reason": "вторая остановка" }),
    ));
    assert_eq!(
        status,
        StatusCode::OK,
        "a domain refusal is a 200 round trip"
    );
    assert_eq!(second["ok"], false, "the repeat is refused: {second}");
    assert_eq!(
        second["error"]["code"].as_str(),
        Some("execution_not_running"),
        "the refusal names the state, not a generic error: {second}"
    );

    // The stored row is the FIRST act, unchanged: one author, one cause.
    let (_, stored) = rt.block_on(call(
        Arc::clone(&demon),
        "exec.get",
        serde_json::json!({ "exec_id": exec_id }),
    ));
    assert_eq!(
        stored["data"]["summary"].as_str(),
        Some(first_summary.as_str()),
        "the second act wrote nothing: {stored}"
    );
    assert_eq!(
        stored["data"]["status"].as_str(),
        Some("CANCELLED"),
        "the row stays closed by the first act"
    );
}

/// The SSE blocks the phone's `EventSource` would see, split into
/// `(event, data)` pairs. A block arrives whole in one chunk in this router.
fn sse_snapshot_data(chunk: &str) -> Option<String> {
    for block in chunk.split("\n\n") {
        let mut event = None;
        let mut data = None;
        for line in block.lines() {
            if let Some(value) = line.strip_prefix("event: ") {
                event = Some(value.trim());
            }
            if let Some(value) = line.strip_prefix("data: ") {
                data = Some(value.to_string());
            }
        }
        if event == Some("snapshot") {
            return data;
        }
    }
    None
}

#[test]
fn the_window_and_the_phone_see_the_same_live_stream_of_one_run() {
    // Acceptance (г), ts/coverage-static: ONE run, TWO clients. The window
    // subscribes on the server's local door; the phone opens the SAME server
    // stream over HTTP and forwards what it receives. Both must show the same
    // snapshot and the same progress — the run is the server's, not a
    // client's.
    use futures_util::StreamExt;
    let dir = tempfile::TempDir::new().unwrap();
    home(dir.path());
    let demon = Arc::new(Demon::open(dir.path(), "tester", Scope::Write).unwrap());
    demon.watch_home().expect("the home watcher starts");
    let rt = runtime();
    let task = create_task(&demon, "один прогон на двух экранах");

    // The window: the local subscription of the same task.
    let mut window = Subscription::open(Arc::clone(&demon), Some(task.clone()));
    // The phone: the SAME stream through the HTTP door the page opens.
    let request = Request::builder()
        .uri(format!("/v1/events?task={task}"))
        .body(Body::empty())
        .expect("a request");
    let response = rt
        .block_on(async {
            devai_server::router(Arc::clone(&demon))
                .oneshot(request)
                .await
        })
        .expect("the router answers");
    assert!(response.status().is_success(), "the stream door is open");
    let mut phone = response.into_body().into_data_stream();

    // Both doors deliver the CURRENT picture at once, without any write.
    let window_hello = rt.block_on(async { window.next().await });
    assert!(
        matches!(window_hello, Some(StreamEvent::Hello(_))),
        "the window's door greets first"
    );
    let window_first = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(20), window.next())
            .await
            .expect("the window receives its opening snapshot")
    });
    let window_snapshot = match window_first {
        Some(StreamEvent::Snapshot(snapshot)) => {
            serde_json::to_value(snapshot).expect("the snapshot is data")
        }
        other => panic!("the window got {}", describe(&other)),
    };

    let phone_first = rt.block_on(async {
        let mut buf = String::new();
        loop {
            let chunk = tokio::time::timeout(Duration::from_secs(20), phone.next())
                .await
                .expect("the phone's stream speaks")
                .expect("the phone's body has bytes")
                .expect("the chunk reads");
            buf.push_str(&String::from_utf8_lossy(&chunk));
            if let Some(data) = sse_snapshot_data(&buf) {
                break data;
            }
        }
    });
    let phone_snapshot: serde_json::Value =
        serde_json::from_str(&phone_first).expect("the phone receives the same JSON snapshot");

    // What the two screens DRAW: the same run, the same position on the
    // path, the same running work and the same allowed operations. Timestamps
    // (`at`, `progress.snapshot_at`) are excluded on purpose: they say WHEN a
    // read happened, not what the client shows, and the two doors may open a
    // moment apart.
    let stable = |snapshot: &serde_json::Value| {
        let progress = &snapshot["progress"];
        serde_json::json!({
            "task": snapshot["task"],
            "task_id": progress["task"]["id"],
            "state": progress["task"]["state"],
            "pipeline": progress["pipeline"],
            "running": progress["running_executions"],
            "allowed": progress["allowed_operations"],
        })
    };
    assert!(
        window_snapshot["at"].as_i64().unwrap_or(0) > 0
            && phone_snapshot["at"].as_i64().unwrap_or(0) > 0,
        "both doors stamped the picture from the server"
    );
    assert_eq!(
        stable(&window_snapshot),
        stable(&phone_snapshot),
        "the window and the phone draw the same run, position and progress"
    );
    assert_eq!(
        window_snapshot["task"].as_str(),
        Some(task.as_str()),
        "both subscriptions are about the same task"
    );
}
