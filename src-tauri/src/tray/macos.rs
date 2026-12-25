//! macOS native multi-monitor & multi-Space presentation for the menu-bar popover (`NSPanel`)
//! and the main dashboard window.
//!
//! Key AppKit invariants:
//! - A regular `NSWindow` in a Dock (`Regular`) app cannot float over full-screen Spaces or
//!   secondary monitor Spaces without WindowServer stranding it on Desktop 1.
//! - Swizzling `TaoWindow` via `object_setClass(..., NSPanel)` fails silently because attaching
//!   `WKWebView` immediately registers KVO observers on `TaoWindow`, turning its runtime `isa`
//!   into `NSKVONotifying_TaoWindow`.
//! - Instead, we allocate a genuine `SwitchyardTrayPanel` (`NSPanel` subclass) with
//!   `NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel`,
//!   `CanJoinAllSpaces | FullScreenAuxiliary | IgnoresCycle`, and `NSStatusWindowLevel`, and
//!   reparent Wry's `contentView` (`WryWebViewParent` + `WKWebView`) into it. Because
//!   `WKWebView` migrates its KVO observers cleanly via `viewWillMoveToWindow:` /
//!   `viewDidMoveToWindow:`, the popover stays a real non-activating `NSPanel` across every
//!   display, Desktop Space, and Full-Screen app without activating the app or switching Spaces.
//! - Positioning uses native Cocoa screen points (`setFrame_display`) directly instead of
//!   Tauri/Tao `LogicalPosition`, avoiding Tao's stale scale-factor & primary-screen Y flips
//!   on mixed-DPI / multi-monitor setups.
//! - Opening the main window detaches it if it lives on an inactive Space and moves it onto the
//!   active display (under cursor) with `MoveToActiveSpace`.

use std::cell::RefCell;
use std::ptr::NonNull;
use std::sync::atomic::Ordering;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSBackingStoreType, NSColor, NSEvent, NSEventMask,
    NSPanel, NSResponder, NSScreen, NSStatusWindowLevel, NSView, NSWindow,
    NSWindowCollectionBehavior, NSWindowStyleMask, NSWorkspace,
    NSWorkspaceActiveSpaceDidChangeNotification,
};
use objc2_foundation::{
    MainThreadMarker, NSNotification, NSObject, NSObjectProtocol, NSOperationQueue, NSPoint,
    NSRect, NSSize,
};
use tauri::{Emitter, Manager, PhysicalPosition, Rect};

use super::{
    hide_tray_popover_window, now_unix_millis, show_main_window, spawn_tray_open_stale_refresh,
    LAST_POPOVER_BLUR_HIDE_MS, TRAY_POPOVER_LABEL, TRAY_POPOVER_MIN_HEIGHT, TRAY_POPOVER_WIDTH,
};

define_class!(
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "SwitchyardTrayPanel"]
    struct SwitchyardTrayPanel;

    impl SwitchyardTrayPanel {
        /// Borderless panels default to `canBecomeKeyWindow == NO`; returning `YES` lets a
        /// non-activating panel receive `Escape` and keyboard/pointer events without activating
        /// the application or switching Spaces.
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            false
        }

        /// Prevent AppKit from silently clamping or snapping the panel back onto a previous
        /// monitor when moving across mixed-DPI displays or under an auto-hidden fullscreen bar.
        #[unsafe(method(constrainFrameRect:toScreen:))]
        fn constrain_frame_rect_to_screen(
            &self,
            frame_rect: NSRect,
            _screen: Option<&NSScreen>,
        ) -> NSRect {
            frame_rect
        }
    }
);

impl SwitchyardTrayPanel {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
        let allocated = Self::alloc(mtm);
        // SAFETY: `initWithContentRect:styleMask:backing:defer:` is `NSPanel`'s designated
        // initializer inherited from `NSWindow`, invoked on the macOS main thread.
        let panel: Retained<Self> = unsafe {
            msg_send![
                allocated,
                initWithContentRect: frame,
                styleMask: style,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        };
        apply_panel_attributes(&panel);
        panel
    }
}

