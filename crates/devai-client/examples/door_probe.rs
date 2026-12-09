//! Проба двери машины: `cargo run -p devai-client --example door_probe -- <host:port>`.
//!
//! Проверяет то, что не проверить модульным тестом: настоящий TLS-рукопожатный
//! слой с самоподписанным сертификатом, HTTP/1.1 и разбор конверта `/rpc`.
//! Без сессии дверь обязана ответить `lan_unauthorized` — это и есть успех
//! пробы: транспорт дошёл до платформы и понял её отказ.

fn main() {
    let addr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:37581".to_string());
    let door = devai_client::remote::RemoteDoor::new(addr.clone(), None);
    match door.call("task.list", &serde_json::json!({})) {
        Ok(answer) => {
            let ok = answer.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            let code = answer
                .pointer("/error/code")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            println!("дверь {addr}: ok={ok} code={code}");
            if !ok && code != "lan_unauthorized" {
                std::process::exit(2);
            }
        }
        Err(e) => {
            eprintln!("дверь {addr}: {e}");
            std::process::exit(1);
        }
    }
}
