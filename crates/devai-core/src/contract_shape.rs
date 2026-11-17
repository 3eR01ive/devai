//! ФОРМА КОНТРАКТА как предмет проверки ДО запуска роли (16.11).
//!
//! Прецедент: контракт `implementation-report@3` объявлял
//! `requirement_coverage` как «массив объектов» — без единого свойства. Роли
//! было нечего заполнять, она отдавала строки, гейт формы отвергал ответ, и
//! три прогона по 20 минут ушли в цикл переспроса, который не мог помочь:
//! источник формы был сломан, а не ответ роли.
//!
//! Правило этой проверки: `{"type": "object"}` БЕЗ `properties` и БЕЗ
//! `additionalProperties` — это не «любой объект», это недописанная форма:
//! человек не сказал ни что заполнять, ни что допустимо что угодно. Такое
//! ловится по ПУТИ, до вызова модели, и называется числом, а не «ответ не той
//! формы» после трёх попыток.
//!
//! `additionalProperties` — объявленный «словарь»: `{"type": "object",
//! "additionalProperties": {"type": "number"}}` проходит, потому что тут
//! намерение названо.

use serde_json::Value;

/// Пути недописанных мест схемы (`$.a.b`, `$.items[]`). Пустой список —
/// форма объявлена настолько, что роль может её заполнить.
pub fn under_specified_paths(schema: &Value) -> Vec<String> {
    let mut out = Vec::new();
    walk(schema, "$", &mut out);
    out
}

fn walk(node: &Value, path: &str, out: &mut Vec<String>) {
    let Some(obj) = node.as_object() else { return };
    // Композиция: свойства объявлены в ветках — проверяем их отдельно.
    for key in ["allOf", "anyOf", "oneOf"] {
        if let Some(Value::Array(branches)) = obj.get(key) {
            for (i, b) in branches.iter().enumerate() {
                walk(b, &format!("{path}.{key}[{i}]"), out);
            }
        }
    }
    if let Some(props) = obj.get("properties").and_then(|p| p.as_object()) {
        for (k, v) in props {
            walk(v, &format!("{path}.{k}"), out);
        }
    }
    for key in ["additionalProperties", "patternProperties"] {
        if let Some(Value::Object(_)) = obj.get(key) {
            // Схемная карта: содержимое проверяем по путям её ключей.
            if let Some(m) = obj.get(key).and_then(|v| v.as_object()) {
                for (k, v) in m {
                    walk(v, &format!("{path}.{key}.{k}"), out);
                }
            }
        }
    }
    if let Some(items) = obj.get("items") {
        walk(items, &format!("{path}[]"), out);
    }

    let is_object = obj.get("type").and_then(|t| t.as_str()) == Some("object");
    let declared = obj.get("properties").is_some()
        || obj.get("additionalProperties").is_some()
        || obj.get("patternProperties").is_some()
        || obj.get("enum").is_some()
        || obj.get("oneOf").is_some()
        || obj.get("anyOf").is_some()
        || obj.get("allOf").is_some();
    if is_object && !declared {
        out.push(path.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_bare_object_is_named_by_its_path() {
        // Тот самый прецедент: массив «объектов», о которых ничего не сказано.
        let schema = json!({
            "type": "object",
            "properties": {
                "test_results": { "type": "object", "properties": { "build": { "type": "string" } } },
                "requirement_coverage": { "type": "array", "items": { "type": "object" } }
            }
        });
        assert_eq!(
            under_specified_paths(&schema),
            vec!["$.requirement_coverage[]".to_string()]
        );
    }

    #[test]
    fn a_declared_map_is_not_a_defect() {
        // «Словарь» объявлен — намерение названо, заполнять есть что.
        let schema = json!({
            "type": "object",
            "properties": { "scores": { "type": "object", "additionalProperties": { "type": "number" } } }
        });
        assert!(under_specified_paths(&schema).is_empty());
    }

    #[test]
    fn declared_properties_pass_even_when_every_field_is_optional() {
        let schema = json!({
            "type": "object",
            "properties": {
                "requirement_coverage": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "requirement": { "type": "string" },
                            "state": { "type": "string" },
                            "evidence": { "type": "string" }
                        }
                    }
                }
            }
        });
        assert!(under_specified_paths(&schema).is_empty());
    }

    #[test]
    fn a_clean_schema_reports_nothing() {
        let schema = json!({
            "type": "object",
            "required": ["branch"],
            "properties": { "branch": { "type": "string" } }
        });
        assert!(under_specified_paths(&schema).is_empty());
    }
}
