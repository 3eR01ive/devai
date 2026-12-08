// Вход `task.run` в том виде, в каком его шлёт ОКНО: агент не выбран (`null`).
// Прецедент 18.11: окно нажимало «запустить», платформа отвечала
// `invalid_input — вход task.run не разобрался по объявленной форме:
// invalid type: null, expected a string`, и человек оставался без прогона.
use devai_api::RunReq;

#[test]
fn a_null_agent_is_read_as_not_chosen() {
    let raw = r#"{"id":"01a1eb2c-b01f-7a11-9000-abcdefabcdef","agent":null,"force_reaudit":false}"#;
    let req: RunReq = serde_json::from_str(raw).expect("форма окна обязана разбираться");
    assert_eq!(
        req.agent, "",
        "null агента = «не выбран», а не сломанная форма"
    );
    assert!(req.workspace.is_none());
}

#[test]
fn a_missing_agent_is_read_as_not_chosen_too() {
    let raw = r#"{"id":"01a1eb2c-b01f-7a11-9000-abcdefabcdef","force_reaudit":false}"#;
    let req: RunReq =
        serde_json::from_str(raw).expect("пропущенное поле агента — это «не выбрано»");
    assert_eq!(req.agent, "");
}

#[test]
fn a_named_agent_survives_untouched() {
    let raw =
        r#"{"id":"01a1eb2c-b01f-7a11-9000-abcdefabcdef","agent":"hermes","force_reaudit":true}"#;
    let req: RunReq = serde_json::from_str(raw).expect("явного агента платформа не подменяет");
    assert_eq!(req.agent, "hermes");
    assert!(req.force_reaudit);
}
