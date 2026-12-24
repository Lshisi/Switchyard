<div align="center">
  <img src="src-tauri/icons/128x128@2x.png" width="84" height="84" alt="Switchyard Logo" />

  <h1>Switchyard</h1>

  <p>
    <a href="README.md">简体中文</a> · <b>English</b>
  </p>

  <p>
    <strong>The local-first desktop workbench for power AI coding developers — 100% zero-proxy direct official accounts, unified multi-relay routing, and real-time Codex &amp; Antigravity quota &amp; usage tracking in one native app.</strong>
  </p>

  <p>
    Stop juggling <code>auth.json</code> backups, risking account bans with MITM proxies, editing <code>config.toml</code> for every relay, and guessing how many tokens you actually burned.<br />
    Built natively with <b>Rust + Tauri 2 + React</b>. Ultra-lightweight menu-bar companion for <b>macOS (Apple Silicon / Intel)</b> and <b>Windows</b>.
  </p>

  <p>
    <a href="https://github.com/Lshisi/Switchyard/releases/latest">
      <img src="https://img.shields.io/github/v/release/Lshisi/Switchyard?style=flat-square&color=111827&label=Release" alt="Latest Release" />
    </a>
    <img src="https://img.shields.io/badge/Platform-macOS%20%7C%20Windows-374151?style=flat-square" alt="Platform" />
    <img src="https://img.shields.io/badge/Official%20Accounts-100%25%20Direct%20(Zero%20Proxy)-059669?style=flat-square" alt="Zero Proxy" />
    <img src="https://img.shields.io/badge/Stack-Tauri%202%20%C2%B7%20Rust%20%C2%B7%20React-4b5563?style=flat-square" alt="Tech Stack" />
    <a href="https://github.com/Lshisi/Switchyard/stargazers">
      <img src="https://img.shields.io/github/stars/Lshisi/Switchyard?style=flat-square&color=111827" alt="GitHub Stars" />
    </a>
  </p>

  <p>
    <a href="#why-switchyard">Why Switchyard</a> ·
    <a href="#feature-tour">Feature Tour</a> ·
    <a href="#30-second-install">Quick Install</a> ·
    <a href="#security--zero-proxy-guarantee">Security</a> ·
    <a href="#development--build">Build from Source</a>
  </p>

  <br />

  <img src="assets/screenshots/codex-accounts.png" width="760" alt="Switchyard Codex Account Pool and Real-Time Quotas" />
</div>

---

## Why Switchyard?

If you code daily with **Codex (official Plus / Team / Pro subscriptions + third-party API relays)** and **Antigravity Desktop (Gemini / Claude)**, you already know the friction:

| Daily Frustration | Traditional Proxies / Manual Tweaks | How Switchyard Solves It |
| :--- | :--- | :--- |
| **Account ban anxiety** | Local MITM proxies intercept official traffic and introduce proxy fingerprints | **100% direct official traffic, zero proxy**: standard native credential swaps, plus isolated official CLI calls for quota checks & benchmarks |
| **Flow-breaking account switches** | Manually copying `auth.json`, killing processes, and relaunching clients | **One-click switch + seamless reload**: automatically hot-reloads `codex app-server` and cleanly relaunches Antigravity Desktop |
| **Single-relay `config.toml` lock-in** | Switching between OpenRouter, DeepSeek, or custom gateways means hand-editing TOML every time | **Lightweight local relay aggregator**: routes *only* enabled third-party API relays through `127.0.0.1` so **one Codex window accesses every enabled relay model at once** |
| **Can't run multiple accounts side-by-side** | One global session forces constant context switching | **Isolated multi-instance launcher**: spin up directory-isolated Codex windows for any official account or relay, with WAL-safe project/session sync and shared `skills / rules` |
| **Blind to token spend & subscription ROI** | No clue how many tokens were used, cache hit rates, or equivalent API value | **Zero-proxy local usage dashboard**: incrementally scans local Codex & Antigravity session logs for daily trends, model breakdowns, and equivalent API cost |
| **Suspecting silent relay model downgrades** | Hard to verify whether a relay actually serves the model you paid for | **Built-in "Pelican on a Bicycle" SVG benchmark**: align official CLI and multiple relays on the exact same model to compare 2D SVG output, TTFT, and `tok/s` side-by-side |
| **Manually checking quotas** | Opening the app and clicking refresh repeatedly — or hitting a 5h limit mid-task | **Monochrome menu-bar popover + scheduled background refresh**: glance at Codex & Gemini remaining quotas anytime without interrupting your editor |

