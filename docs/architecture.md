# Switchyard Architecture & Core Invariants

Read this when working on backend modules, frontend feature structure, credential storage, OAuth/logout flows, relay routing, or LAN sync.

## Directory Boundaries

```text
src/
├── App.tsx                  # Main window shell, custom Windows titlebar, top-level view switcher & toast
├── main.tsx                 # Dual-entry bootstrap: normal main window vs `?view=tray` popover
├── components/              # Shared / standalone views (TrayPopover, UsageView, PelicanView, modals)
├── features/
│   ├── codex/               # Codex accounts, relay providers, model catalog, isolated instances
│   ├── antigravity/         # Antigravity accounts, agy CLI install banner/settings, warmup tab
│   ├── library/             # Resource Library: multi-agent MCP servers & Skills management
│   ├── oauth/               # Dual-platform OAuth login modal
│   └── settings/            # General, LAN sync, backups, external import, logs
├── lib/                     # Typed Tauri invoke wrapper (`api.ts`), formatting helpers
└── styles/app.css           # Monochrome "One Quiet Surface" CSS variables & component tokens

src-tauri/src/
├── lib.rs                   # Tauri builder, startup setup, window events, `generate_handler![]`
├── commands/                # Thin Tauri IPC command handlers grouped by domain
├── adapters/
│   ├── codex/               # auth_store, oauth, quota, app_server reload, relay, 127.0.0.1 gateway, thread_migration, instances, pelican
│   └── antigravity/         # credential switch, oauth, process relaunch, quota (`agy usage --json`), warmup (`agy acp`), cli_install
├── core/
│   ├── db.rs                # SQLite schema, migrations, accounts/providers/models/backups/logs
│   ├── vault.rs             # AES-256-GCM envelope vault (single 32-byte master key)
│   ├── atomic_config.rs     # Same-dir temp + fsync + rename (+ 0600 on Unix) & backup snapshots
│   ├── scheduler.rs         # Magpie-style staggered auto-refresh + 30s anti-rate-limit cooldown + Codex/Antigravity warmup
│   ├── warmup.rs            # Scheduled 5h/weekly & multi-account relay warmup (Codex + Antigravity) with credit-exhaustion guard
│   ├── usage.rs             # Zero-proxy incremental local log scanner with mtime cache
│   ├── importer.rs          # Magpie (incl. library.json) & Cockpit Tools preview/commit migration
│   ├── library/             # Resource Library (MCP sync/health-check, Skills store/importers, project bindings)
│   ├── lan_sync/            # E2E encrypted 6-digit LAN pairing & tiered sync (TUN/proxy bypass)
│   └── updater/             # GitHub Releases check, SHA-256 verify, macOS/Windows in-place update
└── tray/                    # System tray menu, tooltip, macOS NSPanel & Windows/Linux popover
```

## Security & Data Invariants

1. **Zero-Proxy Official Policy**:
   - Official Codex accounts switch `~/.codex/auth.json` (and official mode in `config.toml`) directly, reload `codex app-server`, and run quota/Pelican checks via native official pathways.
   - Official Antigravity accounts switch native credentials, cleanly relaunch Antigravity Desktop, query quotas via isolated `agy usage --json`, and execute optional 5h/weekly warmup via sandboxed official `agy acp` (no proxy, no tool/fs/terminal permissions).
   - The local `127.0.0.1` gateway (`adapters/codex/gateway.rs`) is used **exclusively** when the user activates multi-provider third-party relay mode (6-byte slug `swyard`, with legacy `switchyard_gateway` recognition).
   - **Zero-Byte-Shift Codex Thread Migration (`adapters/codex/thread_migration.rs`)**: Switching between Official (`openai`) and Relay (`swyard`) migrates Switchyard/official Codex threads in both `state_<N>.sqlite` (`threads.model_provider`) and rollout JSONL line 0 (`session_meta.payload.model_provider`) while leaving unrelated third-party provider threads (e.g. `magpie`) untouched. Because `history_mode = "paginated"` stores absolute byte offsets in `thread_history_1.sqlite`, `swyard` matches `"openai"`'s exact 6-byte length (and shrinking legacy `switchyard_*` slugs pads with ASCII spaces) so line 0 is rewritten in-place with 0-byte shift. Returning to Official also clears relay-prefixed `<prefix>/<model>` slugs in `config.toml` and migrated `threads.model`.
2. **Encrypted LocalVault (`core/vault.rs`)**:
   - All secrets (OAuth blobs, provider API keys, account passwords, 2FA TOTP seeds, LAN peer shared keys) are stored as AES-256-GCM envelopes under `<app_data_dir>/vault/`.
   - Uses a single 32-byte master key (`0600` local `vault.key` by default to eliminate macOS Keychain prompt storms; optional OS keyring toggle in settings).
3. **Atomic Writes & Pre-Write Snapshots (`core/atomic_config.rs`)**:
   - Never use `fs::write` directly on user configs or vault files. Always write via same-directory temp file + fsync + rename, and snapshot external Codex/Antigravity configs before mutating.
4. **Logout & Stale-Refresh Guard (`token_generation`)**:
   - Logging out an account (`logout_account`) revokes local vault credentials while preserving notes/metadata, and bumps `token_generation` in SQLite so any in-flight quota refresh cannot write stale credentials back.
   - OAuth callbacks must verify the expected/authenticated email before importing native credentials so an older local login cannot silently hijack the target account.
5. **LAN Sync Network Hygiene (`core/lan_sync/`)**:
   - Enumerating local LAN IPs must filter out virtual/TUN fake IPs (e.g. Clash `198.18.0.0/15`).
   - LAN sync HTTP clients must explicitly bypass system HTTP/SOCKS proxies (`no_proxy()`).
6. **Resource Library Native-Direct & Ownership Policy (`core/library/`)**:
   - MCP servers and Skills sync strictly via native agent config files (never routing official clients through a local MCP proxy): Codex TOML (`~/.codex/config.toml`), Antigravity JSON (`~/.gemini/config/mcp_config.json`, remote `serverUrl`), and optional detected Claude Code / Cursor / Gemini CLI configs.
   - Sensitive MCP `env` / `headers` are sealed in `LocalVault` (AES-256-GCM) rather than stored plaintext in SQLite.
   - Every external MCP config mutation passes through `core::atomic_config` with pre-write backup snapshots; ownership is tracked in `library_applied` so user-managed entries are never overwritten or removed.
   - Because Antigravity (`agy` / Desktop) rejects reading `SKILL.md` through symlinks, Antigravity (and shared project `.agents/skills` when Antigravity is bound) always receives hash-verified real directory copies marked with `.switchyard-skill.json`.

## IPC & State Conventions

- **Serde naming**: Rust structs sent to/from frontend use `#[serde(rename_all = "camelCase")]`.
- **State locking**: Keep `AppState.core` (`Mutex<CoreState>`) lock scopes minimal — never hold the mutex across `.await` points or slow network/process calls.
- **Error boundaries**: Return `AppResult<T>` (`src-tauri/src/error.rs`) from commands; avoid `.unwrap()` / `.expect()` in production paths.
- **Frontend API**: Centralize all `invoke(...)` calls in `src/lib/api.ts` and shared domain types in `src/types/domain.ts`.
