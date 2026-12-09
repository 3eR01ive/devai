//! The OpenAPI document of the platform server (REQ-SRV-03).
//!
//! It is GENERATED from the typed operation table (`devai_api::surface`): each
//! path's request body is the schema of the model the server deserializes the
//! call into, and its response body is the schema of the model the server
//! serializes the answer from. Nothing about the wire shape is restated here —
//! a field the document shows is a field the server reads, and a field the
//! server sends is a field the document shows.
//!
//! The local IPC door and the event subscription are declared in the SAME
//! document with the SAME models (`ipc::Request`, `wire::ErrorEnvelope`,
//! `events::StreamEvent`), because they are part of one contract. The artifact
//! checked into `docs/openapi.json` is byte-for-byte this document with the
//! placeholder address; a test regenerates it and fails on any drift.

use std::path::Path;

use devai_api::SURFACE_VERSION;
use devai_api::surface::{Row, schema_of};
use serde_json::{Map, Value, json};

use crate::events::{BYE, HELLO, KEEP_ALIVE_MS, SNAPSHOT};
use crate::ipc::{Request as IpcRequest, Subscribe as IpcSubscribe};
use crate::wire::ErrorEnvelope;

/// The one sentence a client reads when it finds no server: the API's OWN
/// wording (mt/dry), quoted here so the document and the refusal cannot
/// disagree. The document needs the fragment, not the home-dependent sentence.
pub use devai_api::codes::NO_SERVER_HINT;

/// The address the checked-in artifact names: a server publishes its own
/// ephemeral address at `/v1/openapi.json`, and the artifact documents the
/// shape without claiming a port.
pub const PLACEHOLDER_ADDR: &str = "127.0.0.1:0";

/// Where the artifact lives inside the repository.
pub const ARTIFACT_PATH: &str = "docs/openapi.json";

/// The artifact form: the document with the placeholder address.
pub fn artifact() -> Value {
    document(None)
}

/// Write the artifact to `docs/openapi.json` under `root`, pretty-printed and
/// newline-terminated (the form the test compares).
pub fn write_artifact(root: &Path) -> std::io::Result<()> {
    let path = root.join(ARTIFACT_PATH);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut text = serde_json::to_string_pretty(&artifact()).map_err(std::io::Error::other)?;
    text.push('\n');
    std::fs::write(path, text)
}

/// Build the document. `addr` is the address THIS server bound; `None` renders
/// the artifact form with [`PLACEHOLDER_ADDR`].
pub fn document(addr: Option<&str>) -> Value {
    let rows = devai_api::surface::rows();
    let mut paths = Map::new();
    let mut components = Map::new();
    for row in &rows {
        let (path, operation) = operation_entry(row, &mut components);
        paths.insert(path, json!({ "post": operation }));
    }
    add_server_paths(&mut paths);
    components.insert("Error".into(), schema_of::<ErrorEnvelope>());
    components.insert("IpcRequest".into(), schema_of::<IpcRequest>());
    components.insert("IpcSubscribe".into(), schema_of::<IpcSubscribe>());
    components.insert(
        "StreamSnapshot".into(),
        schema_of::<crate::events::StreamSnapshot>(),
    );
    components.insert(
        "ServerInfo".into(),
        schema_of::<devai_api::discovery::ServerInfo>(),
    );

    let addr = addr.unwrap_or(PLACEHOLDER_ADDR);
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "Devai platform API",
            "version": SURFACE_VERSION,
            "description": "Единственный API платформы. Клиенты (окно, телефон, консоль) называют \
                            операцию и рисуют ответ; дом, стор и единственная запись принадлежат \
                            серверу `devai demon`. Класс операции и право записи решает сервер; \
                            без сервера клиент отвечает кодом `no_server` и не открывает дом сам.",
        },
        "servers": [{ "url": format!("http://{addr}"), "description": "локальный сервер платформы" }],
        "paths": paths,
        "components": { "schemas": components },
        "x-devai-ipc": ipc_contract(),
        "x-devai-events": events_contract(),
    })
}

