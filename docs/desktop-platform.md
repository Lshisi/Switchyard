# Cross-Platform Desktop Contracts (macOS & Windows)

Read this before modifying window configuration, titlebar chrome, system tray popovers, single-instance behavior, or OS-specific process/update handling.

## 1. Main Window Chrome

| Behavior | macOS | Windows |
| --- | --- | --- |
| Decorations | Native (`decorations: true`, `titleBarStyle: "Overlay"`, `hiddenTitle: true`) | Custom (`set_decorations(false)` in `lib.rs` setup) |
| Window controls | Native traffic lights at `trafficLightPosition: { x: 13, y: 20.5 }` (`pl-[86px]` in header) | Custom minimize / maximize-restore / close buttons on header right (`src/App.tsx`) |
| Startup visibility | `visible: false` in `tauri.conf.json`, then `center()` → `show()` → `set_focus()` in setup | Same — strips decorations and resets `720×520` logical size **before** first show to prevent titlebar flash |
| Shadow / Resize / Snap | Native AppKit | `tao 0.38` preserves `WS_THICKFRAME` + undecorated shadow (`WM_NCCALCSIZE` / `WM_NCHITTEST`), keeping 8-edge resize, taskbar-aware maximize, and Aero Snap |

### Windows Caption Button Gotcha (WebView2 `window.hide()`)
- Closing the main window hides it to the system tray (`close_to_tray`). When WebView2 hides immediately on click, Chromium misses `mouseleave` and freezes CSS `:hover` / `:active` and `transition` mid-frame until re-shown.
- **Contract**: `.mg-win-btn` must **not** rely on CSS `:hover` / `:active` or fade transitions. Keep hover/active driven by explicit React pointer state (`is-hovered` / `is-active`), clear state + `blur()` + wait two `requestAnimationFrame` ticks before calling `close()` / `minimize()`, and reset state on `onFocusChanged`, `blur`, and `visibilitychange`.
- **Drag region**: `<header data-tauri-drag-region="deep">` handles drag + double-click maximize (via `core:window:allow-internal-toggle-maximize`); interactive button groups set `data-tauri-drag-region="false"`.

## 2. Tray Popover Window (`tray_popover`)

Both platforms share `index.html?view=tray` (`src/components/TrayPopover.tsx`) with `decorations: false`, `transparent: true`, `skipTaskbar: true`, `visible: false`.

### macOS (`src-tauri/src/tray/macos.rs`)
- Promotes the `NSWindow` to a non-activating floating `NSPanel` (`NSWindowStyleMask::NonactivatingPanel`, `NSPopUpMenuWindowLevel`, `CanJoinAllSpaces | FullScreenAuxiliary | IgnoresCycle`) so it floats over full-screen Spaces and secondary displays.
- Uses native AppKit shadow (`set_shadow(true)`) and native Cocoa screen-point positioning (`setFrame_display`) instead of Tao logical coordinates to avoid mixed-DPI Y-flip bugs.
- Dismisses via global/local `NSEvent` mouse-down monitors with a 250 ms blur-hide guard against tray-icon click-bounce.
- `show_main_window_on_active_screen` uses `MoveToActiveSpace` so opening the dashboard brings it to the user's active display/Space.

### Windows / Linux (`src-tauri/src/tray/desktop.rs` & `mod.rs`)
- Disables native DWM shadow/border/rounding (`set_shadow(false)`, `DWMWA_BORDER_COLOR = DWMWA_COLOR_NONE`, `DWMWA_WINDOW_CORNER_PREFERENCE = DWMWCP_DONOTROUND`) so Windows 10 and Windows 11 render identically without square DWM corner artifacts.
- Draws a soft CSS shadow (`--tray-shadow`) inside a transparent padding gutter.
- **Padding sync contract (must stay identical between Rust and React!)**:
  - Rust (`src-tauri/src/tray/mod.rs`): `TRAY_POPOVER_PAD_X = 18.0`, `TRAY_POPOVER_PAD_TOP = 14.0`, `TRAY_POPOVER_PAD_BOTTOM = 22.0`, `TRAY_POPOVER_WIDTH = 296.0`, height `[186.0, 396.0]`.
  - React (`src/components/TrayPopover.tsx`): `pt-[14px] px-[18px] pb-[22px]`, height `[186, 396]`.
  - **Why**: If CSS `box-shadow` blur + offset exceeds the transparent padding gutter, the window boundary hard-clips the shadow into a visible gray rectangle (especially at the bottom). Keep `--tray-shadow` light enough to reach 0 alpha strictly inside the gutter on both light and dark themes.
- `compute_desktop_popover_position` aligns the **visible card edge** (accounting for top/bottom gutter) with the tray icon, and `resize_popover_anchored` anchors the bottom edge when resizing above a bottom taskbar.

## 3. Lifecycle & OS-Specific Runtime Rules

- **Single Instance**: `tauri-plugin-single-instance` must be registered **first** in `tauri::Builder` (`src-tauri/src/lib.rs`) so duplicate launches wake the existing window before opening SQLite or binding local ports.
- **Close to Tray & Dock Reopen**: Main window `CloseRequested` hides instead of exiting when `settings.close_to_tray` is enabled; macOS `RunEvent::Reopen` restores the hidden main window when clicking the Dock icon.
- **Windows subprocesses**: Background CLI invocations (`codex`, `agy`, process inspection) should avoid flashing console windows (`CREATE_NO_WINDOW`) and account for versioned Windows install paths (e.g. Codex desktop app-server under versioned `bin/` directories).
- **macOS Keychain**: Never call interactive Keychain APIs in loops or on startup when avoidable; `LocalVault` defaults to a `0600` keyfile.