---

## Feature Tour

### 1. Minimalist Menu-Bar Popover — Glance at Quotas Anytime

<table>
  <tr>
    <td width="270" align="center" valign="middle">
      <img src="assets/screenshots/tray-popover.png" width="248" alt="Switchyard Menu Bar Quota Popover" />
    </td>
    <td valign="middle">
      <ul>
        <li><b>Native monochrome aesthetic</b>: compact, distraction-free menu-bar popover designed to blend cleanly into macOS and Windows.</li>
        <li><b>Codex + Gemini at a glance</b>: live 5-hour and weekly remaining percentages plus reset countdowns for both active accounts.</li>
        <li><b>Smart Magpie-style auto-refresh</b>: fetches on startup, every 5 minutes for active accounts, every 15 minutes for pooled accounts, and immediately after reset boundaries — protected by a 30s anti-spam cooldown.</li>
        <li><b>Effortless window control</b>: closes cleanly to tray; click the macOS Dock icon or popover footer to pop the main window right back up.</li>
      </ul>
    </td>
  </tr>
</table>

---

### 2. Codex & Antigravity Account Pools — Native Direct Auth + Encrypted 2FA Vault

<div align="center">
  <img src="assets/screenshots/antigravity-accounts.png" width="760" alt="Antigravity Desktop Official Accounts and Dual-Family Quotas" />
</div>

- **Codex Official Pool**: import your current local login in one click or add more accounts via official browser OAuth; inspect **5h / Weekly / Spark quotas** and reset timers; toggle accounts enabled/disabled without losing credentials.
- **Antigravity Desktop Pool**: reads local desktop state natively and queries **Gemini & Claude 5h / weekly quotas** via isolated `agy usage --json` CLI calls; switching accounts automatically terminates and relaunches Antigravity Desktop with zero macOS Accessibility or Keychain prompts.
- **Built-in Password & Offline 2FA Vault**: store account notes, passwords, recovery emails, and **TOTP 2FA secrets** encrypted with AES-256-GCM — generate live 6-digit codes with one-click copy and auto-clearing clipboard. Toggle **one-click privacy masking** in the top bar before screen sharing or recording.

---

### 3. Multi-Relay Aggregator & Drag-and-Drop Model Catalog

<div align="center">
  <img src="assets/screenshots/codex-relays.png" width="760" alt="Codex Multi-Relay Providers and Drag-and-Drop Model Ordering" />
</div>

- **Strict Official vs. Relay Separation**: official accounts never touch any proxy. Enable multiple third-party Responses API relays (e.g., OpenRouter, DeepSeek) and toggle **Relay Mode** to aggregate all their enabled models behind a lightweight local `127.0.0.1` router inside a single Codex window.
- **WYSIWYG Model Catalog**: fetch official and relay models with one click, customize per-model context windows (`128K / 272K / 400K`), toggle visibility, **drag-and-drop to reorder**, and sync the exact ordering directly into Codex.

---

### 4. Local Dual-Platform Usage & Equivalent Cost Dashboard

<div align="center">
  <img src="assets/screenshots/usage-dashboard.png" width="760" alt="Codex and Antigravity Local Usage and Cost Dashboard" />
</div>

- **Zero-Proxy Incremental Scanner**: parses local Codex and Antigravity session logs directly with file-`mtime` caching — instant refreshes without intercepting a single network packet.
- **Actionable Breakdown**: filter by `Today / 7d / 30d / All` and `All / Codex / Gemini` to inspect **equivalent API spend (`$ USD` / `¥ CNY`), total tokens, prompt cache hit rate, stacked daily trends, and per-model cost/token rankings**.

---

### 5. "Pelican Riding a Bicycle" SVG Model Benchmark

<div align="center">
  <img src="assets/screenshots/pelican-benchmark.png" width="760" alt="Pelican Riding a Bicycle SVG Side-by-Side Model Benchmark" />
</div>

- **Spot Silent Model Downgrades Visually**: select any mix of official accounts and relays, click **same-model alignment** to lock everyone onto the same model ID, and configure reasoning effort (`Low / Medium / High`) per target.
- **Zero-Risk Official Execution + Background Persistence**: official targets run strictly via isolated `codex exec` CLI while relays stream directly; runs continue in the background even when you switch tabs, then group by model to compare **2D SVG quality, TTFT, total latency, and throughput (`tok/s`)** side-by-side.

