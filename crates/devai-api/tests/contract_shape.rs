//! ФОРМА КОНТРАКТА проверяется ДО того, как станет правилом для ролей (16.11).
//!
//! Прецедент: `implementation-report@3` объявлял `requirement_coverage` как
//! «массив объектов» без свойств; роль отдавала строки, гейт формы отверг
//! ответ три раза подряд, 61 млн токенов ушли в переспрос, который не мог
//! помочь — сломан был источник формы, а не ответ роли.

use devai_api::{Api, ApiError, ContractAddReq};
use tempfile::TempDir;

fn home() -> (TempDir, Api) {
    let dir = TempDir::new().unwrap();
    let api = Api::open(dir.path(), "contract-tester").unwrap();
    api.seed_config(None).unwrap();
    (dir, api)
}

#[test]
fn a_contract_with_an_undeclared_object_is_refused_and_named_by_path() {
    let (_dir, api) = home();
    let schema = r#"{
      "type": "object",
      "required": ["branch"],
      "properties": {
        "branch": { "type": "string" },
        "requirement_coverage": { "type": "array", "items": { "type": "object" } }
      }
    }"#;
    let err = api
        .contract_add(ContractAddReq {
            name: "probe-under-specified".into(),
            version: 1,
            schema: schema.into(),
        })
        .expect_err("an object with no declared properties is not a shape");
    assert_eq!(
        err.code(),
        devai_api::ErrorCode("contract_under_specified"),
        "{err}"
    );
    let text = err.to_string();
    assert!(
        text.contains("$.requirement_coverage[]"),
        "the refusal NAMES the place: {text}"
    );
    // Ничего не записалось: отказ случился до записи правила.
    assert!(
        api.contract_get("probe-under-specified", 1)
            .unwrap()
            .is_none(),
        "a refused registration leaves no contract behind"
    );
}

#[test]
fn a_declared_shape_registers() {
    let (_dir, api) = home();
    let schema = r#"{
      "type": "object",
      "required": ["branch"],
      "properties": {
        "branch": { "type": "string" },
        "requirement_coverage": {
          "type": "array",
          "items": {
            "type": "object",
            "required": ["requirement", "state", "evidence"],
            "properties": {
              "requirement": { "type": "string" },
              "state": { "type": "string", "enum": ["done", "partial", "not_done"] },
              "evidence": { "type": "string" }
            }
          }
        },
        "scores": { "type": "object", "additionalProperties": { "type": "number" } }
      }
    }"#;
    api.contract_add(ContractAddReq {
        name: "probe-declared".into(),
        version: 1,
        schema: schema.into(),
    })
    .expect("a fully declared shape is a valid contract");
    assert!(api.contract_get("probe-declared", 1).unwrap().is_some());
}

#[test]
fn a_schema_that_is_not_json_is_refused_with_its_reason() {
    let (_dir, api) = home();
    let err = api
        .contract_add(ContractAddReq {
            name: "probe-bad-json".into(),
            version: 1,
            schema: "{ not json".into(),
        })
        .expect_err("garbage is not a schema");
    assert!(matches!(err, ApiError::Refused { .. }), "{err}");
}
