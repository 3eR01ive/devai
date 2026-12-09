//! devai-ui — the operator surface of devai, built on Tauri v2 (desktop + Android).
//!
//! Точка входа `run()` живёт в библиотеке, а не в бинаре: мобильной сборке Tauri
//! нужен lib-таргет с `mobile_entry_point` (без него `cargo tauri android build`
//! падает «no library targets found»). Бинарь `main.rs` — тонкая обёртка.
//!
//! Architecture (REQ-SRV-05, the server split of task 01a1e0d0):
//!   * The PLATFORM is `devai demon`: it opens the home, owns the store and
//!     is the single writer. The window does not open a home at all — not
//!     even read-only. It reads the homes registry (machine state, which home
//!     the operator watches) and names operations (`commands::platform_call`)
//!     that the server answers.
//!   * Rust process: the MACHINE half — the folder picker, the tray, the LAN
//!     access switch, the stream address — plus the one platform door
//!     (`commands.rs`). With no server the door answers the typed `no_server`
//!     refusal naming `devai demon`, and the window shows that instead of
//!     working around it (REQ-SRV-02 AC1).
//!   * Frontend: Vue + TypeScript (OQ-UI-2, operator's override), served
//!     from `frontend/dist` (built by Vite before `cargo build`). It calls
//!     OPERATION NAMES (`api.ts` → `platform_call`); the phone page posts the
//!     same `{op, args}` and the machine forwards it to the server.
//!   * A broken home is not a startup death: the session watches the control
//!     home and reports the failed home with its path (REQ-HOME-07).

mod commands;
mod lan;
mod session;

use std::sync::Mutex;
use tauri::Manager;

/// REQ-UI-01 + REQ-HOME-02: resolve the launch home through the unchanged
/// ratified chain (DEVAI_HOME, else ~/.devai) and auto-register it in the
/// homes registry. The session then names the STORED ACTIVE home — it does
/// NOT open it: the store belongs to `devai demon` (REQ-SRV-05), and the
/// window's startup is a registry read plus a disk check.
fn bootstrap() -> session::Session {
    // A stored active home that cannot be shown degrades the session to the
    // control home with a typed cause in the status bar (REQ-HOME-07), never
    // a silent re-assignment; only an unusable CONTROL home (its registry
    // cannot be read) is a startup error.
    // R3 quality return: the bootstrap refusal is typed (code + home +
    // message), so the process exit prints the machine code first — an
    // operator/consumer reads the KIND without parsing the sentence.
    session::Session::open_env().unwrap_or_else(|failure| {
        eprintln!("devai-ui: [{}] {}", failure.code, failure.message);
        std::process::exit(2);
    })
}

/// Сканер QR — только там, где есть камера (телефон). На десктопе плагин
/// отсутствует, поэтому возвращаем пустой плагин-заглушку: список плагинов
/// собирается одним выражением, и ветвление живёт здесь, а не в `run()`.
#[cfg(mobile)]
fn camera_scanner<R: tauri::Runtime>() -> tauri::plugin::TauriPlugin<R> {
    tauri_plugin_barcode_scanner::init()
}

#[cfg(not(mobile))]
fn camera_scanner<R: tauri::Runtime>() -> tauri::plugin::TauriPlugin<R> {
    tauri::plugin::Builder::new("barcode-scanner-missing").build()
}

