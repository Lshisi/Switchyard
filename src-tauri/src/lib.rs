pub mod adapters;
pub mod commands;
pub mod core;
pub mod error;
pub mod models;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use tauri::{Emitter, Manager};
#[cfg(desktop)]
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    LogicalPosition, LogicalSize, PhysicalPosition, Rect, WindowEvent,
};

use crate::adapters::antigravity::credential::{
    default_gemini_dir, detect_active_antigravity_email_file_only,
};
use crate::adapters::codex::auth_store::{
    default_codex_home, detect_codex_active_mode, CodexActiveMode,
};
use crate::adapters::codex::gateway::{GatewayRuntime, SWITCHYARD_GATEWAY_PROVIDER_SLUG};
use crate::adapters::codex::oauth::{AccountRefreshGate, PendingOAuthLogin};
use crate::commands::{
    auto_refresh_stale_quotas, refresh_all_quotas_for_tray, refresh_gateway_routes, AppState,
    AutoRefreshScope, CoreState, AUTO_REFRESH_INTERACTIVE_STALE_SECS,
};
use crate::core::db::Database;
use crate::core::lan_sync::LanSyncRuntime;
use crate::core::usage::UsageScannerCache;
use crate::core::vault::LocalVault;
use crate::models::{AccountSummary, PlatformKind, QuotaGroupSummary};

#[cfg(desktop)]
const MAIN_TRAY_ID: &str = "main_tray";

#[cfg(desktop)]
pub const TRAY_POPOVER_LABEL: &str = "tray_popover";

#[cfg(desktop)]
pub const TRAY_POPOVER_WIDTH: f64 = 260.0;

#[cfg(desktop)]
static TRAY_REFRESHING: AtomicBool = AtomicBool::new(false);

#[cfg(desktop)]
static LAST_POPOVER_BLUR_HIDE_MS: AtomicU64 = AtomicU64::new(0);

#[cfg(desktop)]
fn now_unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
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
                    if provider_slug == SWITCHYARD_GATEWAY_PROVIDER_SLUG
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
                lan_runtime: LanSyncRuntime::default(),
                gateway_runtime,
                usage_cache: Arc::new(UsageScannerCache::default()),
            });

            if should_autostart_gateway {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    if let Some(st) = handle.try_state::<AppState>() {
                        let _ = st.gateway_runtime.ensure_started().await;
                    }
                });
            }

            #[cfg(desktop)]
            setup_tray(app)?;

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
                    LAST_POPOVER_BLUR_HIDE_MS.store(now_unix_millis(), Ordering::SeqCst);
                    let _ = window.hide();
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::bootstrap_app,
            commands::probe_environment,
            commands::get_vault_status,
            commands::list_accounts,
            commands::create_account,
            commands::set_account_enabled,
            commands::set_provider_enabled,
            commands::delete_account,
            commands::discover_local_codex_account,
            commands::start_codex_oauth_login,
            commands::cancel_codex_oauth_login,
            commands::refresh_codex_quota,
            commands::switch_codex_official_account,
            commands::restart_codex_desktop,
            commands::discover_local_antigravity_account,
            commands::refresh_antigravity_quota,
            commands::switch_antigravity_account,
            commands::open_antigravity_desktop,
            commands::get_account_notes,
            commands::save_account_notes,
            commands::compute_totp,
            commands::list_providers,
            commands::probe_provider_models,
            commands::create_provider,
            commands::update_provider,
            commands::delete_provider,
            commands::apply_codex_relay_mode,
            commands::apply_codex_provider,
            commands::sync_official_codex_models,
            commands::sync_provider_models,
            commands::probe_provider_connectivity,
            commands::test_codex_provider,
            commands::test_codex_official_account,
            commands::list_instances,
            commands::create_codex_instance,
            commands::launch_codex_instance,
            commands::sync_codex_instance_workspace,
            commands::stop_codex_instance,
            commands::delete_codex_instance,
            commands::list_models,
            commands::create_model,
            commands::update_model_preference,
            commands::reorder_models,
            commands::sync_codex_model_catalog,
            commands::snapshot_codex_config,
            commands::list_backups,
            commands::restore_backup,
            commands::get_settings,
            commands::save_settings,
            commands::list_operation_logs,
            commands::evaluate_codex_warmup_status,
            commands::run_codex_warmup_now,
            commands::suggest_import_dir,
            commands::preview_external_import,
            commands::commit_external_import,
            commands::get_lan_sync_status,
            commands::toggle_lan_sync_server,
            commands::generate_lan_pairing_code,
            commands::pair_lan_peer,
            commands::sync_with_lan_peer,
            commands::update_lan_peer_policy,
            commands::remove_lan_peer,
            commands::run_pelican_benchmark,
            commands::list_pelican_runs,
            commands::delete_pelican_run,
            commands::clear_pelican_runs,
            commands::open_main_window,
            commands::hide_tray_popover,
            commands::resize_tray_popover,
            commands::refresh_tray_quotas_now,
            commands::get_usage_summary,
            commands::get_app_version,
            commands::check_for_updates,
            commands::download_and_install_update,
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