fn apply_panel_attributes(panel: &SwitchyardTrayPanel) {
    // SAFETY: Main-thread configuration of our owned `SwitchyardTrayPanel` (`NSPanel`).
    // `setReleasedWhenClosed(false)` prevents double-release if AppKit ever closes the panel.
    unsafe {
        panel.setReleasedWhenClosed(false);
    }
    let style = panel.styleMask();
    let required_style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    if !style.contains(NSWindowStyleMask::NonactivatingPanel) {
        panel.setStyleMask(required_style);
    }
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(true);
    panel.setFloatingPanel(true);
    panel.setBecomesKeyOnlyIfNeeded(false);
    panel.setWorksWhenModal(true);
    panel.setHidesOnDeactivate(false);
    panel.setCanHide(false);
    // `CanJoinAllSpaces | FullScreenAuxiliary` (without `Stationary` or `MoveToActiveSpace`)
    // lets the non-activating panel appear on every display, Desktop Space, and Full-Screen app.
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    // Menu-bar extra level: above normal/floating windows, Dock, and menu bar, while staying
    // beneath pop-up menus and screenshot overlays.
    panel.setLevel(NSStatusWindowLevel);
}

struct DismissMonitors {
    global: Option<Retained<AnyObject>>,
    local: Option<Retained<AnyObject>>,
    space_observer: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
}

impl Drop for DismissMonitors {
    fn drop(&mut self) {
        // SAFETY: Monitor objects were created by `NSEvent::add*MonitorForEventsMatchingMask_handler`,
        // and `space_observer` was registered on `NSWorkspace.sharedWorkspace.notificationCenter`.
        unsafe {
            if let Some(m) = self.global.take() {
                NSEvent::removeMonitor(&m);
            }
            if let Some(m) = self.local.take() {
                NSEvent::removeMonitor(&m);
            }
            if let Some(obs) = self.space_observer.take() {
                let obs_obj: &AnyObject = &*(Retained::as_ptr(&obs).cast::<AnyObject>());
                NSWorkspace::sharedWorkspace()
                    .notificationCenter()
                    .removeObserver(obs_obj);
            }
        }
    }
}

thread_local! {
    static TRAY_PANEL: RefCell<Option<Retained<SwitchyardTrayPanel>>> = const { RefCell::new(None) };
    static DISMISS_MONITORS: RefCell<Option<DismissMonitors>> = const { RefCell::new(None) };
}

fn point_in_rect_half_open(pt: NSPoint, rect: NSRect) -> bool {
    pt.x >= rect.origin.x
        && pt.x < rect.origin.x + rect.size.width
        && pt.y >= rect.origin.y
        && pt.y < rect.origin.y + rect.size.height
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

/// Picks the display containing `pt` without border bleed onto adjacent screens:
/// half-open containment first, then closed bounds (for top/right edge pixels), then a small pad.
fn pick_screen_index_for_point(frames: &[NSRect], pt: NSPoint) -> Option<usize> {
    frames
        .iter()
        .position(|&r| point_in_rect_half_open(pt, r))
        .or_else(|| frames.iter().position(|&r| point_in_rect(pt, r, 0.0)))
        .or_else(|| frames.iter().position(|&r| point_in_rect(pt, r, 4.0)))
}

fn active_screen_for_cursor(mtm: MainThreadMarker) -> Option<Retained<NSScreen>> {
    let mouse = NSEvent::mouseLocation();
    let screens = NSScreen::screens(mtm);
    let frames: Vec<NSRect> = screens.iter().map(|s| s.frame()).collect();
    if let Some(idx) = pick_screen_index_for_point(&frames, mouse) {
        return Some(screens.objectAtIndex(idx));
    }
    NSScreen::mainScreen(mtm).or_else(|| screens.firstObject())
}

fn current_tray_panel() -> Option<Retained<SwitchyardTrayPanel>> {
    TRAY_PANEL.with(|slot| slot.borrow().clone())
}

/// Ensures our genuine `SwitchyardTrayPanel` exists and owns `tray_popover`'s Wry `contentView`.
fn ensure_tray_panel(
    win: &tauri::WebviewWindow,
    mtm: MainThreadMarker,
) -> Option<Retained<SwitchyardTrayPanel>> {
    if let Some(existing) = current_tray_panel() {
        apply_panel_attributes(&existing);
        return Some(existing);
    }

    let raw = win.ns_window().ok()?;
    if raw.is_null() {
        return None;
    }

    // SAFETY: Called on the macOS main thread with Tauri's live `NSWindow` pointer.
    let tao_win: &NSWindow = unsafe { &*raw.cast::<NSWindow>() };
    let src_frame = tao_win.frame();
    let initial_size = NSSize::new(
        src_frame.size.width.max(TRAY_POPOVER_WIDTH),
        src_frame.size.height.max(TRAY_POPOVER_MIN_HEIGHT),
    );
    let initial_frame = NSRect::new(src_frame.origin, initial_size);

    let panel = SwitchyardTrayPanel::new(mtm, initial_frame);

    tao_win.orderOut(None);
    if let Some(content_view) = tao_win.contentView() {
        // Leave a lightweight placeholder view on the hidden `TaoWindow` shell so internal
        // Tao/Tauri helpers calling `contentView().unwrap()` can never see `nil`.
        let placeholder = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, 1.0)),
        );
        tao_win.setContentView(Some(&placeholder));

        content_view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        content_view.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), initial_size));
        panel.setContentView(Some(&content_view));
    }

    TRAY_PANEL.with(|slot| {
        *slot.borrow_mut() = Some(panel.clone());
    });
    Some(panel)
}

