//! The server plane as a CONTRACT (REQ-SRV-02/03/04): what the OpenAPI
//! document promises, what the boundary refuses, and the single-instance
//! guard. These tests drive the real `axum` router — no socket, no display.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use devai_server::{Demon, Instance, Scope};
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
    let doc = devai_server::openapi::document("127.0.0.1:9");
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
    let third = Instance::acquire(dir.path()).unwrap();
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
    let doc = devai_server::openapi::document("127.0.0.1:4242");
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
