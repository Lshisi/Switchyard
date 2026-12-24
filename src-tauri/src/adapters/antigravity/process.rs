use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, Signal, System, UpdateKind};

use crate::error::{AppError, AppResult};
use crate::models::CodexReloadResult;

/// Snapshot of running Antigravity Desktop state captured before stopping it for account switch.
#[derive(Debug, Clone)]
pub struct StoppedAntigravityState {
    pub was_running: bool,
    pub exe_path: Option<PathBuf>,
}

/// Checks if a process matches Antigravity Desktop's hub `language_server` service
/// (strictly excluding standalone persistent/headless CLI daemons).
pub fn is_antigravity_desktop_language_server(exe_path: &str, args: &[String]) -> bool {
    let stem = Path::new(exe_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if !stem.to_ascii_lowercase().starts_with("language_server") {
        return false;
    }
    let has_flag = |f: &str| args.iter().any(|a| a == f);
    let get_opt = |k: &str| -> Option<&str> {
        args.iter().enumerate().find_map(|(i, arg)| {
            if arg == k {
                args.get(i + 1).map(String::as_str)
            } else {
                arg.strip_prefix(k).and_then(|rest| rest.strip_prefix('='))
            }
        })
    };

    get_opt("--app_data_dir") == Some("antigravity")
        && has_flag("--standalone")
        && get_opt("--subclient_type") == Some("hub")
        && !has_flag("--persistent_mode")
        && !has_flag("--headless")
}

fn is_antigravity_desktop_root(exe_path: &str) -> bool {
    let lower = exe_path.to_ascii_lowercase();
    #[cfg(target_os = "macos")]
    {
        lower.ends_with("/antigravity.app/contents/macos/antigravity")
    }
    #[cfg(target_os = "windows")]
    {
        lower.ends_with("\\antigravity.exe")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = lower;
        false
    }
}

fn owned_by_desktop_root(sys: &System, proc_info: &Process) -> bool {
    let mut current = proc_info;
    for _ in 0..10 {
        let Some(parent_pid) = current.parent() else {
            return false;
        };
        let Some(parent) = sys.process(parent_pid) else {
            return false;
        };
        if let Some(exe) = parent.exe().map(Path::to_string_lossy) {
            if is_antigravity_desktop_root(&exe) {
                return true;
            }
        }
        current = parent;
    }
    false
}

fn scan_desktop_processes() -> (Vec<(Pid, PathBuf)>, Vec<Pid>) {
    let mut sys = System::new();
    let refresh = ProcessRefreshKind::nothing()
        .with_exe(UpdateKind::Always)
        .with_cmd(UpdateKind::Always);
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh);

    let mut roots: Vec<(Pid, PathBuf)> = Vec::new();
    let mut ls_pids: Vec<Pid> = Vec::new();

    for (pid, proc_info) in sys.processes() {
        let Some(exe_path) = proc_info.exe() else {
            continue;
        };
        let exe_str = exe_path.to_string_lossy();
        if is_antigravity_desktop_root(&exe_str) {
            roots.push((*pid, exe_path.to_path_buf()));
        }
        let args: Vec<String> = proc_info
            .cmd()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        if is_antigravity_desktop_language_server(&exe_str, &args)
            && owned_by_desktop_root(&sys, proc_info)
        {
            ls_pids.push(*pid);
        }
    }

    (roots, ls_pids)
}

/// Gracefully stops Antigravity Desktop and its desktop-owned `language_server` BEFORE
/// swapping credentials (preventing shutdown token flush from overwriting the new account).
/// Uses POSIX `SIGTERM` rather than AppleScript so macOS never prompts for Automation permission.
pub async fn stop_antigravity_desktop_for_switch() -> StoppedAntigravityState {
    let (roots, ls_pids) = scan_desktop_processes();
    if roots.is_empty() && ls_pids.is_empty() {
        return StoppedAntigravityState {
            was_running: false,
            exe_path: None,
        };
    }

    let saved_exe = roots.first().map(|(_, p)| p.clone());

    // 1. Send polite SIGTERM to desktop root processes first (Electron handles clean exit)
    {
        let mut sys = System::new();
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
        for (pid, _) in &roots {
            if let Some(p) = sys.process(*pid) {
                if p.kill_with(Signal::Term).is_none() {
                    let _ = p.kill();
                }
            }
        }
        for pid in &ls_pids {
            if let Some(p) = sys.process(*pid) {
                if p.kill_with(Signal::Term).is_none() {
                    let _ = p.kill();
                }
            }
        }
    }

    // 2. Wait up to 4.5s for graceful exit
    let deadline = Instant::now() + Duration::from_millis(4500);
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(150)).await;
        let (rem_roots, rem_ls) = scan_desktop_processes();
        if rem_roots.is_empty() && rem_ls.is_empty() {
            return StoppedAntigravityState {
                was_running: true,
                exe_path: saved_exe,
            };
        }
    }

    // 3. Force-stop any remaining desktop root / desktop-owned language_server
    let (rem_roots, rem_ls) = scan_desktop_processes();
    if !rem_roots.is_empty() || !rem_ls.is_empty() {
        let mut sys = System::new();
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
        for (pid, _) in &rem_roots {
            if let Some(p) = sys.process(*pid) {
                let _ = p.kill();
            }
        }
        for pid in &rem_ls {
            if let Some(p) = sys.process(*pid) {
                let _ = p.kill();
            }
        }
        let kill_deadline = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < kill_deadline {
            tokio::time::sleep(Duration::from_millis(120)).await;
            let (r, l) = scan_desktop_processes();
            if r.is_empty() && l.is_empty() {
                break;
            }
        }
    }

    StoppedAntigravityState {
        was_running: true,
        exe_path: saved_exe,
    }
}

