//! The OpenAPI document of the platform server (REQ-SRV-03).
//!
//! It is GENERATED from the operation registry — the same table the dispatch
//! match implements and the same constant `api-surface@N` the registry
//! publication stamps. There is no second hand-written list: adding an
//! operation to the registry adds a path here, and a test pins that every
//! published operation is described and that the version is one.
//!
//! Streaming: OpenAPI 3 describes request/response strictly, so the event
//! subscription is declared in the SAME document under `x-devai-events`
//! (address, query, event names and payload shape) with a path entry that
//! points at it. The registry stays the source of the operation table; the
//! event contract is the server's own declaration, versioned by the same
//! `api-surface@N`.

use devai_api::{OpClass, publication};
use serde_json::{Value, json};

/// The one sentence a client reads when it finds no server (kept beside the
/// document so the spec and the refusal cannot disagree).
pub const NO_SERVER_HINT: &str = "поднимите сервер командой `devai demon`";

/// Build the document for a server listening on `addr` (`host:port`).
pub fn document(addr: &str) -> Value {
    let publication = publication();
    let mut paths = serde_json::Map::new();
    for op in &publication.operations {
        let (code, wording) = match op.class {
            OpClass::Read => ("read", "Чтение: дом не меняется."),
            OpClass::Mutation => (
                "mutation",
                "Мутация: дом меняется один раз, автором записи является сервер.",
            ),
            OpClass::Registry => (
                "registry",
                "Реестр: единственная запись — файл реестра домов.",
            ),
        };
        paths.insert(
            format!("/v1/ops/{}", op.name),
            json!({
                "post": {
                    "operationId": op.name,
                    "summary": op.description,
                    "description": format!(
                        "{}\n\n{}\nКласс операции объявлен реестром: `{}`. Право записи решает сервер, \
                         клиент его не заявляет; сервер в области `read` отказывает мутации кодом \
                         `read_only_server`.",
                        op.description,
                        wording,
                        code
                    ),
                    "x-op-class": code,
                    "x-input-shape": op.input,
                    "x-output-shape": op.output,
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": {
                                    "type": "object",
                                    "description": format!("Аргументы операции. Входная форма реестра: {}", op.input),
                                    "properties": { "args": { "type": "object" } }
                                }
                            }
                        }
                    },
                    "responses": {
                        "200": {
                            "description": format!("Результат операции. Выходная форма реестра: {}", op.output),
                            "content": { "application/json": { "schema": {
                                "type": "object",
                                "properties": {
                                    "ok": { "type": "boolean" },
                                    "data": { "description": op.output },
                                    "error": { "$ref": "#/components/schemas/Error" }
                                },
                                "required": ["ok"]
                            } } }
                        },
                        "403": {
                            "description": "Сервер отказал: операция недоступна в его области (`read_only_server`)",
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/Error" } } }
                        },
                        "404": {
                            "description": "Операции нет в реестре (`unknown_operation`)",
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/Error" } } }
                        }
                    }
                }
            }),
        );
    }
    paths.insert(
        "/v1/events".to_string(),
        json!({
            "get": {
                "operationId": "events.subscribe",
                "summary": "Подписка на живое состояние (SSE): ход прогона и активные исполнения.",
                "description": "Поток событий сервера. Клиент не опрашивает файлы: он читает события. \
                                Тот же поток отдаётся окну, телефону и консоли, поэтому один прогон \
                                выглядит одинаково. Формат объявлен рядом, в `x-devai-events`.",
                "x-op-class": "stream",
                "parameters": [
                    { "name": "task", "in": "query", "required": false,
                      "schema": { "type": "string" },
                      "description": "id или уникальный префикс задачи; без него поток несёт сводку по всем задачам" }
                ],
                "responses": {
                    "200": { "description": "text/event-stream; события объявлены в x-devai-events" }
                }
            }
        }),
    );
    paths.insert(
        "/v1/openapi.json".to_string(),
        json!({ "get": { "operationId": "openapi.document", "summary": "Этот документ.", "responses": { "200": { "description": "OpenAPI 3.1" } } } }),
    );
    paths.insert(
        "/v1/registry".to_string(),
        json!({ "get": { "operationId": "api.registry_publication", "summary": "Публикация реестра операций с версией контракта.", "responses": { "200": { "description": "RegistryPublication" } } } }),
    );
    paths.insert(
        "/v1/session".to_string(),
        json!({ "get": { "operationId": "session.info", "summary": "Факты сессии сервера: дом, автор записей, область, версия поверхности.", "responses": { "200": { "description": "ServerInfo" } } } }),
    );

    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "Devai platform API",
            "version": publication.surface_version,
            "description": "Единственный API платформы. Клиенты (окно, телефон, консоль) называют \
                            операцию и рисуют ответ; дом, стор и единственная запись принадлежат \
                            серверу `devai demon`. Без сервера клиент отвечает кодом `no_server` и \
                            не открывает дом сам."
        },
        "servers": [{ "url": format!("http://{addr}"), "description": "локальный сервер платформы" }],
        "paths": paths,
        "components": {
            "schemas": {
                "Error": {
                    "type": "object",
                    "properties": {
                        "ok": { "type": "boolean", "enum": [false] },
                        "error": {
                            "type": "object",
                            "properties": {
                                "code": { "type": "string", "description": "машинный токен отказа" },
                                "message": { "type": "string", "description": "предложение платформы для человека" }
                            },
                            "required": ["code", "message"]
                        }
                    },
                    "required": ["ok", "error"]
                }
            }
        },
        "x-devai-events": {
            "transport": "text/event-stream (Server-Sent Events)",
            "address": "/v1/events",
            "query": { "task": "id или уникальный префикс задачи (необязателен)" },
            "events": [
                { "name": "hello", "description": "Открытие подписки: факты сессии сервера.", "data": "ServerInfo" },
                { "name": "snapshot", "description": "Текущее состояние: прогресс задачи (когда названа) и активные исполнения. Приходит сразу и далее по тику; клиент обновляет карточку, не выходя из неё.", "data": "{at, task?, progress?, active}" },
                { "name": "bye", "description": "Сервер штатно останавливается: клиент помечает разрыв и переходит в состояние «сервера нет».", "data": "{reason}" }
            ],
            "tick_ms": 2000,
            "no_server": { "code": "no_server", "message": NO_SERVER_HINT }
        }
    })
}