/// Initializes the genuine `SwitchyardTrayPanel` and reparents `tray_popover`'s webview into it.
pub fn configure_popover_window(win: &tauri::WebviewWindow) {
    if let Some(mtm) = MainThreadMarker::new() {
        let _ = ensure_tray_panel(win, mtm);
    } else {
        let app = win.app_handle().clone();
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            if let (Some(mtm), Some(w)) = (
                MainThreadMarker::new(),
                handle.get_webview_window(TRAY_POPOVER_LABEL),
            ) {
                let _ = ensure_tray_panel(&w, mtm);
            }
        });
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

    // On a regular Desktop Space, `scr_top - vis_top` equals the exact menu bar height (25pt / 33pt / 37pt).
    // On a Full-Screen Space, the menu bar auto-hides (`vis_top == scr_top`) and slides down on hover;
    // prefer the status item's real bottom edge when available so notch & non-notch bars both align cleanly.
    let bar_bottom = if scr_top - vis_top >= 20.0 {
        vis_top
    } else if let Some(icon_rect) = valid_icon {
        icon_rect.origin.y.min(scr_top - 24.0)
    } else {
        (mouse_cocoa.y - 14.0).min(scr_top - 32.0)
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
        if let Some(panel) = current_tray_panel() {
            panel.orderOut(None);
        }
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

        // If the main window is still ordered-in on another Space, detach it first so
        // `makeKeyAndOrderFront:` places it on the active Space rather than switching Spaces.
        if ns_win.isVisible() && !ns_win.isOnActiveSpace() {
            ns_win.orderOut(None);
        }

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

        // Works across macOS 12 through macOS 27 (our minimumSystemVersion is 12.0).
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
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let panel = current_tray_panel().or_else(|| {
            handle
                .get_webview_window(TRAY_POPOVER_LABEL)
                .and_then(|win| ensure_tray_panel(&win, mtm))
        });
        let Some(panel) = panel else {
            return;
        };

        let cur = panel.frame();
        let top = cur.origin.y + cur.size.height;
        let min_y = panel
            .screen()
            .map(|s| s.visibleFrame().origin.y + 8.0)
            .unwrap_or(f64::NEG_INFINITY);
        let next_y = (top - height).max(min_y);
        let next = NSRect::new(NSPoint::new(cur.origin.x, next_y), NSSize::new(width, height));
        panel.setFrame_display(next, true);
        panel.invalidateShadow();
    };

    if MainThreadMarker::new().is_some() {
        apply();
    } else {
        let _ = app.run_on_main_thread(apply);
    }
}