/// Automatically launches (or relaunches) Antigravity Desktop after switching credentials
/// so the new account takes effect immediately with zero manual restart required.
pub fn relaunch_antigravity_desktop_after_switch(
    stopped: &StoppedAntigravityState,
) -> CodexReloadResult {
    let launch_res = launch_antigravity_desktop_with_hint(stopped.exe_path.as_deref());
    match launch_res {
        Ok(()) if stopped.was_running => CodexReloadResult {
            status: "restarted".to_owned(),
            needs_manual_restart: false,
            message: "已自动重启 Antigravity 桌面端并生效".to_owned(),
        },
        Ok(()) => CodexReloadResult {
            status: "launched".to_owned(),
            needs_manual_restart: false,
            message: "已自动启动 Antigravity 桌面端".to_owned(),
        },
        Err(_) => CodexReloadResult {
            status: "needs_manual_restart".to_owned(),
            needs_manual_restart: true,
            message: "凭据已切换，未检测到 Antigravity 桌面端，请手动打开客户端".to_owned(),
        },
    }
}

pub fn launch_antigravity_desktop() -> AppResult<()> {
    launch_antigravity_desktop_with_hint(None)
}

fn launch_antigravity_desktop_with_hint(exe_hint: Option<&Path>) -> AppResult<()> {
    #[cfg(target_os = "macos")]
    {
        // Primary: LaunchServices bundle ID (requires zero macOS Automation/Accessibility permissions)
        if Command::new("open")
            .args(["-b", "com.google.antigravity"])
            .status()
            .is_ok_and(|s| s.success())
        {
            return Ok(());
        }
        // Fallback: open explicit .app bundle path if detected from running process or /Applications
        if let Some(app_bundle) = exe_hint
            .and_then(|p| p.parent()) // MacOS
            .and_then(|p| p.parent()) // Contents
            .and_then(|p| p.parent()) // Antigravity.app
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("app"))
        {
            if Command::new("open")
                .arg(app_bundle)
                .status()
                .is_ok_and(|s| s.success())
            {
                return Ok(());
            }
        }
        let default_app = Path::new("/Applications/Antigravity.app");
        if default_app.exists()
            && Command::new("open")
                .arg(default_app)
                .status()
                .is_ok_and(|s| s.success())
        {
            return Ok(());
        }
        Err(AppError::InvalidInput("启动 Antigravity 桌面端失败".to_owned()))
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(exe) = exe_hint.filter(|p| p.is_file()) {
            Command::new(exe).spawn()?;
            return Ok(());
        }
        if let Some(local) = dirs::data_local_dir() {
            let exe = local
                .join("Programs")
                .join("Antigravity")
                .join("Antigravity.exe");
            if exe.is_file() {
                Command::new(exe).spawn()?;
                return Ok(());
            }
        }
        Err(AppError::NotFound("未找到 Antigravity 桌面端可执行文件".to_owned()))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = exe_hint;
        Err(AppError::InvalidInput("当前平台暂不支持启动 Antigravity 桌面端".to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_server_matcher_should_require_desktop_hub_flags() {
        let exe = "/Applications/Antigravity.app/Contents/Resources/bin/language_server";
        assert!(is_antigravity_desktop_language_server(
            exe,
            &[
                exe.into(),
                "--app_data_dir".into(),
                "antigravity".into(),
                "--standalone".into(),
                "--subclient_type".into(),
                "hub".into()
            ]
        ));
        assert!(is_antigravity_desktop_language_server(
            exe,
            &[
                exe.into(),
                "--app_data_dir=antigravity".into(),
                "--standalone".into(),
                "--subclient_type=hub".into()
            ]
        ));
        // Must ignore headless / persistent CLI daemons
        assert!(!is_antigravity_desktop_language_server(
            exe,
            &[
                exe.into(),
                "--app_data_dir=antigravity".into(),
                "--standalone".into(),
                "--subclient_type=hub".into(),
                "--persistent_mode".into()
            ]
        ));
    }
}
