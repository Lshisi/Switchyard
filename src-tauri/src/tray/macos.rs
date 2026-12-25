//! macOS native multi-monitor & multi-Space presentation for the menu-bar popover (`NSPanel`)
//! and the main dashboard window.
//!
//! Key AppKit invariants:
//! - A regular `NSWindow` in a Dock (`Regular`) app cannot float over full-screen Spaces or
//!   secondary monitor Spaces without WindowServer pinning it to Desktop 1. Promoting the
//!   popover window to an `NSPanel` with `NSWindowStyleMask::NonactivatingPanel`,
//!   `CanJoinAllSpaces | FullScreenAuxiliary | IgnoresCycle`, and `NSPopUpMenuWindowLevel`
//!   lets it appear reliably above *any* display, Desktop Space, or Full-Screen app.
//! - Positioning uses native Cocoa screen points (`setFrame_display`) directly instead of
//!   Tauri/Tao `LogicalPosition`, avoiding Tao's stale scale-factor & primary-screen Y flips
//!   on mixed-DPI / multi-monitor setups.
//! - Opening the main window moves it onto the active display (under cursor) with
//!   `MoveToActiveSpace` so it appears on the user's current monitor & Space rather than Screen 1.

use std::cell::RefCell;
use std::ptr::NonNull;
use std::sync::atomic::Ordering;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::ClassType;
use objc2_app_kit::{
    NSApplication, NSEvent, NSEventMask, NSPanel, NSPopUpMenuWindowLevel, NSScreen, NSWindow,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};
use tauri::{Emitter, Manager, PhysicalPosition, Rect};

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

fn rect_center(rect: NSRect) -> NSPoint {
    NSPoint::new(
        rect.origin.x + rect.size.width / 2.0,
        rect.origin.y + rect.size.height / 2.0,
    )
}

fn active_screen_for_cursor(mtm: MainThreadMarker) -> Option<Retained<NSScreen>> {
    let mouse = NSEvent::mouseLocation();
    let screens = NSScreen::screens(mtm);
    screens
        .iter()
        .find(|s| point_in_rect(mouse, s.frame(), 4.0))
        .or_else(|| NSScreen::mainScreen(mtm))
        .or_else(|| screens.firstObject())
}

/// Promotes Tauri's `tray_popover` `NSWindow` into a non-activating floating `NSPanel`
/// once and applies all-Spaces + full-screen-auxiliary behaviors.
pub fn configure_popover_window(win: &tauri::WebviewWindow) {
    let Ok(raw) = win.ns_window() else { return };
    if raw.is_null() {
        return;
    }

    // SAFETY: Called on the macOS main thread with Tauri's live `NSWindow` pointer.
    // `TaoWindow` subclasses `NSWindow` and adds only 2 bytes of ivars, whereas `NSPanel`
    // adds zero ivars beyond `NSWindow` (verified via `instance_size()` guard before swizzling).
    unsafe {
        let obj_ptr = raw.cast::<AnyObject>();
        let cur_cls: *const AnyClass = objc2::ffi::object_getClass(obj_ptr.cast());
        let panel_cls: *const AnyClass = NSPanel::class();
        if !cur_cls.is_null() && cur_cls != panel_cls {
            let cur_size = (*cur_cls).instance_size();
            let panel_size = (*panel_cls).instance_size();
            let is_kvo = (*cur_cls).name().to_bytes().starts_with(b"NSKVONotifying_");
            if !is_kvo && panel_size <= cur_size {
                objc2::ffi::object_setClass(obj_ptr.cast(), panel_cls);
            }
        }

        let ns_win: &NSWindow = &*raw.cast::<NSWindow>();
        let cur_cls_after: *const AnyClass = objc2::ffi::object_getClass(obj_ptr.cast());
        if cur_cls_after == panel_cls {
            let panel: &NSPanel = &*raw.cast::<NSPanel>();
            let style = panel.styleMask();
            if !style.contains(NSWindowStyleMask::NonactivatingPanel) {
                panel.setStyleMask(style | NSWindowStyleMask::NonactivatingPanel);
                // `setStyleMask:` can reset transparency/shadow flags on AppKit windows.
                panel.setOpaque(false);
                panel.setHasShadow(true);
            }
            panel.setFloatingPanel(true);
            panel.setBecomesKeyOnlyIfNeeded(true);
            panel.setWorksWhenModal(true);
        }

        // `CanJoinAllSpaces | FullScreenAuxiliary` (without `Stationary`) allows the panel to
        // relocate seamlessly to whichever display, Desktop Space, or Full-Screen app is active.
        ns_win.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        ns_win.setLevel(NSPopUpMenuWindowLevel);
        ns_win.setHidesOnDeactivate(false);
        ns_win.setCanHide(false);
    }
}