#[cfg(desktop)]
pub fn show_main_window(app: &tauri::AppHandle) {
    hide_tray_popover_window(app);
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

#[cfg(desktop)]
pub fn hide_tray_popover_window(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window(TRAY_POPOVER_LABEL) {
        let _ = win.hide();
    }
}

#[cfg(desktop)]
pub fn resize_tray_popover_window(app: &tauri::AppHandle, height: f64) {
    if let Some(win) = app.get_webview_window(TRAY_POPOVER_LABEL) {
        let clamped_h = height.clamp(150.0, 360.0);
        let _ = win.set_size(LogicalSize::new(TRAY_POPOVER_WIDTH, clamped_h));
    }
}

#[cfg(desktop)]
fn toggle_tray_popover(app: &tauri::AppHandle, rect: Rect, click_pos: PhysicalPosition<f64>) {
    let Some(win) = app.get_webview_window(TRAY_POPOVER_LABEL) else {
        show_main_window(app);
        return;
    };

    // Guard against macOS blur-then-click race when clicking tray icon while popover is open
    let elapsed_since_blur =
        now_unix_millis().saturating_sub(LAST_POPOVER_BLUR_HIDE_MS.load(Ordering::SeqCst));
    if elapsed_since_blur < 250 {
        return;
    }

    if win.is_visible().unwrap_or(false) {
        let _ = win.hide();
        return;
    }

    let monitor = win
        .available_monitors()
        .ok()
        .and_then(|list| {
            list.into_iter().find(|m| {
                let p = m.position();
                let s = m.size();
                click_pos.x >= p.x as f64
                    && click_pos.x <= (p.x as f64 + s.width as f64)
                    && click_pos.y >= p.y as f64
                    && click_pos.y <= (p.y as f64 + s.height as f64)
            })
        })
        .or_else(|| win.current_monitor().ok().flatten())
        .or_else(|| win.primary_monitor().ok().flatten());

    let scale = monitor
        .as_ref()
        .map(|m| m.scale_factor())
        .or_else(|| win.scale_factor().ok())
        .unwrap_or(2.0);

    let (mon_x, mon_y, mon_w, mon_h) = monitor
        .as_ref()
        .map(|m| {
            let p = m.position().to_logical::<f64>(scale);
            let s = m.size().to_logical::<f64>(scale);
            (p.x, p.y, s.width, s.height)
        })
        .unwrap_or((0.0, 0.0, 1440.0, 900.0));

    let raw_icon_pos = rect.position.to_logical::<f64>(scale);
    let raw_icon_size = rect.size.to_logical::<f64>(scale);
    let (icon_x, icon_y, icon_w, icon_h) = if raw_icon_size.width > 0.0 && raw_icon_size.height > 0.0
    {
        (
            raw_icon_pos.x,
            raw_icon_pos.y,
            raw_icon_size.width,
            raw_icon_size.height,
        )
    } else {
        let p = click_pos.to_logical::<f64>(scale);
        (p.x - 12.0, p.y.min(28.0), 24.0, 24.0)
    };

    let (pop_w, pop_h) = win
        .outer_size()
        .ok()
        .map(|s| {
            let ls = s.to_logical::<f64>(scale);
            (ls.width.max(TRAY_POPOVER_WIDTH), ls.height.max(150.0))
        })
        .unwrap_or((TRAY_POPOVER_WIDTH, 240.0));

    let desired_x = icon_x + (icon_w / 2.0) - (pop_w / 2.0);
    let max_x = (mon_x + mon_w - pop_w - 8.0).max(mon_x + 8.0);
    let x = desired_x.clamp(mon_x + 8.0, max_x);

    let y = if icon_y > mon_y + mon_h / 2.0 {
        (icon_y - pop_h - 8.0).max(mon_y + 8.0)
    } else {
        icon_y + icon_h + 6.0
    };

    let _ = win.set_position(LogicalPosition::new(x, y));
    let _ = win.show();
    let _ = win.set_focus();
    let _ = app.emit("switchyard://tray-opened", ());

    // Magpie-aligned on-open stale check: silently refresh active Codex & Gemini quotas if > 60s old
    let handle = app.clone();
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

#[cfg(desktop)]
fn setup_tray(app: &mut tauri::App) -> tauri::Result<()> {
    let handle = app.handle();
    let menu = build_tray_context_menu(handle)?;
    let tooltip = build_tray_tooltip(handle);

    let mut builder = TrayIconBuilder::with_id(MAIN_TRAY_ID)
        .tooltip(&tooltip)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_main_window(app),
            "refresh_quotas" => {
                if TRAY_REFRESHING
                    .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
                {
                    let handle = app.clone();
                    tauri::async_runtime::spawn(async move {
                        refresh_all_quotas_for_tray(&handle).await;
                        TRAY_REFRESHING.store(false, Ordering::SeqCst);
                        refresh_tray_menu(&handle);
                    });
                }
            }
            "quit" => {
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                rect,
                position,
                ..
            } = event
            {
                toggle_tray_popover(tray.app_handle(), rect, position);
            }
        });

    #[cfg(target_os = "macos")]
    {
        if let Ok(tpl) =
            tauri::image::Image::from_bytes(include_bytes!("../icons/tray-template.png"))
        {
            builder = builder.icon_templated(tpl);
        } else if let Some(icon) = app.default_window_icon() {
            builder = builder.icon(icon.clone());
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(icon) = app.default_window_icon() {
            builder = builder.icon(icon.clone());
        }
    }

    builder.build(app)?;
    Ok(())
}

/// Refreshes tray hover tooltip and notifies both main window and tray popover of updated quotas.
#[cfg(desktop)]
pub fn refresh_tray_menu(app: &tauri::AppHandle) {
    if let Some(tray) = app.tray_by_id(MAIN_TRAY_ID) {
        let tooltip = build_tray_tooltip(app);
        let _ = tray.set_tooltip(Some(tooltip));
    }
    let _ = app.emit("switchyard://quotas-updated", ());
}

#[cfg(not(desktop))]
pub fn refresh_tray_menu(_app: &tauri::AppHandle) {}

#[cfg(desktop)]
fn build_tray_context_menu(app: &tauri::AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let show_item = MenuItem::with_id(app, "show", "打开 Switchyard", true, None::<&str>)?;
    let refresh_item =
        MenuItem::with_id(app, "refresh_quotas", "立即刷新额度", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, "quit", "退出 Switchyard", true, None::<&str>)?;
    Menu::with_items(app, &[&show_item, &refresh_item, &sep, &quit_item])
}

#[cfg(desktop)]
fn build_tray_tooltip(app: &tauri::AppHandle) -> String {
    let mut parts: Vec<String> = Vec::new();
    let Some(state) = app.try_state::<AppState>() else {
        return "Switchyard".to_owned();
    };
    let Ok(guard) = state.core.lock() else {
        return "Switchyard".to_owned();
    };
    let accounts = guard.db.list_accounts().unwrap_or_default();
    let cached_agy = guard.active_antigravity_identity.clone();
    drop(guard);

    let codex_accounts: Vec<&AccountSummary> = accounts
        .iter()
        .filter(|a| a.platform == PlatformKind::Codex)
        .collect();
    let agy_accounts: Vec<&AccountSummary> = accounts
        .iter()
        .filter(|a| a.platform == PlatformKind::AntigravityDesktop)
        .collect();

    let active_codex = match detect_codex_active_mode(&default_codex_home()) {
        CodexActiveMode::Official {
            canonical_identity: Some(cid),
            ..
        } => codex_accounts
            .iter()
            .copied()
            .find(|a| a.canonical_identity == cid),
        _ => codex_accounts
            .iter()
            .copied()
            .find(|a| a.enabled && a.has_oauth_credential),
    };
    if let Some(q) = active_codex.and_then(|a| a.quota.as_ref()) {
        let mut segs = Vec::new();
        if let Some(h5) = q.hourly_remaining_percent {
            segs.push(format!("5h {h5}%"));
        }
        if let Some(wk) = q.weekly_remaining_percent {
            segs.push(format!("周 {wk}%"));
        }
        if !segs.is_empty() {
            parts.push(format!("Codex {}", segs.join(" ")));
        }
    }

    let active_agy_cid =
        cached_agy.or_else(|| detect_active_antigravity_email_file_only(&default_gemini_dir()));
    let active_agy = active_agy_cid
        .as_deref()
        .and_then(|cid| {
            agy_accounts
                .iter()
                .copied()
                .find(|a| a.canonical_identity == cid)
        })
        .or_else(|| {
            agy_accounts
                .iter()
                .copied()
                .find(|a| a.enabled && a.has_oauth_credential)
        });
    if let Some(acc) = active_agy {
        if let Some(gp) = extract_gemini_tooltip_pct(&acc.quota_groups) {
            parts.push(format!("Gemini {gp}%"));
        }
    }

    if parts.is_empty() {
        "Switchyard".to_owned()
    } else {
        format!("Switchyard — {}", parts.join(" · "))
    }
}

#[cfg(desktop)]
fn extract_gemini_tooltip_pct(groups: &[QuotaGroupSummary]) -> Option<i32> {
    let mut gemini: Option<i32> = None;
    for g in groups {
        let lower = g.group_name.to_ascii_lowercase();
        if lower.contains("claude") || lower.contains("gpt") {
            continue;
        }
        if lower.contains("5h") || gemini.is_none() {
            gemini = Some(g.remaining_percent);
        }
    }
    gemini
}
