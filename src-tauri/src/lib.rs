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
    PhysicalPosition, Rect, WindowEvent,
};
#[cfg(all(desktop, not(target_os = "macos")))]
use tauri::LogicalSize;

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

#[cfg(target_os = "macos")]
pub const TRAY_POPOVER_WIDTH: f64 = 260.0;
#[cfg(not(target_os = "macos"))]
pub const TRAY_POPOVER_WIDTH: f64 = 280.0;

#[cfg(target_os = "macos")]
const TRAY_POPOVER_MIN_HEIGHT: f64 = 150.0;
#[cfg(target_os = "macos")]
const TRAY_POPOVER_MAX_HEIGHT: f64 = 360.0;
#[cfg(not(target_os = "macos"))]
const TRAY_POPOVER_MIN_HEIGHT: f64 = 170.0;
#[cfg(not(target_os = "macos"))]
const TRAY_POPOVER_MAX_HEIGHT: f64 = 380.0;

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
                    hide_tray_popover_window(window.app_handle());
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
            commands::get_agy_cli_status,
            commands::start_agy_cli_install,
            commands::cancel_agy_cli_install,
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
    #[cfg(target_os = "macos")]
    macos_tray::remove_dismiss_monitors(app);

    if let Some(win) = app.get_webview_window(TRAY_POPOVER_LABEL) {
        let _ = win.hide();
    }
}

#[cfg(desktop)]
pub fn resize_tray_popover_window(app: &tauri::AppHandle, height: f64) {
    let clamped_h = height.clamp(TRAY_POPOVER_MIN_HEIGHT, TRAY_POPOVER_MAX_HEIGHT);
    #[cfg(target_os = "macos")]
    {
        macos_tray::resize_popover_anchored_top(app, TRAY_POPOVER_WIDTH, clamped_h);
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(win) = app.get_webview_window(TRAY_POPOVER_LABEL) {
            let _ = win.set_size(LogicalSize::new(TRAY_POPOVER_WIDTH, clamped_h));
        }
    }
}

#[cfg(desktop)]
fn configure_tray_popover_window(app: &tauri::AppHandle) {
    let Some(win) = app.get_webview_window(TRAY_POPOVER_LABEL) else {
        return;
    };

    #[cfg(target_os = "macos")]
    {
        let _ = win.set_shadow(true);
        let _ = win.set_visible_on_all_workspaces(true);
        macos_tray::configure_popover_window(&win);
    }

    #[cfg(target_os = "windows")]
    {
        let _ = win.set_shadow(false);
        let _ = win.set_size(LogicalSize::new(TRAY_POPOVER_WIDTH, 260.0));
        if let Ok(hwnd) = win.hwnd() {
            use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
            const DWMWA_WINDOW_CORNER_PREFERENCE: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(33);
            const DWMWCP_DONOTROUND: u32 = 1;
            const DWMWA_BORDER_COLOR: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(34);
            const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;
            // SAFETY: `hwnd` is a valid top-level Win32 window handle; DWM safely returns an
            // error on Windows 10 where these Windows 11 attributes are unsupported.
            unsafe {
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_BORDER_COLOR,
                    std::ptr::from_ref(&DWMWA_COLOR_NONE).cast(),
                    std::mem::size_of::<u32>() as u32,
                );
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    std::ptr::from_ref(&DWMWCP_DONOTROUND).cast(),
                    std::mem::size_of::<u32>() as u32,
                );
            }
        }
    }
}