/// Computes the popover's target frame and tray-icon hit rect entirely in native Cocoa
/// bottom-left screen points (scale-independent across mixed-DPI multi-monitor setups).
fn compute_popover_cocoa_frame(
    scr_frame: NSRect,
    vis_frame: NSRect,
    mouse_cocoa: NSPoint,
    icon_cocoa_opt: Option<NSRect>,
    pop_size: NSSize,
) -> (NSRect, NSRect) {
    let scr_top = scr_frame.origin.y + scr_frame.size.height;
    let vis_top = vis_frame.origin.y + vis_frame.size.height;

    // Accept the tray icon rect only when it genuinely sits near the cursor on the clicked screen
    // (on some macOS multi-display setups, `NSStatusBarButton` can report the primary display's copy).
    let valid_icon = icon_cocoa_opt.filter(|r| {
        if r.size.width <= 0.0 || r.size.height <= 0.0 {
            return false;
        }
        let cx = r.origin.x + r.size.width / 2.0;
        let cy = r.origin.y + r.size.height / 2.0;
        (cx - mouse_cocoa.x).abs() <= 40.0
            && cx >= scr_frame.origin.x - 16.0
            && cx <= scr_frame.origin.x + scr_frame.size.width + 16.0
            && cy >= scr_top - 64.0
            && cy <= scr_top + 16.0
    });

    let (anchor_x, tray_cocoa_rect) = if let Some(icon_rect) = valid_icon {
        (icon_rect.origin.x + icon_rect.size.width / 2.0, icon_rect)
    } else {
        (
            mouse_cocoa.x,
            NSRect::new(
                NSPoint::new(mouse_cocoa.x - 14.0, mouse_cocoa.y - 14.0),
                NSSize::new(28.0, 28.0),
            ),
        )
    };

    // On a regular Desktop Space, `scr_top - vis_top` equals the exact menu bar height (25pt / 37pt).
    // On a Full-Screen Space, the menu bar auto-hides (`vis_top == scr_top`) and slides down on hover.
    let bar_bottom = if scr_top - vis_top >= 20.0 {
        vis_top
    } else {
        (mouse_cocoa.y - 12.0).min(scr_top - 28.0)
    };

    let min_x = vis_frame.origin.x + 8.0;
    let max_x = (vis_frame.origin.x + vis_frame.size.width - pop_size.width - 8.0).max(min_x);
    let cocoa_x = (anchor_x - pop_size.width / 2.0).clamp(min_x, max_x);

    let target_top = bar_bottom - 6.0;
    let cocoa_y = (target_top - pop_size.height).max(vis_frame.origin.y + 8.0);

    let popover_rect = NSRect::new(NSPoint::new(cocoa_x, cocoa_y), pop_size);
    (popover_rect, tray_cocoa_rect)
}

