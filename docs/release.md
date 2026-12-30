# Release & CI Contract

Read this when bumping versions, cutting a release, or modifying GitHub Actions workflows or the in-place updater.

## Version Bump Checklist

All **4** version locations must stay in lockstep:

1. `package.json` (`"version"`)
2. `src-tauri/tauri.conf.json` (`"version"`)
3. `src-tauri/Cargo.toml` (`version` under `[package]`)
4. `src-tauri/Cargo.lock` (`version` for `name = "switchyard"` — synced automatically by `cargo test` / `cargo check`)

> Never bump these during feature development; bump only when explicitly preparing a release commit/tag.

## Git & Commit Style

- Use Conventional Commits: `feat(scope): ...`, `fix(scope): ...`, `ci(scope): ...`, `docs(scope): ...`, `chore(release): ...`.
- GitHub Releases uses `generate_release_notes: true`, so clear commit subjects directly shape published release notes.

## GitHub Actions Pipelines

- **`.github/workflows/release.yml`** (triggered by pushing tag `v*` or `workflow_dispatch`):
  - `build-macos`: runs on a **single** `macos-latest` runner to minimize arm64 runner-queue contention, executes `cargo test --release` for `aarch64-apple-darwin`, sequentially builds `aarch64-apple-darwin` and `x86_64-apple-darwin`, collects `.dmg` installers, and packages `Switchyard_${VER}_{aarch64,x64}.app.tar.gz` for macOS self-updates.
  - `build-windows`: runs `cargo test --release` and builds x64 NSIS (`*-setup.exe`) and MSI (`*.msi`) installers on a single `windows-latest` runner.
  - `publish`: waits for `build-macos` and `build-windows`, generates `SHA256SUMS.txt` over all artifacts, and publishes the GitHub Release.
  - Total release runners: 1 `macos-latest` + 1 `windows-latest` (+ lightweight `ubuntu-latest` publish). Includes `CARGO_NET_RETRY=5` and 3-attempt `pnpm install` retries.
- **`.github/workflows/auto-retry-release.yml`** (triggered by `workflow_run` when `Release Switchyard` completes with `failure` or `cancelled`):
  - Runs on `ubuntu-latest` with `permissions: actions: write, checks: read, contents: read` and inspects job annotations to distinguish hosted-runner acquisition failures (`The job was not acquired by Runner`), transient step failures, and manual user cancellations.
  - Never retries manual cancellations; auto-reruns failed jobs via `POST /actions/runs/{id}/rerun-failed-jobs` (reusing already-succeeded platform artifacts) up to 4 total attempts for runner acquisition failures (30s/60s/90s backoff) and up to 2 total attempts for general job failures, monitoring until completion so multi-attempt retries work even under `GITHUB_TOKEN` recursion rules.
- **`.github/workflows/ci-cache.yml`** (triggered by pushes to `main` touching `Cargo.toml`, `Cargo.lock`, `package.json`, `pnpm-lock.yaml`, or workflow files):
  - Runs a lightweight `ubuntu-latest` `check` job first and skips warming automatically if `HEAD` already carries a `v*` release tag or if only Switchyard's own version metadata changed (preventing macOS runner contention with `release.yml`).
  - Otherwise pre-compiles release dependencies into `swatinem/rust-cache` under `shared-key: release-macos-universal` (single macOS runner for both `aarch64` + `x64`) and `release-x86_64-pc-windows-msvc` so tag builds restore warm caches (`save-if: "false"` in `release.yml`).

## Self-Updater Asset Naming Contract

`src-tauri/src/core/updater/` depends on these exact release artifact names and `SHA256SUMS.txt`:

- macOS self-replace archive: `Switchyard_<version>_aarch64.app.tar.gz` / `Switchyard_<version>_x64.app.tar.gz` (fallback `.dmg`)
- Windows installers: NSIS (`*_x64-setup.exe`, upgraded with `/P /UPDATE /R`) and MSI (`*_x64_en-US.msi` / `*.msi`, upgraded with `/passive`)
- Checksums: `SHA256SUMS.txt` (mandatory SHA-256 verification before installing)

Do not rename release artifacts in `release.yml` without updating `src-tauri/src/core/updater/github.rs` and its unit tests in the same change.

## Standard Release Sequence (requires explicit user confirmation)

```bash
# 1. Verify clean build & tests
pnpm build
cargo test --manifest-path src-tauri/Cargo.toml

# 2. Bump the 4 version files (sync Cargo.lock via cargo test)
# 3. Commit, create annotated tag, and push
git commit -m "chore(release): bump version to vX.Y.Z"
git tag -a vX.Y.Z -m "Release vX.Y.Z"
git push origin main vX.Y.Z
```