fn remove_monitors_on_main() {
    DISMISS_MONITORS.with(|slot| {
        let _ = slot.borrow_mut().take();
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
        if let Some(panel) = current_tray_panel() {
            if point_in_rect(mouse, panel.frame(), 0.0) {
                return;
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
        let inside_popover =
            current_tray_panel().is_some_and(|panel| point_in_rect(mouse, panel.frame(), 0.0));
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

    // Auto-dismiss when the user swipes or switches to another Space / Mission Control.
    let app_space = app.clone();
    let space_block = RcBlock::new(move |_notif: NonNull<NSNotification>| {
        hide_tray_popover_window(&app_space);
    });
    let ws_center = NSWorkspace::sharedWorkspace().notificationCenter();
    let main_queue = NSOperationQueue::mainQueue();
    // SAFETY: `NSWorkspaceActiveSpaceDidChangeNotification` is a static `NSNotificationName`,
    // dispatched onto `NSOperationQueue::mainQueue()`, and the returned token is unregistered on drop.
    let space_observer = unsafe {
        Some(ws_center.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceActiveSpaceDidChangeNotification),
            None,
            Some(&main_queue),
            &space_block,
        ))
    };

    DISMISS_MONITORS.with(|slot| {
        *slot.borrow_mut() = Some(DismissMonitors {
            global,
            local,
            space_observer,
        });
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

    let Some(panel) = ensure_tray_panel(&win, mtm) else {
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

    // Only treat click as toggle-close when the popover is ALREADY visible on THIS active Space & screen.
    if panel.isVisible() {
        let cur = panel.frame();
        if panel.isOnActiveSpace() && point_in_rect(rect_center(cur), scr_frame, 4.0) {
            hide_tray_popover_window(app);
            return;
        }
        // Detach cleanly from the previous screen/Space before re-anchoring on the current one.
        panel.orderOut(None);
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

    let cur_frame = panel.frame();
    let pop_size = NSSize::new(
        cur_frame.size.width.max(TRAY_POPOVER_WIDTH),
        cur_frame.size.height.max(TRAY_POPOVER_MIN_HEIGHT),
    );
    let (target_rect, tray_cocoa_rect) =
        compute_popover_cocoa_frame(scr_frame, vis_frame, mouse_cocoa, icon_cocoa_opt, pop_size);

    apply_panel_attributes(&panel);
    panel.setFrame_display(target_rect, true);
    panel.orderFrontRegardless();
    // Making a non-activating panel key lets Escape & keyboard navigation work immediately
    // while leaving the active (including full-screen) application frontmost on its Space.
    panel.makeKeyWindow();
    panel.invalidateShadow();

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
    fn popover_frame_should_align_below_notch_fullscreen_icon_rect() {
        // Built-in Notch display in Full-Screen Space: 1470x956 with 33pt slid-down menu bar.
        let fs_frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1470.0, 956.0));
        let icon_rect = NSRect::new(NSPoint::new(560.0, 923.0), NSSize::new(28.0, 33.0));
        let mouse_on_icon = NSPoint::new(574.0, 940.0);

        let (pop, _) = compute_popover_cocoa_frame(
            fs_frame,
            fs_frame,
            mouse_on_icon,
            Some(icon_rect),
            NSSize::new(260.0, 240.0),
        );

        let pop_top = pop.origin.y + pop.size.height;
        assert!((pop_top - (923.0 - 6.0)).abs() < 0.5);
        assert!((pop.origin.x - (574.0 - 130.0)).abs() < 0.5);
    }

    #[test]
    fn screen_picker_should_not_bleed_across_adjacent_monitor_border() {
        let screens = [
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1470.0, 956.0)),
            NSRect::new(NSPoint::new(1470.0, 0.0), NSSize::new(2560.0, 1440.0)),
        ];
        // Cursor 2pt inside the right monitor must pick index 1, not bleed into index 0.
        assert_eq!(
            pick_screen_index_for_point(&screens, NSPoint::new(1472.0, 900.0)),
            Some(1)
        );
        // Cursor exactly on the top edge of the right monitor still resolves to index 1.
        assert_eq!(
            pick_screen_index_for_point(&screens, NSPoint::new(2500.0, 1440.0)),
            Some(1)
        );
    }

    #[test]
    fn centered_main_window_frame_should_fit_active_secondary_screen() {
        let sec_vis = NSRect::new(NSPoint::new(-1920.0, 40.0), NSSize::new(1920.0, 1015.0));
        let centered = compute_centered_cocoa_frame(sec_vis, NSSize::new(720.0, 520.0));
        assert!((centered.origin.x - (-1920.0 + 600.0)).abs() < 1.0);
        assert!((centered.origin.y - (40.0 + 247.5)).abs() < 1.0);
    }

    #[test]
    fn tray_panel_class_should_inherit_directly_from_nspanel() {
        use objc2::ClassType;
        assert_eq!(
            SwitchyardTrayPanel::class().superclass(),
            Some(NSPanel::class())
        );
    }
}
