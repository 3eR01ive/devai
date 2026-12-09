//! Дверь к платформе НА ДРУГОЙ МАШИНЕ: тот же `POST /rpc`, что у страницы
//! телефона, только из приложения.
//!
//! Зачем: платформа живёт одним сервером (`devai demon`), а клиент — окно,
//! приложение на телефоне — это тонкий слой поверх её операций. Локальный
//! транспорт (unix-сокет в доме) работает только там, где сервер и клиент на
//! одной машине; на телефоне сервера нет вовсе, и приложение обязано ходить
//! ЧЕРЕЗ ДВЕРЬ МАШИНЫ (https + сессия, полученная при спаривании).
//!
//! Сертификат двери свой (самоподписанный по построению), поэтому проверка
//! цепочки здесь отключена осознанно: доверие устанавливает СПАРИВАНИЕ
//! (одноразовый код + сессия), а не удостоверяющий центр.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};

/// Дверь машины: адрес и сессионная cookie, добытая спариванием.
#[derive(Clone, Debug)]
pub struct RemoteDoor {
    /// `host:port` — без схемы: дверь всегда https.
    pub addr: String,
    /// Значение cookie `devai_session` (или как её назвала дверь).
    pub cookie: Option<String>,
}

/// Имя файла, которым приложение помнит СВОЮ машину: лежит рядом с домом.
pub const DOOR_FILE: &str = "remote-door.json";

/// Записать дверь рядом с домом приложения (спаривание).
pub fn save_door(home: &std::path::Path, addr: &str, cookie: &str) -> std::io::Result<()> {
    let path = home.join(DOOR_FILE);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let body = serde_json::json!({ "addr": addr, "cookie": cookie }).to_string();
    std::fs::write(path, body)
}

/// Прочитать дверь, если приложение уже спарено. Отсутствие файла — `None`:
/// «ещё не подключён» — обычное состояние, а не ошибка.
pub fn load_door(home: &std::path::Path) -> Option<RemoteDoor> {
    let raw = std::fs::read_to_string(home.join(DOOR_FILE)).ok()?;
    let doc: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let addr = doc.get("addr").and_then(|v| v.as_str())?.trim().to_string();
    if addr.is_empty() {
        return None;
    }
    let cookie = doc
        .get("cookie")
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .map(str::to_string);
    Some(RemoteDoor::new(addr, cookie))
}

impl RemoteDoor {
    pub fn new(addr: impl Into<String>, cookie: Option<String>) -> RemoteDoor {
        RemoteDoor {
            addr: addr.into(),
            cookie,
        }
    }

    /// Обменять одноразовый код приглашения на сессию двери: страница делает
    /// то же самое браузером, приложение — само. Возвращает значение cookie
    /// `devai_session`, которое дальше живёт в приложении.
    pub fn login(&self, token: &str) -> Result<String, String> {
        let path = format!("/?token={}", token);
        let (status, headers, _body) = self.request("GET", &path, None)?;
        if status != 200 {
            return Err(format!(
                "дверь не пустила по коду (HTTP {status}): нужен новый код приглашения"
            ));
        }
        for (name, value) in headers {
            if name == "set-cookie" {
                // Имя cookie принадлежит ДВЕРИ (сейчас `devai_lan`), и
                // приложение не должно ломаться от его смены: берём любую
                // HttpOnly-сессию, которую выдала дверь вместе с кодом.
                let pair = value.split(';').next().unwrap_or("").trim().to_string();
                if !pair.is_empty() && pair.contains('=') {
                    return Ok(pair);
                }
            }
        }
        Err("дверь пустила, но сессии не выдала".to_string())
    }