/// Centers a window frame inside `vis_frame`, clamping size to fit if needed.
fn compute_centered_cocoa_frame(vis_frame: NSRect, win_size: NSSize) -> NSRect {
    let w = win_size.width.min((vis_frame.size.width - 24.0).max(320.0));
    let h = win_size
        .height
        .min((vis_frame.size.height - 24.0).max(320.0));
    let x = vis_frame.origin.x + (vis_frame.size.width - w) / 2.0;
    let y = vis_frame.origin.y + (vis_frame.size.height - h) / 2.0;
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

pub fn hide_popover_window_native(app: &tauri::AppHandle) {
    let handle = app.clone();
    let apply = move || {
        remove_monitors_on_main();
        if let Some(win) = handle.get_webview_window(TRAY_POPOVER_LABEL) {
            if let Ok(raw) = win.ns_window() {
                if !raw.is_null() {
                    // SAFETY: Called on main thread with Tauri's valid `NSWindow` pointer.
                    let ns_win: &NSWindow = unsafe { &*raw.cast::<NSWindow>() };
                    ns_win.orderOut(None);
                    return;
                }
            }
            let _ = win.hide();
        }
    };

    if MainThreadMarker::new().is_some() {
        apply();
    } else {
        let _ = app.run_on_main_thread(apply);
    }
}

/// Shows the main dashboard window on the user's *currently active* monitor and Space
/// instead of stranding it on Screen 1 / Space 1.
pub fn show_main_window_on_active_screen(app: &tauri::AppHandle) {
    let handle = app.clone();
    let apply = move || {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let Some(win) = handle.get_webview_window("main") else {
            return;
        };
        let Ok(raw) = win.ns_window() else {
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
            return;
        };
        if raw.is_null() {
            return;
        }
        // SAFETY: Called on main thread with Tauri's valid `NSWindow` pointer.
        let ns_win: &NSWindow = unsafe { &*raw.cast::<NSWindow>() };

        // Move to the user's active Space instead of yanking them back to Space 1.
        let mut behavior = ns_win.collectionBehavior();
        behavior.remove(NSWindowCollectionBehavior::CanJoinAllSpaces);
        behavior.insert(NSWindowCollectionBehavior::MoveToActiveSpace);
        ns_win.setCollectionBehavior(behavior);

        if let Some(screen) = active_screen_for_cursor(mtm) {
            let scr_frame = screen.frame();
            let cur_frame = ns_win.frame();
            if !point_in_rect(rect_center(cur_frame), scr_frame, 2.0) {
                let target = compute_centered_cocoa_frame(screen.visibleFrame(), cur_frame.size);
                ns_win.setFrame_display(target, true);
            }
        }

        if ns_win.isMiniaturized() {
            ns_win.deminiaturize(None);
        }

        // Works across macOS 12 through macOS 26 (our minimumSystemVersion is 12.0).
        #[allow(deprecated)]
        NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
        ns_win.makeKeyAndOrderFront(None);
    };

    if MainThreadMarker::new().is_some() {
        apply();
    } else {
        let _ = app.run_on_main_thread(apply);
    }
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

fn install_dismiss_monitors(
    app: &tauri::AppHandle,
    tray_cocoa_rect: NSRect,
    screen_cocoa_frame: NSRect,
) {
    remove_monitors_on_main();

    let mask =
        NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown | NSEventMask::OtherMouseDown;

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

    let clicked_screen = active_screen_for_cursor(mtm);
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

    // Only treat click as toggle-close when the popover is ALREADY visible on THIS active Space & screen.
    if ns_win.isVisible() {
        let cur = ns_win.frame();
        if ns_win.isOnActiveSpace() && point_in_rect(rect_center(cur), scr_frame, 4.0) {
            hide_tray_popover_window(app);
            return;
        }
        // Detach cleanly from the previous screen/Space before re-anchoring on the current one.
        ns_win.orderOut(None);
    }

    let raw_pos = rect.position.to_logical::<f64>(screen_scale);
    let raw_size = rect.size.to_logical::<f64>(screen_scale);
    let icon_cocoa_opt = if raw_size.width > 0.0 && raw_size.height > 0.0 {
        Some(NSRect::new(
            NSPoint::new(raw_pos.x, primary_h - (raw_pos.y + raw_size.height)),
            NSSize::new(raw_size.width, raw_size.height),
        ))
    } else {
        None
    };

    let cur_frame = ns_win.frame();
    let pop_size = NSSize::new(
        cur_frame.size.width.max(TRAY_POPOVER_WIDTH),
        cur_frame.size.height.max(150.0),
    );
    let (target_rect, tray_cocoa_rect) =
        compute_popover_cocoa_frame(scr_frame, vis_frame, mouse_cocoa, icon_cocoa_opt, pop_size);

    configure_popover_window(&win);
    ns_win.setFrame_display(target_rect, true);
    ns_win.orderFrontRegardless();

    install_dismiss_monitors(app, tray_cocoa_rect, scr_frame);

    let _ = app.emit("switchyard://tray-opened", ());
    spawn_tray_open_stale_refresh(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popover_frame_should_anchor_on_secondary_display_even_if_tray_rect_reports_primary() {
        // Primary display: (0, 0, 1512x982); Secondary monitor placed to the LEFT at (-1920, 0, 1920x1080)
        let sec_frame = NSRect::new(NSPoint::new(-1920.0, 0.0), NSSize::new(1920.0, 1080.0));
        let sec_vis = NSRect::new(NSPoint::new(-1920.0, 0.0), NSSize::new(1920.0, 1055.0));
        let mouse_on_sec = NSPoint::new(-640.0, 1068.0);
        // Bogus tray rect still pointing at primary display X=+1100
        let stale_primary_icon =
            NSRect::new(NSPoint::new(1100.0, 950.0), NSSize::new(24.0, 24.0));

        let (pop, _) = compute_popover_cocoa_frame(
            sec_frame,
            sec_vis,
            mouse_on_sec,
            Some(stale_primary_icon),
            NSSize::new(260.0, 240.0),
        );

        assert!(pop.origin.x < 0.0, "popover must stay on secondary monitor");
        assert!((pop.origin.x - (-640.0 - 130.0)).abs() < 1.0);
        // Top of popover should sit 6pt below menu bar bottom (1055 - 6 = 1049 => origin.y = 809)
        assert!((pop.origin.y - (1055.0 - 6.0 - 240.0)).abs() < 1.0);
    }

    #[test]
    fn popover_frame_should_stay_below_autohidden_menubar_on_fullscreen_space() {
        // Full-screen Space: vis_frame == scr_frame (menu bar auto-hidden until hover)
        let fs_frame = NSRect::new(NSPoint::new(1512.0, 0.0), NSSize::new(2560.0, 1440.0));
        let mouse_top = NSPoint::new(3400.0, 1428.0);

        let (pop, _) = compute_popover_cocoa_frame(
            fs_frame,
            fs_frame,
            mouse_top,
            None,
            NSSize::new(260.0, 220.0),
        );

        let pop_top = pop.origin.y + pop.size.height;
        assert!(pop.origin.x >= 1512.0 && pop.origin.x + pop.size.width <= 1512.0 + 2560.0);
        assert!(pop_top <= 1440.0 - 34.0);
    }

    #[test]
    fn centered_main_window_frame_should_fit_active_secondary_screen() {
        let sec_vis = NSRect::new(NSPoint::new(-1920.0, 40.0), NSSize::new(1920.0, 1015.0));
        let centered = compute_centered_cocoa_frame(sec_vis, NSSize::new(720.0, 520.0));
        assert!((centered.origin.x - (-1920.0 + 600.0)).abs() < 1.0);
        assert!((centered.origin.y - (40.0 + 247.5)).abs() < 1.0);
    }

    #[test]
    fn nspanel_instance_size_should_fit_inside_nswindow_allocation() {
        assert!(NSPanel::class().instance_size() <= NSWindow::class().instance_size());
    }
}
