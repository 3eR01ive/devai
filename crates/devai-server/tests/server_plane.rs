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
            entry["post"]["x-output-shape"]
                .as_str()
                .is_some_and(|s| s == op.output),
            "{}: the declared output shape is the registry's",
            op.name
        );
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