    /// Один вызов опубликованной операции. Ответ — тот же конверт, что у
    /// локального клиента: `{ok:true,data}` либо `{ok:false,error}`.
    pub fn call(
        &self,
        operation: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let body = serde_json::json!({ "op": operation, "args": args }).to_string();
        let (status, _headers, raw) = self.request("POST", "/rpc", Some(&body))?;
        let parsed: serde_json::Value = serde_json::from_str(&raw).map_err(|e| {
            format!(
                "дверь {addr} ответила не JSON ({status}): {e}",
                addr = self.addr
            )
        })?;
        Ok(parsed)
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> Result<(u16, Vec<(String, String)>, String), String> {
        let server = ServerName::try_from(self.addr.split(':').next().unwrap_or("").to_string())
            .map_err(|e| format!("адрес двери не годится: {e}"))?;
        let conn = rustls::ClientConnection::new(Arc::new(insecure_config()), server)
            .map_err(|e| format!("TLS двери: {e}"))?;
        let mut sock = TcpStream::connect(&self.addr)
            .map_err(|e| format!("дверь {} недоступна: {e}", self.addr))?;
        sock.set_read_timeout(Some(std::time::Duration::from_secs(30)))
            .map_err(|e| format!("таймаут двери: {e}"))?;
        let mut tls = rustls::StreamOwned::new(conn, sock);
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nAccept: application/json\r\n",
            self.addr
        );
        if let Some(cookie) = &self.cookie {
            head.push_str(&format!("Cookie: {cookie}\r\n"));
        }
        if let Some(body) = body {
            head.push_str("Content-Type: application/json\r\n");
            head.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        head.push_str("\r\n");
        tls.write_all(head.as_bytes())
            .map_err(|e| format!("запись в дверь: {e}"))?;
        if let Some(body) = body {
            tls.write_all(body.as_bytes())
                .map_err(|e| format!("запись тела: {e}"))?;
        }
        tls.flush().map_err(|e| format!("flush: {e}"))?;

        let mut reader = BufReader::new(tls);
        let mut status_line = String::new();
        reader
            .read_line(&mut status_line)
            .map_err(|e| format!("чтение ответа двери: {e}"))?;
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| format!("дверь ответила не по HTTP: {status_line:?}"))?;
        let mut headers: Vec<(String, String)> = Vec::new();
        loop {
            let mut line = String::new();
            reader
                .read_line(&mut line)
                .map_err(|e| format!("чтение заголовков: {e}"))?;
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
            }
        }
        let chunked = headers
            .iter()
            .any(|(k, v)| k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked"));
        let length: Option<usize> = headers
            .iter()
            .find(|(k, _)| k == "content-length")
            .and_then(|(_, v)| v.parse().ok());
        let raw = if chunked {
            read_chunked(&mut reader)?
        } else {
            let mut raw = String::new();
            match length {
                Some(n) => {
                    let mut buf = vec![0u8; n];
                    reader
                        .read_exact(&mut buf)
                        .map_err(|e| format!("чтение тела ({n}): {e}"))?;
                    raw = String::from_utf8_lossy(&buf).to_string();
                }
                None => {
                    // Без длины читаем до закрытия: `Connection: close` в запросе.
                    let _ = reader.read_to_string(&mut raw);
                }
            }
            raw
        };
        Ok((status, headers, raw))
    }
}

fn read_chunked<R: BufRead>(reader: &mut R) -> Result<String, String> {
    let mut out = String::new();
    loop {
        let mut size_line = String::new();
        reader
            .read_line(&mut size_line)
            .map_err(|e| format!("chunked: {e}"))?;
        let size = usize::from_str_radix(size_line.trim().split(';').next().unwrap_or("0"), 16)
            .map_err(|e| format!("chunked размер: {e}"))?;
        if size == 0 {
            break;
        }
        let mut buf = vec![0u8; size];
        reader
            .read_exact(&mut buf)
            .map_err(|e| format!("chunked тело: {e}"))?;
        out.push_str(&String::from_utf8_lossy(&buf));
        let mut crlf = String::new();
        let _ = reader.read_line(&mut crlf);
    }
    Ok(out)
}

/// TLS без проверки цепочки: доверие ставит спаривание, а не УЦ. Дверь строит
/// сертификат сама под адрес машины (SAN), но корневого УЦ у неё нет и быть не
/// может — она не выходит в интернет.
fn insecure_config() -> rustls::ClientConfig {
    let provider = rustls::crypto::ring::default_provider();
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .expect("TLS-провайдер по умолчанию поддерживает современные версии")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptDoorCert))
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    config
}

#[derive(Debug)]
struct AcceptDoorCert;

impl ServerCertVerifier for AcceptDoorCert {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::ED25519,
        ]
    }
}
