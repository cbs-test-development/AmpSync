//! AmpSync desktop app: Tauri commands over `ampsync-core`, a one-at-a-time queue, the webview
//! sign-in flow, tray, update check and contributor list.

mod ai_clients;
mod commands;
mod contributors;
mod diskspace;
mod error;
mod link;
mod link_ipc;
mod link_setup;
mod links;
mod mcp_bridge;
mod mcp_entry;
mod notify;
mod paths;
mod progress;
mod purge;
mod queue;
mod relay;
mod signin;
mod splash;
mod startup;
#[cfg(windows)]
mod toast;
mod tray;
mod update;

use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, RwLock};

use ampsync_core::auth::{KeyringStore, SessionStore};
use ampsync_core::settings::Settings;
use tauri::{AppHandle, Emitter, Manager};

/// `owner/name` of the repository this build belongs to (empty when built without one, D12).
pub const REPO_SLUG: &str = env!("AMPSYNC_REPO_SLUG");

pub struct AppState {
    pub settings: RwLock<Settings>,
    pub store: Arc<dyn SessionStore>,
    pub signin: signin::SignInCoordinator,
    pub queue: queue::Queue,
    /// The browser link: the extension's connection and its stats (`link.rs`).
    pub link: link::Link,
    /// The MCP bridge's job progress and sign-in state (`mcp_bridge.rs`).
    pub mcp: mcp_bridge::McpState,
    pub update: Mutex<Option<update::UpdateInfo>>,
    pub quitting: AtomicBool,
    statuses: Mutex<BTreeMap<String, &'static str>>,
}

impl AppState {
    fn new(settings: Settings) -> Self {
        AppState {
            settings: RwLock::new(settings),
            store: Arc::new(KeyringStore::new()),
            signin: signin::SignInCoordinator::new(),
            queue: queue::Queue::new(),
            link: link::Link::new(link_setup::data_dir()),
            mcp: mcp_bridge::McpState::default(),
            update: Mutex::new(None),
            quitting: AtomicBool::new(false),
            statuses: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn settings(&self) -> Settings {
        self.settings.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn status_of(&self, host: &str) -> &'static str {
        self.statuses
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(host)
            .copied()
            .unwrap_or("unknown")
    }

    pub fn set_status(&self, app: &AppHandle, host: &str, status: &'static str) {
        self.statuses
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(host.to_string(), status);
        let _ = app.emit("sessions-changed", ());
    }

    pub fn forget_status(&self, app: &AppHandle, host: &str) {
        self.statuses
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(host);
        let _ = app.emit("sessions-changed", ());
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Started by a browser as the native-messaging host of the browser link: relay stdio to the
    // running app and exit. Like the purge modes below, before any window or single-instance
    // forwarding exists, so the browser starting it never disturbs the app.
    if let Some(origin) = relay::host_origin(std::env::args_os()) {
        std::process::exit(relay::run(&origin));
    }

    // Started by an AI assistant as its MCP server (`--mcp`): serve MCP on stdio, forwarding to the
    // running app or starting it in the tray. Also before any window or single-instance
    // forwarding, so it never disturbs a running app.
    if mcp_entry::is_mcp_mode(std::env::args_os()) {
        std::process::exit(mcp_entry::run());
    }

    // Uninstall / "remove all data" modes run before anything else exists: no window, no WebView
    // profile open, no single-instance forwarding to a running copy.
    if let Some(mode) = purge::mode_from_args(std::env::args_os()) {
        purge::run(mode);
        return;
    }

    let settings = Settings::load().unwrap_or_else(|e| {
        tracing::warn!("settings could not be read, using defaults: {e}");
        Settings::default()
    });

    // `--tray`: no window (the MCP entry point starts the app this way); the tray icon is the way in.
    let tray_start = mcp_entry::is_tray_launch(&std::env::args().collect::<Vec<_>>());

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            // A second `--tray` launch (an AI assistant making sure the app runs) must not pop the window.
            if !mcp_entry::is_tray_launch(&args) {
                tray::show_main(app);
            }
        }))
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .manage(AppState::new(settings))
        .invoke_handler(tauri::generate_handler![
            commands::resolve,
            commands::plan,
            commands::parse_link,
            diskspace::disk_space,
            commands::enqueue,
            commands::get_queue,
            commands::pause,
            commands::resume,
            commands::cancel,
            commands::retry,
            commands::clear_finished,
            commands::sessions,
            commands::check_sessions,
            commands::sign_in,
            commands::cancel_sign_in,
            commands::choose_sign_in,
            commands::pending_sign_in_choice,
            commands::sign_out,
            commands::get_settings,
            commands::set_settings,
            commands::mark_tour_seen,
            commands::app_info,
            commands::contributors,
            commands::get_update,
            commands::open_external,
            commands::close_decision,
            commands::known_hosts,
            commands::link_status,
            commands::link_prepare,
            commands::link_open_extensions,
            commands::link_reveal_folder,
            commands::link_save_zip,
            commands::link_test,
            commands::link_unlink,
            commands::link_dismiss_nudge,
            commands::purge_everything,
            splash::splash_info,
            splash::show_window,
            mcp_bridge::ai_approval_answer,
            mcp_bridge::ai_approval_pending,
            ai_clients::ai_clients_status,
            ai_clients::ai_client_connect,
            ai_clients::ai_client_disconnect,
            ai_clients::ai_settings_get,
            ai_clients::ai_settings_set,
        ])
        .on_window_event(tray::on_window_event)
        .setup(move |app| {
            let handle = app.handle().clone();
            progress::setup(&handle);
            tray::setup(&handle)?;
            notify::setup(&handle);
            if tray_start {
                // The window stays hidden until the user opens it from the tray: neither the
                // page's own request nor the fallback timer may show it.
                splash::mark_shown();
            } else {
                splash::spawn_fallback(handle.clone());
            }
            let state = app.state::<AppState>();
            state.queue.restore(&paths::queue_file());
            queue::spawn_runner(handle.clone());
            link::spawn(handle.clone());
            mcp_bridge::spawn_if_enabled(&handle);
            startup::spawn(handle.clone());
            update::spawn(handle);
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running AmpSync");
}