---

## More Productivity Details Out of the Box

- **Isolated Multi-Instance Launcher**: spin up separate Codex config & user-data directories for any official account or relay, with WAL-safe project/session syncing from your primary workspace and optional sharing of `skills`, `rules`, and `AGENTS.md`.
- **Automated Codex Warmup**: schedule daily or post-reset warmup pings so your 5-hour quota window starts rolling before you sit down to code, complete with low-balance guardrails.
- **LAN End-to-End Encrypted Sync**: pair two machines on your local network (macOS ↔ Windows supported) with a 6-digit pairing code to sync relays, encrypted account notes, or Codex credentials with fine-grained per-peer policies — zero cloud servers involved.
- **One-Click Migration & Auto-Backups**: preview and import existing accounts/providers from **Magpie** and **Cockpit Tools**; every local config write automatically creates a SHA-256 snapshot you can roll back anytime.
- **Magpie-Style In-App Updates**: quiet background checks against GitHub Releases, streaming in-app download with `SHA-256` verification, and atomic `.app` replacement + relaunch on macOS.

---

## 30-Second Install

### Option 1: macOS One-Line Installer (Recommended — No Gatekeeper Quarantine)

Automatically detects Apple Silicon (`arm64`) or Intel (`x64`), verifies `SHA-256`, and installs to `/Applications/Switchyard.app`:

```bash
curl -fsSL https://raw.githubusercontent.com/Lshisi/Switchyard/main/scripts/install.sh | sh
```

### Option 2: Manual Download (macOS / Windows)

Grab the latest build from [**GitHub Releases**](https://github.com/Lshisi/Switchyard/releases/latest):

| OS | Architecture | Installer |
| :--- | :--- | :--- |
| **macOS** | Apple Silicon (M1 / M2 / M3 / M4) | `Switchyard_*_aarch64.dmg` |
| **macOS** | Intel | `Switchyard_*_x64.dmg` |
| **Windows** | x64 (Windows 10 / 11) | `Switchyard_*_x64-setup.exe` / `.msi` |

> **macOS Gatekeeper Note for Manual `.dmg` Downloads**
> This community open-source build is not notarized with a paid Apple Developer certificate yet. If macOS warns *"unverified developer"* or *"app is damaged"* after dragging `Switchyard.app` into `/Applications`, run once in Terminal:
> ```bash
> xattr -cr /Applications/Switchyard.app
> ```
> Future upgrades via Switchyard's built-in updater won't require this step again.

---

## Security & Zero-Proxy Guarantee

Switchyard is engineered around **Local-First & Zero-Proxy-for-Official**:

- **100% Local, Zero Telemetry**: all accounts, credentials, API keys, usage analytics, and benchmark logs stay strictly on your machine. No backend servers, no analytics pings.
- **Official Traffic Is Never Proxied**: Codex official accounts and Antigravity Desktop always connect straight to official endpoints — no TLS interception, no header rewriting, no proxy fingerprint.
- **AES-256-GCM Vault with Zero Keychain Nag**: passwords, 2FA secrets, API keys, and tokens are encrypted at rest in a local SQLite vault backed by a `0600` local master keyfile by default (OS keychain optional), eliminating repeated macOS keychain unlock popups.
- **Snapshot Before Every Write**: every edit to `~/.codex/config.toml`, `auth.json`, or Antigravity state creates a hashed backup snapshot for instant rollback.

---

## Development & Build

Prerequisites: Node.js 20+, `pnpm`, and Rust stable toolchain.

```bash
# 1. Install frontend dependencies
pnpm install

# 2. Launch desktop app in dev mode with hot reload
pnpm tauri dev

# 3. Run Rust unit tests & strict Clippy checks
cargo test --manifest-path src-tauri/Cargo.toml
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings

# 4. Build production bundle & installers
pnpm build
pnpm tauri build
```

---

## Acknowledgements

Switchyard's seamless reload workflow, warmup scheduling, minimalist UX, and account vault were inspired by these great open-source projects:

- [yetone/magpie](https://github.com/yetone/magpie)
- [jlcodes99/cockpit-tools](https://github.com/jlcodes99/cockpit-tools)

<div align="center">
  <br />
  <sub>If Switchyard saves you from constant account switching and config wrangling, consider giving it a ⭐️ <b>Star</b>!</sub>
</div>
