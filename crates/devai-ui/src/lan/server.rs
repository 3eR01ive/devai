//! The listener lifecycle: bind the machine's home-segment address, serve the
//! HTTP surface on its own thread, stop on demand, restore at startup
//! (REQ-LAN-01, REQ-LAN-03, ratified Q1).
//!
//! The order matters and is the reason `activate` is called only AFTER the
//! bind succeeded: the window must never say «включён» while the socket is
//! not there (REQ-LAN-01 AC2/AC4).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use crate::commands::UiError;
use crate::lan::http::{AppSurface, routes};
use crate::lan::net::{local_ipv4s, pick_lan_address, spawn_watchdog};
use crate::lan::state::{LanAccess, LanStatus, PersistedAccess};

/// Bind, spawn the server thread and mark the access on. Returns the status
/// the window renders. Called by the `lan_enable` command and at startup when
/// the persisted flag says the access was on (ratified Q1).
pub fn start_access(app: tauri::AppHandle, lan: Arc<LanAccess>) -> Result<LanStatus, UiError> {
    if lan.is_on() {
        return Ok(lan.status());
    }
    let Some(ip) = pick_lan_address(&local_ipv4s()) else {
        return Err(refuse(
            &lan,
            "no_local_address",
            "у машины нет адреса в локальной сети — включить доступ нельзя".to_string(),
        ));
    };
    let listener = bind_listener(&lan, ip)?;
    let address = listener_address(&lan, ip, &listener)?;
    // Запоминаем порт: следующий запуск откроется на нём же.
    lan.remember_port(address.port());
    let (tx, rx) = tokio::sync::watch::channel(false);
    lan.activate(address, tx);
    spawn_server(app, lan.clone(), listener, rx)?;
    if let IpAddr::V4(bound) = address.ip() {
        spawn_watchdog(lan.clone(), bound);
    }
    // NOT the token: the address is the only fact that may reach the log.
    eprintln!("devai-ui: доступ с телефона включён на {address}");
    Ok(lan.status())
}

/// «отключить»: state off immediately, every session revoked, the listener
/// told to stop (REQ-LAN-09 AC4).
pub fn stop_access(lan: &LanAccess) -> LanStatus {
    lan.deactivate();
    lan.status()
}

/// Startup restore of the persisted flag (ratified Q1). A failure to bind is
/// not fatal: the window opens, the access stays off with its reason. A flag
/// nobody can read is NOT «выключено» (quality return R2): it is named, so the
/// operator reads why the access did not come back instead of seeing a fresh
/// install state.
pub fn restore_at_startup(app: tauri::AppHandle, lan: Arc<LanAccess>) {
    match lan.persisted() {
        PersistedAccess::On => {}
        PersistedAccess::Off => return,
        PersistedAccess::Corrupt(reason) => {
            eprintln!("devai-ui: [lan_state_corrupt] настройка доступа: {reason}");
            lan.refuse(
                "lan_state_corrupt",
                format!("настройку доступа не удалось прочитать: {reason}"),
            );
            return;
        }
    }
    match start_access(app, lan) {
        Ok(status) => eprintln!(
            "devai-ui: доступ с телефона восстановлен на {}",
            status.address.unwrap_or_else(|| "—".into())
        ),
        Err(e) => eprintln!(
            "devai-ui: доступ не восстановлен: [{}] {}",
            e.code, e.message
        ),
    }
}

/// Порт прошлого запуска пробуем ПЕРВЫМ: адрес с телефона не должен умирать
/// при каждом перезапуске окна. Занят — берём свободный, как раньше (QR всё
/// равно несёт настоящий адрес).
fn bind_listener(lan: &LanAccess, ip: Ipv4Addr) -> Result<std::net::TcpListener, UiError> {
    if let Some(port) = lan.persisted_port() {
        if let Ok(listener) = std::net::TcpListener::bind(SocketAddr::from((ip, port))) {
            let _ = listener.set_nonblocking(true);
            return Ok(listener);
        }
    }
    match std::net::TcpListener::bind(SocketAddr::from((ip, 0))) {
        Ok(listener) => {
            let _ = listener.set_nonblocking(true);
            Ok(listener)
        }
        Err(e) => Err(refuse(
            lan,
            "bind_failed",
            format!("не удалось открыть порт на {ip}: {e}"),
        )),
    }
}

fn listener_address(
    lan: &LanAccess,
    ip: Ipv4Addr,
    listener: &std::net::TcpListener,
) -> Result<SocketAddr, UiError> {
    listener.local_addr().map_err(|e| {
        refuse(
            lan,
            "bind_failed",
            format!("не удалось определить порт на {ip}: {e}"),
        )
    })
}

/// A listener without a thread is not an access: on any failure the state is
/// turned off with the reason, never left claiming «включён».
fn spawn_server(
    app: tauri::AppHandle,
    lan: Arc<LanAccess>,
    listener: std::net::TcpListener,
    rx: tokio::sync::watch::Receiver<bool>,
) -> Result<(), UiError> {
    let server_lan = lan.clone();
    let spawned = std::thread::Builder::new()
        .name("devai-lan".into())
        .spawn(move || {
            // The process is not a tokio app: the server owns its runtime so
            // the access can stop cleanly without touching the window loop.
            let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            else {
                server_lan.refuse("runtime_failed", "не удалось запустить сервер доступа");
                return;
            };
            rt.block_on(serve(listener, rx, app, server_lan));
        });
    match spawned {
        Ok(_) => Ok(()),
        Err(e) => Err(refuse(
            &lan,
            "runtime_failed",
            format!("не удалось запустить поток доступа: {e}"),
        )),
    }
}