/// The window's command surface: ONE platform door (`platform_call`), the
/// machine half, and the two places the window composes a display from a
/// single published read. There is no handler per operation — a new operation
/// on the server needs no build of this crate (REQ-SRV-04 AC4).
fn handlers() -> impl Fn(tauri::ipc::Invoke) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        // The ONE platform door: an operation by name, its declared args, the
        // server's answer. There is no command-per-operation list any more —
        // the phone's `POST /rpc` forwards the same `{op, args}` to the same
        // server, so neither surface can hold a second catalogue.
        commands::platform_call,
        // Machine half (REQ-SRV-05 AC4): facts about THIS process and THIS
        // machine, not platform data.
        commands::session_info,
        commands::stream_url,
        commands::registry_operations,
        commands::homes_set_enabled,
        commands::homes_activate,
        // Display composition over one published read.
        commands::artifact_content,
        commands::inbox_view,
        // LAN access from the phone (task 01a1be98): the door of the machine
        // that shares itself, not platform data.
        lan::commands::lan_status,
        lan::commands::lan_enable,
        lan::commands::lan_disable,
        lan::commands::lan_new_invite,
        lan::commands::lan_grant_invite,
        lan::commands::lan_disconnect,
        // The pairing handshake (task 01a1bf78): the app's OWN page asks what
        // to do with a scanned link and reports what the machine answered.
        // Window-local on purpose — the phone's `/rpc` door does not route
        // them, so a machine page can never repoint the app.
        lan::deeplink::pair_boot,
        commands::debug_note,
        lan::deeplink::pair_accept,
        lan::deeplink::pair_report,
    ]
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Провайдер подписей rustls выбираем ЯВНО и один раз: с выключенным
    // aws-lc (он не собирается под Android) rustls не умеет угадать провайдера
    // и паникует на первом TLS — так умирал LAN-сервер двери телефона.
    let _ = rustls::crypto::ring::default_provider().install_default();
    // The access state lives OUTSIDE the Tauri state object so the window
    // close hook and the HTTP server can share it (task 01a1be98).
    let control_home = session::resolve_control_home(&|k| std::env::var(k).ok());
    let lan = std::sync::Arc::new(lan::LanAccess::new(control_home.join("lan-access.json")));

    // Ratified Q4: the access OUTLIVES the window. While it is on, closing
    // the window only hides it and the process keeps serving; a second
    // launch hands «show» to the running instance instead of starting a
    // second server (see lan::instance). R2: «another instance runs» and
    // «the handoff socket could not be created» are different answers — the
    // first exits quietly, the second is visible and the window still opens.
    let instance = match lan::instance::acquire(control_home.join("ui-instance.sock")) {
        lan::InstanceAcquire::Acquired(guard) => Some(guard),
        lan::InstanceAcquire::AlreadyRunning => return,
        lan::InstanceAcquire::Unavailable(message) => {
            eprintln!("devai-ui: одиночный экземпляр недоступен: {message}");
            None
        }
    };

    let lan_for_close = lan.clone();
    tauri::Builder::default()
        .setup(move |app| {
            // На Android у процесса нет $HOME: цепочка DEVAI_HOME → ~/.devai
            // упирается в относительный путь, дом не открывается — и окно
            // закрывалось сразу после запуска (08.11, живой APK). Дом платформы
            // на телефоне живёт в каталоге данных приложения; десктоп не
            // затронут — там решение принимает своя цепочка.
            // Тот же каталог носит и запомненный дом приглашения (task
            // 01a1bf78): относительный путь на телефоне не записывается, и
            // «приложение помнит последний дом» (ratified Q4) осталось бы
            // словом без файла.
            #[cfg(mobile)]
            let (session, pairing_store) = {
                // Без env-мутаций: путь дома приходит явно (open_in_app_dir).
                let dir = app
                    .path()
                    .app_data_dir()
                    .unwrap_or_else(|_| std::path::PathBuf::from("."));
                let session =
                    session::Session::open_in_app_dir(dir.join("home")).unwrap_or_else(|failure| {
                        eprintln!("devai-ui: [{}] {}", failure.code, failure.message);
                        std::process::exit(2);
                    });
                (session, dir.join("phone-pairing.json"))
            };
            #[cfg(not(mobile))]
            let session = bootstrap();
            app.manage(commands::AppState {
                session: Mutex::new(session.info),
                lan: lan.clone(),
            });
            let handle = app.handle().clone();
            if let Some(guard) = instance {
                guard.spawn(handle.clone());
            }
            // The invitation link (task 01a1bf78): a scanned `devai://pair`
            // code brings the app's own page up, the page asks the machine one
            // question and the window opens the machine's page — the same
            // interface a browser gets (REQ-QRAPP-02). The page also notices a
            // revoked access by itself (REQ-QRAPP-05). Desktop has no pairing
            // state at all: its flow is untouched (REQ-QRAPP-08).
            #[cfg(mobile)]
            lan::deeplink::start(app.handle(), pairing_store);
            // Ratified Q1 «должен»: an access that was on at the last
            // shutdown comes back on this launch. The token is never
            // persisted — a fresh invitation is issued each time.
            #[cfg(not(mobile))]
            lan::restore_at_startup(handle, lan.clone());
            Ok(())
        })
        // Ratified Q4: with the access on, a close request hides the window
        // instead of ending the process. Closing with the access off keeps
        // the normal behaviour (the process exits).
        .on_window_event(move |window, event| {
            #[cfg(not(mobile))]
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if lan_for_close.is_on() {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        // Native folder picker for the homes registry (REQ-HOME-03, R1:
        // the operator lifted the "plugin out of cycle" justification —
        // the dialog is IN). Permission: `dialog:allow-open` in
        // capabilities/default.json; the frontend calls the plugin's own
        // JS API, never a data command (the api.ts door stays the only
        // path to platform data).
        .plugin(tauri_plugin_dialog::init())
        // Камера-сканер существует только на телефоне: у десктопной сборки
        // этой зависимости нет вовсе (crate `#![cfg(mobile)]`).
        .plugin(camera_scanner())
        // The `devai://pair` scheme (task 01a1bf78): Android hands the scanned
        // link to THIS app, and the plugin forwards it to Rust — no hand-edited
        // manifest and no second app in the middle (REQ-QRAPP-02).
        .plugin(tauri_plugin_deep_link::init())
        .invoke_handler(handlers())
        .run(tauri::generate_context!())
        .expect("devai-ui failed to run");
}
