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
- Allocates a genuine `SwitchyardTrayPanel` (`NSPanel` subclass with `NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel`, `canBecomeKeyWindow = true`, `canBecomeMainWindow = false`, unconstrained `constrainFrameRect:toScreen:`, `NSStatusWindowLevel`, and `CanJoinAllSpaces | FullScreenAuxiliary | IgnoresCycle`) and reparents Wry's `contentView` (`WryWebViewParent` + `WKWebView`) into it, leaving a dummy placeholder view on the hidden `TaoWindow` shell.
  - **Why not `object_setClass` on `TaoWindow`**: Attaching `WKWebView` immediately registers KVO observers on `TaoWindow`, turning its runtime `isa` into `NSKVONotifying_TaoWindow`; swizzling either silently skips (stranding the plain `NSWindow` on Desktop 1 over full-screen Spaces) or corrupts KVO teardown. Reparenting `contentView` lets `WKWebView` migrate KVO observers cleanly via `viewWillMoveToWindow:` / `viewDidMoveToWindow:`.
- Uses native AppKit shadow (`setHasShadow(true)` + `invalidateShadow()` on resize) and native Cocoa screen-point positioning (`setFrame_display`) instead of Tao logical coordinates to avoid mixed-DPI Y-flip bugs, with half-open screen hit-testing so adjacent multi-monitor borders never bleed across screens.
- Shows via `orderFrontRegardless()` + `makeKeyWindow()` so `Escape` works immediately while keeping the active (including full-screen) application frontmost without switching Spaces.
- Dismisses via global/local `NSEvent` mouse-down monitors (with a 250 ms blur-hide guard against tray-icon click-bounce) and `NSWorkspaceActiveSpaceDidChangeNotification` when the user switches Spaces.
- `show_main_window_on_active_screen` detaches `main` if it is visible on an inactive Space and uses `MoveToActiveSpace` so opening the dashboard brings it to the user's active display/Space.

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
- **Windows subprocesses**: Background CLI invocations (`codex`, `agy`, `taskkill`, `mklink`, process inspection) should avoid flashing console windows (`CREATE_NO_WINDOW`), handle both Windows Store/MSIX (`OpenAI.Codex_*`, versioned `%LOCALAPPDATA%\OpenAI\Codex\bin\`) and standalone/npm (`%APPDATA%\npm\node_modules\@openai\codex\...\codex.exe` / `codex.cmd`) Codex installations, and use NTFS directory junctions (`mklink /J`) + hardlink/copy fallback for isolated Codex instances when non-elevated symlink creation fails.
- **macOS Keychain & Automation**: Never call interactive Keychain APIs or AppleScript (`osascript`) in loops or restart flows; `LocalVault` defaults to a `0600` keyfile, Codex and Antigravity desktop relaunches use POSIX `SIGTERM` instead of AppleScript, and startup/tray Antigravity status hydrates via silent `agy login --status` (while Windows can also read Win32 `CredReadW` directly without prompting).

## 4. Antigravity Desktop Native Credentials & OAuth Parity

- **OS Credential Format (`zalando/go-keyring` contract)**:
  - **Windows** (`src-tauri/src/adapters/antigravity/credential.rs`): Must call Win32 `CredReadW` / `CredWriteW` directly with `TargetName = "gemini:{user}"` (`gemini:antigravity-unified` or `gemini:antigravity`) and raw **UTF-8** bytes (`<= 2560` bytes `CRED_MAX_CREDENTIAL_BLOB_SIZE`). **Never** use Rust's `keyring` crate for Antigravity on Windows — `keyring` uses `{user}.{service}` (`antigravity.gemini`) and UTF-16LE encoding, which Antigravity Desktop / `agy` cannot read.
  - **macOS**: Uses `/usr/bin/security` (`-s gemini -a {user}`) with `go-keyring-base64:` encoding via `security -i` stdin so Keychain ACLs match Antigravity and secrets never appear in `ps`.
- **Switch Synchronization**: Switching accounts first checks `access_token` freshness (within a 5-minute lead window) and proactively refreshes expired/expiring tokens via isolated `agy usage --json` before stopping the desktop app (aborting and flagging re-auth on hard `invalid_grant`/verification errors, while gracefully falling back to cached credentials if `agy` is unavailable or times out). Graceful shutdown waits **6.5 seconds** (exceeding Antigravity Electron's 5-second internal `language_server` shutdown timeout) before force-stopping. Credential swap routes by the target blob's `unified` flag, updates `~/.gemini/antigravity-unified-session` (or `jetski-standalone-oauth-token-unified-session` when `AGY_CLI_FORCE_FILE_TOKEN_STORAGE` is set), respects the 1-hour `~/.gemini/cache/antigravity-keyring-unavailable` timeout marker, syncs initialized `~/.gemini/antigravity-cli/`, removes `<Antigravity profile>/credential-user-scope`, cleans up the stale opposite slot (OS keyring `gemini:antigravity` ↔ `gemini:antigravity-unified`, opposite fallback file, and opposite CLI token file) **after** verified write, and updates `agy.onboarding.lastLoginUsername` in `<Antigravity profile>/app_storage.json`. Matching Codex Desktop switch semantics, Antigravity Desktop is only relaunched when it was already running before the switch (`app_not_running` otherwise). On macOS, standalone `~/.gemini/bin/agy --hub --app_data_dir antigravity` processes are stopped and restarted alongside `Antigravity.app`.
- **Automatic Local-Callback OAuth (`src-tauri/src/adapters/antigravity/oauth.rs`)**: Unless the user explicitly chooses manual paste (`manual = true`), `agy login` runs without `--no-browser` on both Windows and macOS/Linux so it starts its loopback `http://localhost:<port>/auth/callback` listener, while preventing auto-launch of the default browser (empty `PATH` blocking `rundll32` on Windows; a `0o700` `open`/`xdg-open` no-op shim prepended to `PATH` on Unix so `/usr/bin/security` and the rest of `PATH` stay intact).
