//! Windows in-place passive update via Tauri NSIS (`/P /UPDATE /R`) or MSI (`/passive`).
//!
//! Passing `/P /UPDATE /R` to Tauri's NSIS setup executable skips the interactive wizard and
//! completely bypasses the uninstall-before-install step (`PageLeaveReinstall`), overwriting
//! files in-place while preserving shortcuts and settings, then auto-relaunching the app.

use std::path::Path;

#[cfg(target_os = "windows")]
use std::time::Duration;
#[cfg(target_os = "windows")]
use tauri::AppHandle;

#[cfg(target_os = "windows")]
use crate::error::{AppError, AppResult};

#[cfg(target_os = "windows")]
use super::UpdateInstallOutcome;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsInstallKind {
    Nsis,
    Msi,
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WindowsUpdateInvocation {
    pub(super) executable: String,
    pub(super) parameters: String,
}

/// Infers whether the running Windows installation came from NSIS or WiX MSI so in-app updates
/// pick the matching package format and never trigger a cross-installer uninstall cycle.
pub fn infer_windows_install_kind_from_exe(exe_path: &Path) -> WindowsInstallKind {
    // Tauri's NSIS bundle always writes `uninstall.exe` alongside the main binary.
    if exe_path
        .parent()
        .is_some_and(|dir| dir.join("uninstall.exe").is_file())
    {
        return WindowsInstallKind::Nsis;
    }
    let normalized = exe_path
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    if normalized.contains("/program files/") || normalized.contains("/program files (x86)/") {
        return WindowsInstallKind::Msi;
    }
    WindowsInstallKind::Nsis
}

pub(super) fn detect_windows_install_kind() -> WindowsInstallKind {
    #[cfg(target_os = "windows")]
    {
        std::env::current_exe()
            .map(|p| infer_windows_install_kind_from_exe(&p))
            .unwrap_or(WindowsInstallKind::Nsis)
    }
    #[cfg(not(target_os = "windows"))]
    {
        WindowsInstallKind::Nsis
    }
}

/// Builds the executable + parameter string passed to `ShellExecuteW` for in-place upgrade.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(super) fn build_windows_update_invocation(
    file_path: &Path,
    lower_asset_name: &str,
) -> WindowsUpdateInvocation {
    let path_str = file_path.to_string_lossy().to_string();
    if lower_asset_name.ends_with(".msi") {
        let msiexec = std::env::var("SYSTEMROOT")
            .map(|root| format!("{root}\\System32\\msiexec.exe"))
            .unwrap_or_else(|_| "msiexec.exe".to_owned());
        let escaped = path_str.replace('"', "\"\"");
        WindowsUpdateInvocation {
            executable: msiexec,
            parameters: format!("/i \"{escaped}\" /passive /promptrestart AUTOLAUNCHAPP=True"),
        }
    } else {
        // `/P`: passive progress bar only (no Welcome/Reinstall/Directory/Finish prompts)
        // `/UPDATE`: skips `reinst_uninstall`, overwrites in place & preserves shortcuts/autostart
        // `/R`: auto-relaunch updated Switchyard as current user on completion
        WindowsUpdateInvocation {
            executable: path_str,
            parameters: "/P /UPDATE /R".to_owned(),
        }
    }
}

#[cfg(target_os = "windows")]
fn to_wide_null(s: &str) -> Vec<u16> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(target_os = "windows")]
pub(super) fn apply_windows_update(
    app: &AppHandle,
    file_path: &Path,
    lower_asset_name: &str,
) -> AppResult<UpdateInstallOutcome> {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;

    let invocation = build_windows_update_invocation(file_path, lower_asset_name);
    let verb = to_wide_null("open");
    let file_wide = to_wide_null(&invocation.executable);
    let params_wide = to_wide_null(&invocation.parameters);

    // SAFETY: All wide strings are null-terminated and live across the synchronous `ShellExecuteW` call.
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file_wide.as_ptr()),
            PCWSTR(params_wide.as_ptr()),
            PCWSTR::null(),
            SW_SHOW,
        )
    };
    let code = result.0 as isize;
    if code <= 32 {
        return Err(AppError::InvalidInput(format!(
            "启动 Windows 原地更新程序失败（错误码 {code}）"
        )));
    }

    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(250)).await;
        handle.exit(0);
    });

    Ok(UpdateInstallOutcome {
        mode: "self_restarting".to_owned(),
        message: "更新校验通过，正在原地覆盖更新并自动重启 Switchyard…".to_owned(),
        file_path: file_path.to_string_lossy().to_string(),
    })
}