#[cfg(desktop)]
fn spawn_tray_open_stale_refresh(app: &tauri::AppHandle) {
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

#[cfg(target_os = "macos")]
mod macos_tray {
    use std::cell::RefCell;
    use std::ptr::NonNull;
    use std::sync::atomic::Ordering;

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{
        NSEvent, NSEventMask, NSPopUpMenuWindowLevel, NSScreen, NSWindow,
        NSWindowCollectionBehavior,
    };
    use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};
    use tauri::{Emitter, LogicalPosition, Manager, PhysicalPosition, Rect};

    use super::{
        hide_tray_popover_window, now_unix_millis, show_main_window, spawn_tray_open_stale_refresh,
        LAST_POPOVER_BLUR_HIDE_MS, TRAY_POPOVER_LABEL, TRAY_POPOVER_WIDTH,
    };

    struct DismissMonitors {
        global: Option<Retained<AnyObject>>,
        local: Option<Retained<AnyObject>>,
    }

    thread_local! {
        static DISMISS_MONITORS: RefCell<Option<DismissMonitors>> = const { RefCell::new(None) };
    }

    fn point_in_rect(pt: NSPoint, rect: NSRect, pad: f64) -> bool {
        pt.x >= rect.origin.x - pad
            && pt.x <= rect.origin.x + rect.size.width + pad
            && pt.y >= rect.origin.y - pad
            && pt.y <= rect.origin.y + rect.size.height + pad
    }

    pub fn configure_popover_window(win: &tauri::WebviewWindow) {
        let Ok(raw) = win.ns_window() else { return };
        if raw.is_null() {
            return;
        }
        // SAFETY: `raw` is a valid `NSWindow` pointer owned by Tauri on the main thread.
        let ns_win: &NSWindow = unsafe { &*raw.cast::<NSWindow>() };
        ns_win.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        ns_win.setLevel(NSPopUpMenuWindowLevel);
        ns_win.setHidesOnDeactivate(false);
    }

    pub fn resize_popover_anchored_top(app: &tauri::AppHandle, width: f64, height: f64) {
        let handle = app.clone();
        let apply = move || {
            let Some(win) = handle.get_webview_window(TRAY_POPOVER_LABEL) else {
                return;
            };
            let Ok(raw) = win.ns_window() else { return };
            if raw.is_null() {
                return;
            }
            // SAFETY: Called on main thread with Tauri's valid `NSWindow` handle.
            let ns_win: &NSWindow = unsafe { &*raw.cast::<NSWindow>() };
            let cur = ns_win.frame();
            let top = cur.origin.y + cur.size.height;
            let next = NSRect::new(
                NSPoint::new(cur.origin.x, top - height),
                NSSize::new(width, height),
            );
            ns_win.setFrame_display(next, true);
        };

        if MainThreadMarker::new().is_some() {
            apply();
        } else {
            let _ = app.run_on_main_thread(apply);
        }
    }

    fn remove_monitors_on_main() {
        DISMISS_MONITORS.with(|slot| {
            if let Some(monitors) = slot.borrow_mut().take() {
                // SAFETY: Monitor objects were created by `NSEvent::add*MonitorForEventsMatchingMask_handler`.
                unsafe {
                    if let Some(m) = monitors.global {
                        NSEvent::removeMonitor(&m);
                    }
                    if let Some(m) = monitors.local {
                        NSEvent::removeMonitor(&m);
                    }
                }
            }
        });
    }

    pub fn remove_dismiss_monitors(app: &tauri::AppHandle) {
        if MainThreadMarker::new().is_some() {
            remove_monitors_on_main();
        } else {
            let _ = app.run_on_main_thread(remove_monitors_on_main);
        }
    }

    fn install_dismiss_monitors(
        app: &tauri::AppHandle,
        tray_cocoa_rect: NSRect,
        screen_cocoa_frame: NSRect,
    ) {
        remove_monitors_on_main();

        let mask = NSEventMask::LeftMouseDown
            | NSEventMask::RightMouseDown
            | NSEventMask::OtherMouseDown;

        let app_global = app.clone();
        let global_block = RcBlock::new(move |_event: NonNull<NSEvent>| {
            let mouse = NSEvent::mouseLocation();
            if point_in_rect(mouse, tray_cocoa_rect, 6.0) {
                return;
            }
            if let Some(win) = app_global.get_webview_window(TRAY_POPOVER_LABEL) {
                if let Ok(raw) = win.ns_window() {
                    if !raw.is_null() {
                        // SAFETY: Main thread callback with valid `NSWindow`.
                        let ns_win: &NSWindow = unsafe { &*raw.cast::<NSWindow>() };
                        if point_in_rect(mouse, ns_win.frame(), 0.0) {
                            return;
                        }
                    }
                }
            }
            // Only record blur-debounce when the click is on the same display, so clicking the
            // tray icon on another display immediately opens the popover there.
            if point_in_rect(mouse, screen_cocoa_frame, 2.0) {
                LAST_POPOVER_BLUR_HIDE_MS.store(now_unix_millis(), Ordering::SeqCst);
            }
            hide_tray_popover_window(&app_global);
        });
        let global = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(mask, &global_block);

        let app_local = app.clone();
        let local_block = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
            let mouse = NSEvent::mouseLocation();
            if point_in_rect(mouse, tray_cocoa_rect, 6.0) {
                return event.as_ptr();
            }
            let inside_popover = app_local
                .get_webview_window(TRAY_POPOVER_LABEL)
                .and_then(|win| win.ns_window().ok())
                .filter(|raw| !raw.is_null())
                .is_some_and(|raw| {
                    // SAFETY: Main thread callback with valid `NSWindow`.
                    let ns_win: &NSWindow = unsafe { &*raw.cast::<NSWindow>() };
                    point_in_rect(mouse, ns_win.frame(), 0.0)
                });
            if !inside_popover {
                if point_in_rect(mouse, screen_cocoa_frame, 2.0) {
                    LAST_POPOVER_BLUR_HIDE_MS.store(now_unix_millis(), Ordering::SeqCst);
                }
                hide_tray_popover_window(&app_local);
            }
            event.as_ptr()
        });
        // SAFETY: `local_block` always returns the original valid `NSEvent` pointer unchanged.
        let local =
            unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &local_block) };

        DISMISS_MONITORS.with(|slot| {
            *slot.borrow_mut() = Some(DismissMonitors { global, local });
        });
    }

    pub fn toggle_tray_popover(
        app: &tauri::AppHandle,
        rect: Rect,
        _click_pos: PhysicalPosition<f64>,
    ) {
        let Some(win) = app.get_webview_window(TRAY_POPOVER_LABEL) else {
            show_main_window(app);
            return;
        };

        let elapsed_since_blur =
            now_unix_millis().saturating_sub(LAST_POPOVER_BLUR_HIDE_MS.load(Ordering::SeqCst));
        if elapsed_since_blur < 250 {
            return;
        }

        let Some(mtm) = MainThreadMarker::new() else {
            let app_clone = app.clone();
            let _ = app.run_on_main_thread(move || {
                toggle_tray_popover(&app_clone, rect, _click_pos);
            });
            return;
        };

        let mouse_cocoa = NSEvent::mouseLocation();
        let screens = NSScreen::screens(mtm);
        let primary_h = screens
            .firstObject()
            .map(|s| s.frame().size.height)
            .unwrap_or(900.0);

        let clicked_screen = screens
            .iter()
            .find(|s| point_in_rect(mouse_cocoa, s.frame(), 2.0))
            .or_else(|| NSScreen::mainScreen(mtm))
            .or_else(|| screens.firstObject());

        let (scr_frame, vis_frame, screen_scale) = clicked_screen
            .as_ref()
            .map(|s| (s.frame(), s.visibleFrame(), s.backingScaleFactor()))
            .unwrap_or((
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1440.0, 900.0)),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1440.0, 875.0)),
                2.0,
            ));

        let Ok(raw) = win.ns_window() else { return };
        if raw.is_null() {
            return;
        }
        // SAFETY: `raw` is Tauri's valid `NSWindow` pointer on the main thread.
        let ns_win: &NSWindow = unsafe { &*raw.cast::<NSWindow>() };

        // If already visible on the SAME screen, clicking the tray icon toggles it closed;
        // if visible on a DIFFERENT screen, relocate it cleanly to the newly clicked screen.
        if ns_win.isVisible() {
            let cur = ns_win.frame();
            let center = NSPoint::new(
                cur.origin.x + cur.size.width / 2.0,
                cur.origin.y + cur.size.height / 2.0,
            );
            if point_in_rect(center, scr_frame, 2.0) {
                hide_tray_popover_window(app);
                return;
            }
        }

        // Convert Cocoa bottom-left screen frames into top-left logical coordinates.
        let scr_x = scr_frame.origin.x;
        let scr_y = primary_h - (scr_frame.origin.y + scr_frame.size.height);
        let scr_w = scr_frame.size.width;
        let scr_h = scr_frame.size.height;

        let vis_x = vis_frame.origin.x;
        let vis_y = primary_h - (vis_frame.origin.y + vis_frame.size.height);
        let vis_w = vis_frame.size.width;
        let vis_h = vis_frame.size.height;

        let raw_icon_pos = rect.position.to_logical::<f64>(screen_scale);
        let raw_icon_size = rect.size.to_logical::<f64>(screen_scale);
        let icon_on_clicked_screen = raw_icon_size.width > 0.0
            && raw_icon_size.height > 0.0
            && raw_icon_pos.x >= scr_x - 32.0
            && raw_icon_pos.x <= scr_x + scr_w + 32.0
            && raw_icon_pos.y >= scr_y - 32.0
            && raw_icon_pos.y <= scr_y + scr_h + 32.0;

        let (icon_x, icon_y, icon_w, icon_h) = if icon_on_clicked_screen {
            (
                raw_icon_pos.x,
                raw_icon_pos.y,
                raw_icon_size.width,
                raw_icon_size.height,
            )
        } else {
            let mouse_top_y = primary_h - mouse_cocoa.y;
            let bar_h = (vis_y - scr_y).clamp(24.0, 44.0);
            (
                mouse_cocoa.x - 12.0,
                mouse_top_y.clamp(scr_y, scr_y + bar_h) - 12.0,
                24.0,
                24.0,
            )
        };

        let cur_frame = ns_win.frame();
        let pop_w = cur_frame.size.width.max(TRAY_POPOVER_WIDTH);
        let pop_h = cur_frame.size.height.max(150.0);

        let desired_x = icon_x + (icon_w / 2.0) - (pop_w / 2.0);
        let max_x = (vis_x + vis_w - pop_w - 8.0).max(vis_x + 8.0);
        let x = desired_x.clamp(vis_x + 8.0, max_x);

        let min_y = vis_y.max(scr_y + 24.0) + 4.0;
        let raw_y = (icon_y + icon_h + 6.0).max(min_y);
        let max_y = (vis_y + vis_h - pop_h - 8.0).max(min_y);
        let y = raw_y.min(max_y);

        // Re-assert all-spaces + fullscreen-auxiliary behavior & popup window level before ordering
        // front, and use `orderFrontRegardless` (not `set_focus` / `activateIgnoringOtherApps`)
        // so macOS never switches away from a full-screen app or secondary Space.
        configure_popover_window(&win);
        let _ = win.set_position(LogicalPosition::new(x, y));
        ns_win.orderFrontRegardless();

        let tray_cocoa_rect = NSRect::new(
            NSPoint::new(icon_x, primary_h - (icon_y + icon_h)),
            NSSize::new(icon_w, icon_h),
        );
        install_dismiss_monitors(app, tray_cocoa_rect, scr_frame);

        let _ = app.emit("switchyard://tray-opened", ());
        spawn_tray_open_stale_refresh(app);
    }
}

