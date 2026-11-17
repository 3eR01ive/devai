//! devai-ui — the operator surface of devai, built on Tauri v2 (desktop + Android).
//!
//! Точка входа `run()` живёт в библиотеке, а не в бинаре: мобильной сборке Tauri
//! нужен lib-таргет с `mobile_entry_point` (без него `cargo tauri android build`
//! падает «no library targets found»). Бинарь `main.rs` — тонкая обёртка.
//!
//! Architecture (per the approved spec and the operator's ratified answers):
//!   * Rust process: opens the ACTIVE store-home as an OBSERVATION
//!     (`Api::open_observed`; the migrating bootstrap is used only for a
//!     home that does not exist yet — REQ-HOME-09) and holds the homes
//!     registry of the control home (REQ-HOME-01); publishes read-only
//!     Tauri commands, one per published registry operation (`commands.rs`).
//!     The webview has no other door to data — REQ-API-08 dogfood: no
//!     store access.
//!   * Frontend: Vue + TypeScript (OQ-UI-2, operator's override), served
//!     from `frontend/dist` (built by Vite before `cargo build`).
//!   * The API is an in-process library (OQ-1 ratified); no daemon exists
//!     in v1, so the commands call `devai-api` directly.
//!   * Read-only for domain data (OQ-UI-6): answering questions, approvals
//!     and every other gate action stay in the CLI. Homes-registry
//!     management (add/enable/activate) is the allowed platform plane
//!     whose single write target is the registry file of the control home
//!     (REQ-HOME-06); a broken home is no longer a startup death — the
//!     window opens, the home renders unavailable with its path (REQ-HOME-07
//!     replaces the old exit-2-on-bad-home behavior for observed homes).

mod commands;
mod lan;
mod session;

use std::sync::Mutex;
use tauri::Manager;

/// REQ-UI-01 + REQ-HOME-02: resolve the launch home through the unchanged
/// ratified chain (DEVAI_HOME, else ~/.devai) and auto-register it in the
/// homes registry. The session then opens the STORED ACTIVE home as an
/// OBSERVATION (`Api::open_observed` — read-only, no migration ladder, no
/// `user_version` bump); the migrating `Api::open` is used for exactly one
/// case, a home that carries no store yet (first launch, REQ-HOME-09).
fn bootstrap() -> session::Session {
    // A stored active home that cannot be opened degrades the session to
    // control-home observation with a typed cause in the status bar
    // (REQ-HOME-07), never a silent re-assignment; only an unopenable
    // CONTROL home is a startup error.
    // R3 quality return: the bootstrap refusal is typed (code + home +
    // message), so the process exit prints the machine code first — an
    // operator/consumer reads the KIND without parsing the sentence.
    session::Session::open_env().unwrap_or_else(|failure| {
        eprintln!("devai-ui: [{}] {}", failure.code, failure.message);
        std::process::exit(2);
    })
}

/// The read-only command surface: one handler per published registry
/// operation plus the homes-registry plane (REQ-HOME-05).
fn handlers() -> impl Fn(tauri::ipc::Invoke) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        commands::session_info,
        commands::registry_operations,
        commands::homes_list,
        commands::homes_add,
        commands::homes_set_enabled,
        commands::homes_activate,
        commands::projects_all,
        commands::tasks_all,
        commands::projects_list,
        commands::projects_get,
        commands::tasks_list,
        commands::task_get,
        commands::task_status,
        commands::task_signature,
        commands::task_approve,
        commands::task_reject,
        commands::task_accept,
        commands::task_return,
        commands::task_unreturn,
        commands::task_run,
        commands::task_progress,
        commands::task_dependencies,
        commands::task_report,
        commands::task_events,
        commands::task_decisions,
        commands::task_active,
        commands::task_workspace_changes,
        commands::task_workspace_diff,
        commands::task_workspace_diff_full,
        commands::artifacts_list,
        commands::artifact_content,
        commands::questions_list,
        commands::question_answer,
        commands::task_cancel,
        commands::task_resume,
        commands::task_new,
        commands::task_start,
        commands::task_rewind,
        commands::task_restate,
        commands::agent_statuses,
        commands::executions_list,
        commands::execution_cancel,
        commands::evaluation_rules,
        commands::task_usage,
        commands::usage_summary,
        commands::usage_overview,
        commands::exec_transcript,
        commands::exec_continue,
        commands::usage_limits,
        commands::usage_budget_set,
        commands::execution_get,
        commands::workspace_live,
        commands::workspace_live_diff,
        commands::task_merge,
        commands::source_slice,
        commands::execution_liveness,
        commands::inbox_view,
        commands::model_snapshot,
        commands::model_probe,
        commands::model_switch,
        // LAN access from the phone (task 01a1be98): the same window-facing
        // state machine the HTTP surface reads. The controls live with the
        // phone plane (`lan::commands`), which owns their registration and
        // their dispatch in ONE catalogue.
        lan::commands::lan_status,
        lan::commands::lan_enable,
        lan::commands::lan_disable,
        lan::commands::lan_new_invite,
        lan::commands::lan_disconnect,
        commands::model_bundle_handle,
        commands::model_bundle_check,
        commands::model_bundle_create,
        commands::model_bundle_update,
        commands::model_bundle_delete,
        // The pairing handshake (task 01a1bf78): the app's OWN page asks what
        // to do with a scanned link and reports what the machine answered.
        // Window-local on purpose — the phone's `/rpc` door does not route
        // them, so a machine page can never repoint the app.
        lan::deeplink::pair_boot,
        lan::deeplink::pair_report,
    ]
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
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
                api: Mutex::new(session.api),
                homes: Mutex::new(session.homes),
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
        // The `devai://pair` scheme (task 01a1bf78): Android hands the scanned
        // link to THIS app, and the plugin forwards it to Rust — no hand-edited
        // manifest and no second app in the middle (REQ-QRAPP-02).
        .plugin(tauri_plugin_deep_link::init())
        .invoke_handler(handlers())
        .run(tauri::generate_context!())
        .expect("devai-ui failed to run");
}
