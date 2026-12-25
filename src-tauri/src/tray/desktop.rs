//! Non-macOS (Windows / Linux) tray popover positioning in physical desktop pixels.

use std::sync::atomic::Ordering;

use tauri::{Emitter, LogicalSize, Manager, PhysicalPosition, Rect};

use super::{
    hide_tray_popover_window, now_unix_millis, show_main_window, spawn_tray_open_stale_refresh,
    LAST_POPOVER_BLUR_HIDE_MS, TRAY_POPOVER_LABEL, TRAY_POPOVER_MIN_HEIGHT,
    TRAY_POPOVER_PAD_BOTTOM, TRAY_POPOVER_PAD_TOP, TRAY_POPOVER_WIDTH,
};

#[derive(Debug, Clone, Copy)]
struct DesktopPopoverGeometry {
    mon_x: f64,
    mon_y: f64,
    mon_w: f64,
    mon_h: f64,
    icon_x: f64,
    icon_y: f64,
    icon_w: f64,
    icon_h: f64,
    pop_w: f64,
    pop_h: f64,
    scale: f64,
}

/// Computes the physical top-left window position so the visible card (inset inside the
/// transparent shadow gutter) sits cleanly above a bottom taskbar/tray or below a top bar.
fn compute_desktop_popover_position(g: DesktopPopoverGeometry) -> (f64, f64) {
    let visual_gap = 8.0 * g.scale;
    let pad_top = TRAY_POPOVER_PAD_TOP * g.scale;
    let pad_bottom = TRAY_POPOVER_PAD_BOTTOM * g.scale;

    let desired_x = g.icon_x + (g.icon_w / 2.0) - (g.pop_w / 2.0);
    let max_x = (g.mon_x + g.mon_w - g.pop_w).max(g.mon_x);
    let x = desired_x.clamp(g.mon_x, max_x);

    let max_y = (g.mon_y + g.mon_h - g.pop_h).max(g.mon_y);
    let desired_y = if g.icon_y > g.mon_y + g.mon_h / 2.0 {
        // Place visible card bottom `visual_gap` above the tray icon; the transparent bottom
        // shadow gutter extends below the card so CSS box-shadow never hard-clips.
        g.icon_y - visual_gap - g.pop_h + pad_bottom
    } else {
        g.icon_y + g.icon_h + visual_gap - pad_top
    };
    let y = desired_y.clamp(g.mon_y, max_y);

    (x, y)
}

/// Resizes the tray popover while keeping its bottom edge anchored when open above a bottom taskbar.
pub fn resize_popover_anchored(app: &tauri::AppHandle, width: f64, height: f64) {
    let Some(win) = app.get_webview_window(TRAY_POPOVER_LABEL) else {
        return;
    };

    let visible = win.is_visible().unwrap_or(false);
    let prev_pos = win.outer_position().ok();
    let prev_size = win.outer_size().ok();
    let scale = win.scale_factor().unwrap_or(1.0);

    let _ = win.set_size(LogicalSize::new(width, height));

    if !visible {
        return;
    }

    let (Some(pos), Some(old_size)) = (prev_pos, prev_size) else {
        return;
    };
    let Some(monitor) = win
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| win.primary_monitor().ok().flatten())
    else {
        return;
    };

    let mon_y = monitor.position().y as f64;
    let mon_h = monitor.size().height as f64;
    let old_center_y = pos.y as f64 + old_size.height as f64 / 2.0;

    // Only anchor the bottom edge when the popover sits in the lower half of the display.
    if old_center_y > mon_y + mon_h / 2.0 {
        let new_h = (height * scale).round();
        let delta_h = new_h - old_size.height as f64;
        if delta_h.abs() >= 1.0 {
            let max_y = (mon_y + mon_h - new_h).max(mon_y);
            let next_y = (pos.y as f64 - delta_h).clamp(mon_y, max_y);
            let _ = win.set_position(PhysicalPosition::new(pos.x, next_y.round() as i32));
        }
    }
}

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
    let default_h = 240.0 + TRAY_POPOVER_PAD_TOP + TRAY_POPOVER_PAD_BOTTOM;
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
        .unwrap_or((TRAY_POPOVER_WIDTH * scale, default_h * scale));

    let (x, y) = compute_desktop_popover_position(DesktopPopoverGeometry {
        mon_x,
        mon_y,
        mon_w,
        mon_h,
        icon_x,
        icon_y,
        icon_w,
        icon_h,
        pop_w,
        pop_h,
        scale,
    });

    let _ = win.set_position(PhysicalPosition::new(x.round() as i32, y.round() as i32));
    let _ = win.show();
    let _ = win.set_focus();
    let _ = app.emit("switchyard://tray-opened", ());
    spawn_tray_open_stale_refresh(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_popover_places_visible_card_above_bottom_tray_icon() {
        let scale = 1.25;
        let pop_w = TRAY_POPOVER_WIDTH * scale;
        let pop_h = 300.0 * scale;
        let icon_y = 1080.0 - 50.0; // Bottom taskbar icon top
        let (x, y) = compute_desktop_popover_position(DesktopPopoverGeometry {
            mon_x: 0.0,
            mon_y: 0.0,
            mon_w: 1920.0,
            mon_h: 1080.0,
            icon_x: 1760.0,
            icon_y,
            icon_w: 30.0,
            icon_h: 50.0,
            pop_w,
            pop_h,
            scale,
        });

        let card_bottom = y + pop_h - TRAY_POPOVER_PAD_BOTTOM * scale;
        assert!((card_bottom - (icon_y - 8.0 * scale)).abs() < 0.5);
        assert!(y + pop_h <= 1080.0);
        assert!(x >= 0.0 && x + pop_w <= 1920.0);
    }

    #[test]
    fn desktop_popover_places_visible_card_below_top_taskbar_icon() {
        let scale = 1.0;
        let pop_w = TRAY_POPOVER_WIDTH;
        let pop_h = 300.0;
        let (_x, y) = compute_desktop_popover_position(DesktopPopoverGeometry {
            mon_x: 0.0,
            mon_y: 0.0,
            mon_w: 1920.0,
            mon_h: 1080.0,
            icon_x: 1700.0,
            icon_y: 0.0,
            icon_w: 24.0,
            icon_h: 40.0,
            pop_w,
            pop_h,
            scale,
        });

        let card_top = y + TRAY_POPOVER_PAD_TOP;
        assert!((card_top - 48.0).abs() < 0.5);
    }
}