/// One published operation as an OpenAPI path item: the typed request body,
/// the typed answer, and the refusals the boundary itself raises.
fn operation_entry(row: &Row, components: &mut Map<String, Value>) -> (String, Value) {
    collect_definitions(&(row.request_schema)(), components);
    collect_definitions(&(row.response_schema)(), components);
    let operation = json!({
        "operationId": row.name,
        "summary": row.description,
        "description": format!(
            "{}\n\nКласс операции объявлен реестром: `{}`. Право записи решает сервер, клиент его \
             не заявляет; в области `read` сервер отказывает мутации кодом `read_only_server`.",
            row.description,
            row.class.token()
        ),
        "x-op-class": row.class.token(),
        "x-input-model": row.input,
        "x-output-model": row.output,
        "requestBody": {
            "required": true,
            "content": { "application/json": { "schema": with_defs(&(row.request_schema)()) } }
        },
        "responses": {
            "200": {
                "description": format!("Ответ операции: `{}` в конверте `ok`/`data`.", row.output),
                "content": { "application/json": { "schema": {
                    "type": "object",
                    "properties": {
                        "ok": { "type": "boolean", "enum": [true] },
                        "data": with_defs(&(row.response_schema)())
                    },
                    "required": ["ok", "data"]
                } } }
            },
            "400": refusal("Вход не разобрался по объявленной модели (`invalid_input`)"),
            "403": refusal("Сервер отказал по своей области (`read_only_server`)"),
            "404": refusal("Операции нет в опубликованном реестре (`unknown_operation`)")
        }
    });
    (format!("/v1/ops/{}", row.name), operation)
}

fn refusal(description: &str) -> Value {
    json!({
        "description": description,
        "content": { "application/json": { "schema": { "$ref": "#/components/schemas/Error" } } }
    })
}

/// The four paths that are not operations: the stream, the document itself,
/// the registry publication and the session facts.
fn add_server_paths(paths: &mut Map<String, Value>) {
    paths.insert(
        "/v1/events".into(),
        json!({ "get": {
            "operationId": "events.subscribe",
            "summary": "Подписка на живое состояние (SSE): ход прогона, прогресс задачи и рабочее дерево.",
            "description": "Поток событий сервера: клиент не опрашивает файлы и ничего не перечитывает \
                            по таймеру — сервер сам присылает снимок на каждое изменение, окно и \
                            телефон видят один и тот же прогон. Формат объявлен в `x-devai-events`.",
            "parameters": [{
                "name": "task", "in": "query", "required": false,
                "schema": { "type": "string" },
                "description": "id или уникальный префикс задачи; без него поток несёт сводку по всем задачам"
            }],
            "responses": { "200": { "description": "text/event-stream; события объявлены в x-devai-events" } }
        } }),
    );
    paths.insert(
        "/v1/openapi.json".into(),
        json!({ "get": { "operationId": "openapi.document", "summary": "Этот документ.",
            "responses": { "200": { "description": "OpenAPI 3.1" } } } }),
    );
    paths.insert(
        "/v1/registry".into(),
        json!({ "get": { "operationId": "api.registry_publication",
            "summary": "Публикация реестра операций с версией контракта.",
            "responses": { "200": { "description": "RegistryPublication — та же таблица, из которой собран этот документ" } } } }),
    );
    paths.insert(
        "/v1/session".into(),
        json!({ "get": { "operationId": "session.info",
            "summary": "Факты сессии сервера: дом, автор записей, область, адрес, версия поверхности.",
            "responses": { "200": { "description": "ServerInfo" } } } }),
    );
}

/// The local IPC door as contract: the same operations, over a unix socket.
fn ipc_contract() -> Value {
    json!({
        "description": "Местная дверь платформы: её клиенты (окно, телефонный мост, консоль) ходят \
                        по ней, а не по сети. Протокол — один JSON-объект на строку.",
        "transport": "unix-domain socket `<home>/demon.sock` (права 0600), один JSON на строку",
        "socket": "<home>/demon.sock",
        "discovered_at": "<home>/demon.json (поле `socket`)",
        "request": { "$ref": "#/components/schemas/IpcRequest" },
        "operations": "поле `op` называет операцию этой же таблицы; `args` — её объявленная \
                       модель; ответ — конверт `ok`/`data` или `ok`/`error`",
        "documents": ["session", "registry", "openapi"],
        "subscribe": "поле `subscribe` открывает тот же поток, что `GET /v1/events`; события \
                      объявлены в `x-devai-events`",
        "session_vocabulary": ["human", "role"],
        "no_server": { "code": "no_server", "message": NO_SERVER_HINT }
    })
}