#[cfg(all(desktop, not(target_os = "macos")))]
fn toggle_tray_popover(app: &tauri::AppHandle, rect: Rect, click_pos: PhysicalPosition<f64>) {
    let Some(win) = app.get_webview_window(TRAY_POPOVER_LABEL) else {
        show_main_window(app);
        return;
    };

    // Guard against blur-then-click race when clicking tray icon while popover is open
    let elapsed_since_blur =
        now_unix_millis().saturating_sub(LAST_POPOVER_BLUR_HIDE_MS.load(Ordering::SeqCst));
    if elapsed_since_blur < 250 {
        return;
    }

    if win.is_visible().unwrap_or(false) {
        hide_tray_popover_window(app);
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
        .unwrap_or(1.0);

    let (mon_x, mon_y, mon_w, mon_h) = monitor
        .as_ref()
        .map(|m| {
            let p = m.position();
            let s = m.size();
            (p.x as f64, p.y as f64, s.width as f64, s.height as f64)
        })
        .unwrap_or((0.0, 0.0, 1920.0, 1080.0));

    let raw_icon_pos = rect.position.to_physical::<f64>(scale);
    let raw_icon_size = rect.size.to_physical::<f64>(scale);
    let (icon_x, icon_y, icon_w, icon_h) = if raw_icon_size.width > 0.0 && raw_icon_size.height > 0.0
    {
        (
            raw_icon_pos.x,
            raw_icon_pos.y,
            raw_icon_size.width,
            raw_icon_size.height,
        )
    } else {
        let half = 12.0 * scale;
        (click_pos.x - half, click_pos.y - half, half * 2.0, half * 2.0)
    };

    let win_scale = win.scale_factor().unwrap_or(scale);
    let (pop_w, pop_h) = win
        .outer_size()
        .ok()
        .map(|s| {
            let logical = s.to_logical::<f64>(win_scale);
            (
                logical.width.max(TRAY_POPOVER_WIDTH) * scale,
                logical.height.max(TRAY_POPOVER_MIN_HEIGHT) * scale,
            )
        })
        .unwrap_or((TRAY_POPOVER_WIDTH * scale, 260.0 * scale));

    let margin = 4.0 * scale;
    let desired_x = icon_x + (icon_w / 2.0) - (pop_w / 2.0);
    let max_x = (mon_x + mon_w - pop_w - margin).max(mon_x + margin);
    let x = desired_x.clamp(mon_x + margin, max_x);

    let y = if icon_y > mon_y + mon_h / 2.0 {
        (icon_y - pop_h + 2.0 * scale).max(mon_y + margin)
    } else {
        (icon_y + icon_h - 2.0 * scale).min((mon_y + mon_h - pop_h - margin).max(mon_y + margin))
    };

    let _ = win.set_position(PhysicalPosition::new(x.round() as i32, y.round() as i32));
    let _ = win.show();
    let _ = win.set_focus();
    let _ = app.emit("switchyard://tray-opened", ());
    spawn_tray_open_stale_refresh(app);
}

#[cfg(target_os = "macos")]
fn toggle_tray_popover(app: &tauri::AppHandle, rect: Rect, click_pos: PhysicalPosition<f64>) {
    macos_tray::toggle_tray_popover(app, rect, click_pos);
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
    configure_tray_popover_window(app.handle());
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
