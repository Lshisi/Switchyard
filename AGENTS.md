# Switchyard · Agent Guide

Cross-platform AI coding account, model, and usage workbench for **Codex** and **Antigravity Desktop** (macOS Apple Silicon / Intel & Windows x64).
Stack: **Tauri v2** (`src-tauri`, Rust 2021) + **React 19 / TypeScript / Tailwind CSS v4** (`src`) + **SQLite (`rusqlite`)**.

> This file is a shallow entry point. Keep it concise (~80 lines). Load topic docs in `docs/` **only** when the task touches that area.

## Commands (run from repo root)

```bash
pnpm install                                                       # Install frontend deps
pnpm build                                                         # tsc + vite build -> dist/
pnpm tauri dev                                                     # Desktop dev with hot reload
cargo test --manifest-path src-tauri/Cargo.toml                    # Rust unit tests
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
```

## Non-Negotiable Rules

### Always
- **Read workspace skills first** when touching Rust or Tauri code:
  - Rust idioms / error handling / tests: [.agents/skills/rust-best-practices/SKILL.md](.agents/skills/rust-best-practices/SKILL.md)
  - Tauri v2 commands / capabilities / IPC: [.agents/skills/tauri-v2/SKILL.md](.agents/skills/tauri-v2/SKILL.md)
- **Preserve official-account zero-proxy guarantee**: Official Codex and Antigravity accounts must always talk directly to official endpoints / native CLIs (`codex`, `agy`). Only user-enabled third-party relay providers use the local `127.0.0.1` gateway.
- **Snapshot & atomic-write external configs**: Any write to `~/.codex/*`, Antigravity native credentials, or private vault files must go through `core::atomic_config` and create a backup snapshot first.
- **Keep Tauri IPC & capabilities in sync**: Every new `#[tauri::command]` must be registered in `tauri::generate_handler![]` (`src-tauri/src/lib.rs`), and any new window/plugin API must be explicitly allowed in `src-tauri/capabilities/default.json`.
- **Maintain macOS ↔ Windows parity**: When changing window chrome, tray popover, process detection, or updater logic on one OS, explicitly verify you do not break the other OS (see `docs/desktop-platform.md`).
- **Verify changes honestly**: Run `pnpm build` and `cargo test` for modified layers, and report exact pass/fail or skipped checks.

### Never
- Never log, print, commit, or embed user secrets, OAuth tokens, API keys, TOTP secrets, or personal config paths.
- Never route official account traffic through a local proxy or weaken TLS / checksum verification (`SHA-256` on updates and CLI installs).
- Never commit, push, tag, or bump release versions (`package.json`, `Cargo.toml`, `tauri.conf.json`) without explicit user authorization.
- Never bloat this file with changelogs, temporary notes, or file-by-file code walkthroughs.

## On-Demand Docs (`docs/`)

Load only the document relevant to your current task:

| Task Scope | Read |
| --- | --- |
| Directory layout, module boundaries, Vault/SQLite, OAuth/logout guards, LAN sync, relay gateway | [docs/architecture.md](docs/architecture.md) |
| Window chrome (macOS Overlay vs Windows custom titlebar), tray popover (`NSPanel` vs Win32 transparent shadow), single-instance, Keychain/CLI quirks | [docs/desktop-platform.md](docs/desktop-platform.md) |
| Version bump checklist, GitHub Actions release pipeline (`release.yml` / `ci-cache.yml`), self-updater asset naming, commit style | [docs/release.md](docs/release.md) |

## Maintenance

- Update the corresponding `docs/*.md` in the same change whenever an architectural invariant, platform workaround, or release contract changes.
- Keep `README.md` / `README_EN.md` focused on end-user features and installation; keep agent rules and internal contracts here and in `docs/`.
