pub mod adapters;
pub mod commands;
pub mod core;
pub mod error;
pub mod models;
pub mod tray;

use std::sync::{Arc, Mutex};

use tauri::Manager;
#[cfg(desktop)]
use tauri::WindowEvent;

use crate::adapters::antigravity::oauth::PendingAntigravityOAuth;
use crate::adapters::codex::auth_store::{
    default_codex_home, detect_codex_active_mode, CodexActiveMode,
};
use crate::adapters::codex::gateway::{is_switchyard_gateway_slug, GatewayRuntime};
use crate::adapters::codex::oauth::{AccountRefreshGate, PendingOAuthLogin};
use crate::commands::{
    auto_refresh_stale_quotas, refresh_gateway_routes, AppState, AutoRefreshScope, CoreState,
    AUTO_REFRESH_INTERACTIVE_STALE_SECS,
};
use crate::core::db::Database;
use crate::core::lan_sync::LanSyncRuntime;
use crate::core::library::mcp_check::McpHealthRuntime;
use crate::core::usage::UsageScannerCache;
use crate::core::vault::LocalVault;

#[cfg(desktop)]
pub use crate::tray::{
    hide_tray_popover_window, refresh_tray_menu, resize_tray_popover_window, show_main_window,
    TRAY_POPOVER_LABEL,
};
#[cfg(not(desktop))]
pub use crate::tray::refresh_tray_menu;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut builder = tauri::Builder::default();
    #[cfg(desktop)]
    {
        // Must be registered first so a duplicate launch wakes the existing instance
        // (even when hidden in the tray) before opening SQLite or binding local ports.
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main_window(app);
        }));
    }

    let app = builder
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let app_data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&app_data_dir)?;

            let db_path = app_data_dir.join("switchyard.sqlite");
            let db = Database::open(&db_path)?;
            let device_id = db.get_or_create_device_id()?;
            let settings = db.get_settings()?;
            let vault = LocalVault::open(&app_data_dir, settings.use_os_keyring_for_master_key)?;
            let _ = db.append_log(
                "system",
                &vault.status().key_backend,
                "app_startup",
                "ok",
                None,
            );

            let gateway_runtime = GatewayRuntime::default();
            let _ = refresh_gateway_routes(&db, &vault, &gateway_runtime);

            let should_autostart_gateway = matches!(
                detect_codex_active_mode(&default_codex_home()),
                CodexActiveMode::Provider { provider_slug }
                    if is_switchyard_gateway_slug(&provider_slug)
            );

            app.manage(AppState {
                core: Mutex::new(CoreState {
                    app_data_dir,
                    device_id,
                    db,
                    vault,
                    active_antigravity_identity: None,
                }),
                refresh_gate: AccountRefreshGate::default(),
                pending_oauth: PendingOAuthLogin::default(),
                pending_agy_oauth: PendingAntigravityOAuth::default(),
                lan_runtime: LanSyncRuntime::default(),
                gateway_runtime,
                usage_cache: Arc::new(UsageScannerCache::default()),
                mcp_health_runtime: Arc::new(McpHealthRuntime::default()),
            });

            if should_autostart_gateway {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    if let Some(st) = handle.try_state::<AppState>() {
                        let _ = st.gateway_runtime.ensure_started().await;
                    }
                });
            }

            // Quietly hydrate active Antigravity Desktop identity on startup via official `agy login --status`
            // so macOS & Windows tray tooltips/popovers reflect the live account without Keychain prompts.
            {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    if let Ok(email) =
                        crate::adapters::antigravity::oauth::local_login_email().await
                    {
                        let canonical = email.as_deref().map(|s| s.trim().to_ascii_lowercase());
                        let changed = handle
                            .try_state::<AppState>()
                            .and_then(|st| st.core.lock().ok().map(|mut guard| {
                                if guard.active_antigravity_identity != canonical {
                                    guard.active_antigravity_identity = canonical;
                                    true
                                } else {
                                    false
                                }
                            }))
                            .unwrap_or(false);
                        if changed {
                            refresh_tray_menu(&handle);
                        }
                    }
                });
            }

            #[cfg(desktop)]
            {
                if let Some(main_win) = app.get_webview_window("main") {
                    #[cfg(target_os = "windows")]
                    {
                        // Strip native title bar on Windows so the custom header isn't duplicated.
                        // Tao keeps WS_THICKFRAME + undecorated shadow for resize borders & Aero Snap.
                        let _ = main_win.set_decorations(false);
                        let _ = main_win.set_size(tauri::LogicalSize::new(720.0, 520.0));
                    }
                    let _ = main_win.center();
                    let _ = main_win.show();
                    let _ = main_win.set_focus();
                }
                tray::setup_tray(app)?;
            }

            crate::core::scheduler::spawn_background_scheduler(app.handle().clone());

            Ok(())
        })
        .on_window_event(|window, event| {
            #[cfg(desktop)]
            match (window.label(), event) {
                ("main", WindowEvent::CloseRequested { api, .. }) => {
                    let keep_in_tray = window
                        .try_state::<AppState>()
                        .and_then(|state| {
                            state
                                .core
                                .lock()
                                .ok()
                                .and_then(|guard| guard.db.get_settings().ok())
                        })
                        .map(|s| s.close_to_tray)
                        .unwrap_or(true);
                    if keep_in_tray {
                        api.prevent_close();
                        let _ = window.hide();
                    }
                }
                ("main", WindowEvent::Focused(true)) => {
                    let handle = window.app_handle().clone();
                    tauri::async_runtime::spawn(async move {
                        auto_refresh_stale_quotas(
                            &handle,
                            AutoRefreshScope::ActiveOnly {
                                max_age_secs: AUTO_REFRESH_INTERACTIVE_STALE_SECS,
                            },
                        )
                        .await;
                    });
                }
                (label, WindowEvent::CloseRequested { api, .. })
                    if label == TRAY_POPOVER_LABEL =>
                {
                    api.prevent_close();
                    let _ = window.hide();
                }
                (label, WindowEvent::Focused(false))
                    if label == TRAY_POPOVER_LABEL && window.is_visible().unwrap_or(false) =>
                {
                    tray::mark_popover_blur_hidden();
                    hide_tray_popover_window(window.app_handle());
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::system::bootstrap_app,
            commands::system::probe_environment,
            commands::system::get_vault_status,
            commands::accounts::list_accounts,
            commands::accounts::create_account,
            commands::accounts::set_account_enabled,
            commands::providers::set_provider_enabled,
            commands::accounts::logout_account,
            commands::accounts::delete_account,
            commands::accounts::discover_local_codex_account,
            commands::oauth::open_url_in_incognito,
            commands::oauth::prepare_codex_oauth_login,
            commands::oauth::submit_codex_oauth_callback,
            commands::oauth::cancel_codex_oauth_login,
            commands::accounts::refresh_codex_quota,
            commands::accounts::switch_codex_official_account,
            commands::accounts::restart_codex_desktop,
            commands::accounts::discover_local_antigravity_account,
            commands::oauth::antigravity_local_login_email,
            commands::oauth::prepare_antigravity_oauth_login,
            commands::oauth::submit_antigravity_oauth_callback,
            commands::oauth::cancel_antigravity_oauth_login,
            commands::accounts::refresh_antigravity_quota,
            commands::accounts::switch_antigravity_account,
            commands::accounts::open_antigravity_desktop,
            commands::accounts::get_account_notes,
            commands::accounts::save_account_notes,
            commands::accounts::compute_totp,
            commands::providers::list_providers,
            commands::providers::probe_provider_models,
            commands::providers::create_provider,
            commands::providers::update_provider,
            commands::providers::delete_provider,
            commands::providers::apply_codex_relay_mode,
            commands::providers::apply_codex_provider,
            commands::providers::sync_official_codex_models,
            commands::providers::sync_provider_models,
            commands::providers::probe_provider_connectivity,
            commands::providers::test_codex_provider,
            commands::providers::test_codex_official_account,
            commands::instances::list_instances,
            commands::instances::create_codex_instance,
            commands::instances::launch_codex_instance,
            commands::instances::sync_codex_instance_workspace,
            commands::instances::stop_codex_instance,
            commands::instances::delete_codex_instance,
            commands::models::list_models,
            commands::models::create_model,
            commands::models::update_model_preference,
            commands::models::reorder_models,
            commands::models::sync_codex_model_catalog,
            commands::system::snapshot_codex_config,
            commands::system::list_backups,
            commands::system::restore_backup,
            commands::system::get_settings,
            commands::system::save_settings,
            commands::system::list_operation_logs,
            commands::warmup::evaluate_codex_warmup_status,
            commands::warmup::run_codex_warmup_now,
            commands::warmup::evaluate_antigravity_warmup_status,
            commands::warmup::run_antigravity_warmup_now,
            commands::system::suggest_import_dir,
            commands::system::preview_external_import,
            commands::system::commit_external_import,
            commands::lan_sync::get_lan_sync_status,
            commands::lan_sync::toggle_lan_sync_server,
            commands::lan_sync::generate_lan_pairing_code,
            commands::lan_sync::pair_lan_peer,
            commands::lan_sync::sync_with_lan_peer,
            commands::lan_sync::update_lan_peer_policy,
            commands::lan_sync::remove_lan_peer,
            commands::pelican::run_pelican_benchmark,
            commands::pelican::list_pelican_runs,
            commands::pelican::delete_pelican_run,
            commands::pelican::clear_pelican_runs,
            commands::tray::open_main_window,
            commands::tray::hide_tray_popover,
            commands::tray::resize_tray_popover,
            commands::tray::refresh_tray_quotas_now,
            commands::usage::get_usage_summary,
            commands::updater::get_app_version,
            commands::updater::check_for_updates,
            commands::updater::download_and_install_update,
            commands::antigravity_cli::get_agy_cli_status,
            commands::antigravity_cli::start_agy_cli_install,
            commands::antigravity_cli::cancel_agy_cli_install,
            commands::library::get_library_overview,
            commands::library::get_mcp_server_detail,
            commands::library::parse_mcp_json,
            commands::library::save_mcp_server,
            commands::library::toggle_mcp_server_enabled,
            commands::library::set_mcp_server_agents,
            commands::library::delete_mcp_server,
            commands::library::scan_agent_mcp_servers,
            commands::library::adopt_agent_mcp_servers,
            commands::library::check_mcp_server_health,
            commands::library::check_all_mcp_servers_health,
            commands::library::scan_agent_skills,
            commands::library::adopt_agent_skills,
            commands::library::preview_local_skill_source,
            commands::library::import_skills_from_local,
            commands::library::preview_github_skill_source,
            commands::library::import_skills_from_github,
            commands::library::toggle_skill_enabled,
            commands::library::set_skill_agents,
            commands::library::update_skill_note,
            commands::library::delete_skill,
            commands::library::add_library_project,
            commands::library::remove_library_project,
            commands::library::set_project_mcp_binding,
            commands::library::set_project_skill_binding,
            commands::library::sync_library_all,
            commands::library::open_path_in_file_manager,
            commands::library::pick_directory,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Switchyard Tauri application");

    app.run(|app_handle, event| {
        #[cfg(target_os = "macos")]
        if let tauri::RunEvent::Reopen { .. } = event {
            let main_visible = app_handle
                .get_webview_window("main")
                .is_some_and(|w| w.is_visible().unwrap_or(false));
            if !main_visible {
                show_main_window(app_handle);
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (app_handle, event);
    });
}
