//! Самоподписанный сертификат для двери телефона.
//!
//! Зачем это здесь: браузер открывает странице КАМЕРУ (`getUserMedia`) только в
//! защищённом контексте. По `http://192.168…` кнопка «Сканировать QR» молча
//! ничего не делает — то есть без https сканирование невозможно в принципе,
//! сколько ни нажимай (живой прецедент 17.11: «нажимаю, ничего не происходит»).
//!
//! Сертификат СВОЙ и локальный: он не выходит за машину, живёт в доме
//! (`lan-tls/`), содержит адрес машины в SAN и выпускается один раз. Телефон
//! один раз показывает предупреждение — после этого камера спрашивает
//! разрешение штатно, как в обычном сайте.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

/// Где лежат файлы сертификата внутри дома.
pub fn cert_paths(home: &Path) -> (PathBuf, PathBuf) {
    let dir = home.join("lan-tls");
    (dir.join("cert.pem"), dir.join("key.pem"))
}

/// Файлы сертификата, выпуская их при необходимости.
///
/// Существующая пара переиспользуется: телефон, однажды принявший сертификат,
/// не должен видеть новое предупреждение после каждого запуска.
pub fn ensure_cert(home: &Path, ip: Ipv4Addr) -> Result<(PathBuf, PathBuf), String> {
    let (cert, key) = cert_paths(home);
    if cert.is_file() && key.is_file() {
        return Ok((cert, key));
    }
    if let Some(dir) = cert.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("не удалось создать {}: {e}", dir.display()))?;
    }
    // SAN по адресу машины: без него браузер ругается не только на «не доверяю
    // издателю», но и на несовпадение имени — а это уже не обойти одним «всё равно
    // продолжить».
    let mut params = rcgen::CertificateParams::new(vec![ip.to_string()])
        .map_err(|e| format!("сертификат: {e}"))?;
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "devai phone door");
    let keypair = rcgen::KeyPair::generate().map_err(|e| format!("ключ: {e}"))?;
    let issued = params
        .self_signed(&keypair)
        .map_err(|e| format!("подпись: {e}"))?;
    std::fs::write(&cert, issued.pem()).map_err(|e| format!("запись {}: {e}", cert.display()))?;
    // Ключ — только владельцу: это закрытый ключ машины.
    std::fs::write(&key, keypair.serialize_pem())
        .map_err(|e| format!("запись {}: {e}", key.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600));
    }
    Ok((cert, key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_certificate_is_issued_once_and_reused() {
        // Телефон принимает сертификат ОДИН раз: перевыпуск на каждом запуске
        // означал бы новое предупреждение каждый раз.
        let dir = tempfile::TempDir::new().unwrap();
        let ip: Ipv4Addr = "192.168.10.247".parse().unwrap();
        let (cert, key) = ensure_cert(dir.path(), ip).unwrap();
        let first = std::fs::read_to_string(&cert).unwrap();
        assert!(first.contains("BEGIN CERTIFICATE"), "{first}");
        assert!(key.is_file());
        let (cert2, _) = ensure_cert(dir.path(), ip).unwrap();
        assert_eq!(cert, cert2);
        assert_eq!(
            first,
            std::fs::read_to_string(&cert2).unwrap(),
            "второй запуск не перевыпускает сертификат"
        );
    }
}