/// The event contract: addresses, event names, payload models, and when an
/// event leaves the server.
fn events_contract() -> Value {
    json!({
        "transport": "Server-Sent Events (HTTP) и строки JSON (IPC) — одни и те же события",
        "address": "/v1/events",
        "query": { "task": "id или уникальный префикс задачи (необязателен)" },
        "events": [
            { "name": HELLO, "description": "Открытие подписки: факты сессии сервера.",
              "data": { "$ref": "#/components/schemas/ServerInfo" } },
            { "name": SNAPSHOT, "description": "Текущее состояние: прогресс задачи (когда названа), \
              её рабочее дерево и активные исполнения. Приходит сразу при открытии подписки и далее \
              НА КАЖДОЕ изменение состояния дома; повторных снимков по таймеру нет. Поле `error` \
              означает, что картинка неполная — клиент помечает разрыв, а не выдаёт её за текущую.",
              "data": { "$ref": "#/components/schemas/StreamSnapshot" } },
            { "name": BYE, "description": "Сервер штатно останавливается (или не смог закодировать \
              событие): клиент помечает разрыв и переходит в состояние «сервера нет».",
              "data": { "type": "object",
                "properties": { "code": { "type": "string" }, "reason": { "type": "string" } },
                "required": ["code", "reason"] } }
        ],
        "delivery": "события приходят по факту изменения состояния; опроса «есть ли новое» и \
                     таймера-тика нет",
        "keep_alive_ms": KEEP_ALIVE_MS,
        "keep_alive": "служебный SSE-комментарий транспорта, чтобы прокси не закрыл молчащее \
                       соединение; событием не является и клиентом не разбирается",
        "no_server": { "code": "no_server", "message": NO_SERVER_HINT }
    })
}

// ---------------------------------------------------------------------------
// schema plumbing
// ---------------------------------------------------------------------------

/// A schema as OpenAPI 3.1 wants it: the draft-07 `definitions` bag becomes
/// `$defs`, and the document-level `$schema` (which 3.1 fixes itself) is gone.
fn inlined(schema: &Value) -> Value {
    let mut out = schema.clone();
    if let Some(object) = out.as_object_mut() {
        object.remove("$schema");
        if let Some(Value::Object(definitions)) = object.remove("definitions") {
            object.insert("$defs".into(), Value::Object(definitions));
        }
    }
    out
}

/// The schemas a model pulls in, hoisted into `components.schemas` so two
/// operations that name the same model address ONE definition.
fn collect_definitions(schema: &Value, components: &mut Map<String, Value>) {
    let inlined = inlined(schema);
    if let Some(Value::Object(definitions)) = inlined.get("$defs") {
        for (name, schema) in definitions {
            components
                .entry(name.clone())
                .or_insert_with(|| schema.clone());
        }
    }
}

/// A schema with its `$defs` folded away and its references pointed at
/// `components.schemas`.
fn with_defs(schema: &Value) -> Value {
    let mut out = inlined(schema);
    if let Some(object) = out.as_object_mut() {
        object.remove("$defs");
    }
    rewrite_refs(&mut out);
    out
}

fn rewrite_refs(value: &mut Value) {
    match value {
        Value::Object(object) => {
            if let Some(Value::String(target)) = object.get_mut("$ref")
                && let Some(name) = target.strip_prefix("#/definitions/")
            {
                *target = format!("#/components/schemas/{name}");
            }
            for child in object.values_mut() {
                rewrite_refs(child);
            }
        }
        Value::Array(rows) => {
            for child in rows {
                rewrite_refs(child);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The artifact is the contract, not a snapshot of one run: it must equal
    /// the document this build generates. A new operation, model field or
    /// event that lands without regenerating the artifact fails HERE — the
    /// price of a stale artifact is a client generated against the wrong API.
    #[test]
    fn the_checked_in_artifact_is_the_document_this_build_generates() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(ARTIFACT_PATH);
        let stored = std::fs::read_to_string(&path).unwrap_or_else(|e| {
            panic!(
                "{} не читается ({e}) — сгенерируйте его: `devai openapi --write`",
                path.display()
            )
        });
        let generated =
            serde_json::to_string_pretty(&artifact()).expect("invariant: document is JSON");
        assert_eq!(
            stored.trim_end(),
            generated.trim_end(),
            "artefakt спецификации разошёлся с кодом: перегенерируйте `{}`",
            ARTIFACT_PATH
        );
    }

    /// REQ-SRV-03 AC1: every published operation is listed with its class and
    /// both models, so a reader counts the operations without opening code.
    #[test]
    fn every_published_operation_is_in_the_document_with_its_class() {
        let document = artifact();
        let paths = document["paths"].as_object().expect("paths");
        for row in devai_api::surface::rows() {
            let item = paths
                .get(&format!("/v1/ops/{}", row.name))
                .unwrap_or_else(|| panic!("`{}` отсутствует в документе", row.name));
            assert_eq!(item["post"]["x-op-class"], row.class.token());
            assert_eq!(item["post"]["x-input-model"], row.input);
            assert_eq!(item["post"]["x-output-model"], row.output);
        }
        assert_eq!(
            paths.len(),
            devai_api::surface::rows().len() + 4,
            "документ содержит ровно операции плюс четыре серверных пути"
        );
    }
}
