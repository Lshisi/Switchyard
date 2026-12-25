//! Non-macOS (Windows / Linux) tray popover positioning in physical desktop pixels.

use std::sync::atomic::Ordering;

use tauri::{Emitter, Manager, PhysicalPosition, Rect};

use super::{
    hide_tray_popover_window, now_unix_millis, show_main_window, spawn_tray_open_stale_refresh,
    LAST_POPOVER_BLUR_HIDE_MS, TRAY_POPOVER_LABEL, TRAY_POPOVER_MIN_HEIGHT, TRAY_POPOVER_WIDTH,
};

pub fn toggle_tray_popover(app: &tauri::AppHandle, rect: Rect, click_pos: PhysicalPosition<f64>) {
    let Some(win) = app.get_webview_window(TRAY_POPOVER_LABEL) else {
        show_main_window(app);
        return;
    };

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
