//! macOS atomic `.app.tar.gz` self-replace + automatic relaunch (with `.dmg` fallback).

use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::{fs, path::Path, time::Duration};

#[cfg(target_os = "macos")]
use tauri::{AppHandle, Emitter};

#[cfg(target_os = "macos")]
use crate::error::{AppError, AppResult};

#[cfg(target_os = "macos")]
use super::{UpdateInstallOutcome, UpdateProgressEvent};

/// Detects whether the current executable is running inside a macOS `.app` bundle
/// (e.g., `/Applications/Switchyard.app/Contents/MacOS/switchyard`).
pub(super) fn detect_macos_app_bundle() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let exe = std::env::current_exe().ok()?;
        let macos_dir = exe.parent()?;
        if macos_dir.file_name().and_then(|s| s.to_str()) != Some("MacOS") {
            return None;
        }
        let contents_dir = macos_dir.parent()?;
        if contents_dir.file_name().and_then(|s| s.to_str()) != Some("Contents") {
            return None;
        }
        let app_dir = contents_dir.parent()?;
        if app_dir.extension().and_then(|s| s.to_str()) == Some("app") {
            return Some(app_dir.to_path_buf());
        }
        None
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
pub(super) fn apply_macos_update(
    app: &AppHandle,
    file_path: &Path,
    lower_asset_name: &str,
) -> AppResult<UpdateInstallOutcome> {
    if lower_asset_name.ends_with(".app.tar.gz") {
        if let Some(current_app_bundle) = detect_macos_app_bundle() {
            let staging = file_path
                .parent()
                .unwrap_or_else(|| Path::new("/tmp"))
                .join("staging-app");
            let _ = fs::remove_dir_all(&staging);
            fs::create_dir_all(&staging)?;

            let status = std::process::Command::new("/usr/bin/tar")
                .args(["-xzf"])
                .arg(file_path)
                .arg("-C")
                .arg(&staging)
                .status()
                .map_err(|e| AppError::InvalidInput(format!("解压更新包失败: {e}")))?;
            if !status.success() {
                return Err(AppError::InvalidInput("解压 .app.tar.gz 更新包失败".to_owned()));
            }

            let new_app = fs::read_dir(&staging)?
                .flatten()
                .map(|e| e.path())
                .find(|p| p.extension().and_then(|ext| ext.to_str()) == Some("app"))
                .ok_or_else(|| {
                    AppError::InvalidInput("更新包中未找到 .app 应用目录".to_owned())
                })?;

            let pid = std::process::id();
            let target_str = current_app_bundle.to_string_lossy().to_string();
            let new_str = new_app.to_string_lossy().to_string();
            let backup_str = format!("{target_str}.prev");

            // Detached handoff waits for current process exit, swaps bundle atomically, and relaunches.
            let script = r#"
PID="$1"
SRC="$2"
DST="$3"
BAK="$4"
for _ in $(seq 1 40); do
  if ! kill -0 "$PID" 2>/dev/null; then break; fi
  sleep 0.2
done
rm -rf "$BAK"
if mv "$DST" "$BAK" && mv "$SRC" "$DST"; then
  rm -rf "$BAK"
  /usr/bin/open -n "$DST"
else
  if [ -d "$BAK" ] && [ ! -d "$DST" ]; then mv "$BAK" "$DST"; fi
fi
"#;
            std::process::Command::new("/bin/sh")
                .args([
                    "-c",
                    script,
                    "switchyard-updater",
                    &pid.to_string(),
                    &new_str,
                    &target_str,
                    &backup_str,
                ])
                .spawn()
                .map_err(|e| AppError::InvalidInput(format!("启动自动替换脚本失败: {e}")))?;

            let handle = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(350)).await;
                handle.exit(0);
            });

            return Ok(UpdateInstallOutcome {
                mode: "self_restarting".to_owned(),
                message: "更新校验通过，正在自动替换并重启 Switchyard…".to_owned(),
                file_path: file_path.to_string_lossy().to_string(),
            });
        }
    }

    // Fallback: open `.dmg` (or downloaded archive) directly in Finder
    std::process::Command::new("/usr/bin/open")
        .arg(file_path)
        .spawn()
        .map_err(|e| AppError::InvalidInput(format!("打开安装包失败: {e}")))?;

    let _ = app.emit(
        "switchyard://update-progress",
        UpdateProgressEvent {
            stage: "ready".to_owned(),
            downloaded_bytes: 0,
            total_bytes: None,
            percent: Some(100),
        },
    );

    Ok(UpdateInstallOutcome {
        mode: "opened_installer".to_owned(),
        message: "安装包已下载并打开，请将 Switchyard 拖入应用程序覆盖更新".to_owned(),
        file_path: file_path.to_string_lossy().to_string(),
    })
}