/// Дверь, которой управляет ЧЕЛОВЕК на машине, а не только окно: локальный
/// административный вход на 127.0.0.1 (тот же номер порта). Через него код
/// приглашения выдаётся командой с машины — спаривание перестаёт зависеть от
/// кликов в интерфейсе, а посторонние в сети туда не достают: слушаем loopback.
async fn serve_admin(lan: Arc<LanAccess>, port: u16) -> Option<()> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await.ok()?;
    let app = axum::Router::new()
        .route(
            "/invite",
            axum::routing::post({
                let lan = lan.clone();
                move || {
                    let lan = lan.clone();
                    async move {
                        match lan.new_invite() {
                            Ok(_) => {
                                let status = lan.status();
                                axum::Json(serde_json::json!({
                                    "url": status.url,
                                    "app_url": status.app_url,
                                    "address": status.address,
                                }))
                            }
                            Err(e) => axum::Json(serde_json::json!({
                                "code": e.code,
                                "message": e.message,
                            })),
                        }
                    }
                }
            }),
        )
        .with_state(());
    let _ = axum::serve(listener, app).await;
    Some(())
}

async fn serve(
    listener: std::net::TcpListener,
    rx: tokio::sync::watch::Receiver<bool>,
    app: tauri::AppHandle,
    lan: Arc<LanAccess>,
) {
    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else {
        lan.refuse("bind_failed", "не удалось открыть порт доступа");
        return;
    };
    let surface = Arc::new(AppSurface::new(app));
    let admin_port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    {
        let lan_admin = lan.clone();
        tauri::async_runtime::spawn(async move {
            if admin_port != 0 {
                let _ = serve_admin(lan_admin, admin_port).await;
            }
        });
    }
    let router = routes(lan.clone(), surface);
    // Вторая дверь — ПРОСТОЙ HTTP рядом (порт + 1), только для окна приложения:
    // webview не принимает самоподписанный сертификат https-двери, поэтому
    // своя страница приложения открывает ту же дверь по http и работает с ней
    // как обычный клиент. Браузер снаружи по-прежнему ходит на https (камера
    // требует защищённого контекста).
    {
        let plain = router.clone();
        let plain_port = admin_port.saturating_add(1);
        let ip_addr = match listener.local_addr() {
            Ok(a) => a.ip(),
            Err(_) => return,
        };
        tauri::async_runtime::spawn(async move {
            let addr = SocketAddr::new(ip_addr, plain_port);
            if let Ok(l) = tokio::net::TcpListener::bind(addr).await {
                eprintln!("devai-ui: дверь для приложения на http://{addr}");
                let _ =
                    axum::serve(l, plain.into_make_service_with_connect_info::<SocketAddr>()).await;
            }
        });
    }
    // HTTPS: без защищённого контекста браузер не даёт странице камеру, и
    // «сканировать QR» физически не может работать. Сертификат свой, локальный.
    let home = match lan.home_dir() {
        Some(home) => home,
        None => {
            lan.refuse(
                "bind_failed",
                "не известен дом машины для сертификата доступа",
            );
            return;
        }
    };
    let ip = match listener.local_addr().map(|a| a.ip()) {
        Ok(std::net::IpAddr::V4(v4)) => v4,
        _ => {
            lan.refuse("bind_failed", "адрес доступа не определён для сертификата");
            return;
        }
    };
    let (cert, key) = match crate::lan::tls::ensure_cert(&home, ip) {
        Ok(pair) => pair,
        Err(e) => {
            lan.refuse(
                "bind_failed",
                &format!("сертификат доступа не выпущен: {e}"),
            );
            return;
        }
    };
    let config = match axum_server::tls_rustls::RustlsConfig::from_pem_file(&cert, &key).await {
        Ok(config) => config,
        Err(e) => {
            lan.refuse("bind_failed", &format!("TLS доступа не поднят: {e}"));
            return;
        }
    };
    let std_listener = match listener.into_std() {
        Ok(l) => l,
        Err(e) => {
            lan.refuse("bind_failed", &format!("порт доступа не передан TLS: {e}"));
            return;
        }
    };
    let handle = axum_server::Handle::new();
    let stop = handle.clone();
    tokio::spawn(async move {
        wait_shutdown(rx).await;
        stop.shutdown();
    });
    let served = axum_server::from_tcp_rustls(std_listener, config)
        .handle(handle)
        .serve(router.into_make_service_with_connect_info::<SocketAddr>());
    if let Err(e) = served.await {
        eprintln!("devai-ui: LAN-сервер остановлен: {e}");
    }
}

async fn wait_shutdown(mut rx: tokio::sync::watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

/// Turn the access off and hand the refusal back as the typed error the user
/// sees. The state is the single place that records the reason.
fn refuse(lan: &LanAccess, code: &'static str, message: String) -> UiError {
    lan.refuse(code, message.clone());
    UiError {
        code: code.into(),
        message,
    }
}
