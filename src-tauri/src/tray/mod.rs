//! System tray icon setup, tooltip formatting, and cross-platform popover management.

#[cfg(all(desktop, not(target_os = "macos")))]
mod desktop;
#[cfg(target_os = "macos")]
mod macos;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use tauri::{Emitter, Manager};
#[cfg(desktop)]
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    PhysicalPosition, Rect,
};
#[cfg(target_os = "windows")]
use tauri::LogicalSize;

use crate::adapters::antigravity::credential::{
    default_gemini_dir, detect_active_antigravity_email_file_only,
};
use crate::adapters::codex::auth_store::{
    default_codex_home, detect_codex_active_mode, CodexActiveMode,
};
use crate::commands::{
    auto_refresh_stale_quotas, refresh_all_quotas_for_tray, AppState, AutoRefreshScope,
    AUTO_REFRESH_INTERACTIVE_STALE_SECS,
};
use crate::models::{AccountSummary, PlatformKind, QuotaGroupSummary};

#[cfg(desktop)]
const MAIN_TRAY_ID: &str = "main_tray";

#[cfg(desktop)]
pub const TRAY_POPOVER_LABEL: &str = "tray_popover";

#[cfg(target_os = "macos")]
pub const TRAY_POPOVER_WIDTH: f64 = 260.0;
#[cfg(not(target_os = "macos"))]
pub(crate) const TRAY_POPOVER_PAD_X: f64 = 18.0;
#[cfg(not(target_os = "macos"))]
pub(crate) const TRAY_POPOVER_PAD_TOP: f64 = 14.0;
#[cfg(not(target_os = "macos"))]
pub(crate) const TRAY_POPOVER_PAD_BOTTOM: f64 = 22.0;
#[cfg(not(target_os = "macos"))]
pub const TRAY_POPOVER_WIDTH: f64 = 260.0 + TRAY_POPOVER_PAD_X * 2.0;

#[cfg(target_os = "macos")]
pub(crate) const TRAY_POPOVER_MIN_HEIGHT: f64 = 150.0;
#[cfg(target_os = "macos")]
const TRAY_POPOVER_MAX_HEIGHT: f64 = 360.0;
#[cfg(not(target_os = "macos"))]
pub(crate) const TRAY_POPOVER_MIN_HEIGHT: f64 =
    150.0 + TRAY_POPOVER_PAD_TOP + TRAY_POPOVER_PAD_BOTTOM;
#[cfg(not(target_os = "macos"))]
const TRAY_POPOVER_MAX_HEIGHT: f64 = 360.0 + TRAY_POPOVER_PAD_TOP + TRAY_POPOVER_PAD_BOTTOM;

#[cfg(desktop)]
static TRAY_REFRESHING: AtomicBool = AtomicBool::new(false);

#[cfg(desktop)]
pub(crate) static LAST_POPOVER_BLUR_HIDE_MS: AtomicU64 = AtomicU64::new(0);

#[cfg(desktop)]
pub(crate) fn now_unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(desktop)]
pub fn mark_popover_blur_hidden() {
    LAST_POPOVER_BLUR_HIDE_MS.store(now_unix_millis(), Ordering::SeqCst);
}

#[cfg(desktop)]
pub fn show_main_window(app: &tauri::AppHandle) {
    hide_tray_popover_window(app);
    #[cfg(target_os = "macos")]
    {
        macos::show_main_window_on_active_screen(app);
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(win) = app.get_webview_window("main") {
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
        }
    }
}

#[cfg(desktop)]
pub fn hide_tray_popover_window(app: &tauri::AppHandle) {
    #[cfg(target_os = "macos")]
    {
        macos::hide_popover_window_native(app);
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(win) = app.get_webview_window(TRAY_POPOVER_LABEL) {
            let _ = win.hide();
        }
    }
}

#[cfg(desktop)]
pub fn resize_tray_popover_window(app: &tauri::AppHandle, height: f64) {
    let clamped_h = height.clamp(TRAY_POPOVER_MIN_HEIGHT, TRAY_POPOVER_MAX_HEIGHT);
    #[cfg(target_os = "macos")]
    {
        macos::resize_popover_anchored_top(app, TRAY_POPOVER_WIDTH, clamped_h);
    }
    #[cfg(not(target_os = "macos"))]
    {
        desktop::resize_popover_anchored(app, TRAY_POPOVER_WIDTH, clamped_h);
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
        macos::configure_popover_window(&win);
    }

    #[cfg(target_os = "windows")]
    {
        let _ = win.set_shadow(false);
        let _ = win.set_size(LogicalSize::new(
            TRAY_POPOVER_WIDTH,
            240.0 + TRAY_POPOVER_PAD_TOP + TRAY_POPOVER_PAD_BOTTOM,
        ));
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
pub(crate) fn spawn_tray_open_stale_refresh(app: &tauri::AppHandle) {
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
fn toggle_tray_popover(app: &tauri::AppHandle, rect: Rect, click_pos: PhysicalPosition<f64>) {
    #[cfg(target_os = "macos")]
    macos::toggle_tray_popover(app, rect, click_pos);
    #[cfg(not(target_os = "macos"))]
    desktop::toggle_tray_popover(app, rect, click_pos);
}

#[cfg(desktop)]
pub fn setup_tray(app: &mut tauri::App) -> tauri::Result<()> {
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
            tauri::image::Image::from_bytes(include_bytes!("../../icons/tray-template.png"))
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
