use std::path::Path;
use std::process::Command;

use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::error::{AppError, AppResult};
use crate::models::CodexReloadResult;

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

/// Reloads ONLY the `language_server` service owned by Antigravity Desktop, leaving any
/// independent CLI sessions running inside integrated terminals untouched.
pub fn reload_antigravity_desktop_service() -> CodexReloadResult {
    let mut sys = System::new();
    let refresh = ProcessRefreshKind::nothing()
        .with_exe(UpdateKind::Always)
        .with_cmd(UpdateKind::Always);
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh);

    let mut desktop_running = false;
    let mut targets: Vec<Pid> = Vec::new();

    for (pid, proc_info) in sys.processes() {
        let Some(exe) = proc_info.exe().map(Path::to_string_lossy) else {
            continue;
        };
        if is_antigravity_desktop_root(&exe) {
            desktop_running = true;
        }
        let args: Vec<String> = proc_info
            .cmd()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        if is_antigravity_desktop_language_server(&exe, &args)
            && owned_by_desktop_root(&sys, proc_info)
        {
            targets.push(*pid);
        }
    }

    if !desktop_running {
        return CodexReloadResult {
            status: "app_not_running".to_owned(),
            needs_manual_restart: false,
            message: "Antigravity 桌面端未运行，下次打开即生效".to_owned(),
        };
    }

    if targets.is_empty() {
        return CodexReloadResult {
            status: "needs_manual_restart".to_owned(),
            needs_manual_restart: true,
            message: "凭据已安全替换，请重启 Antigravity 桌面端以刷新登录状态".to_owned(),
        };
    }

    for pid in &targets {
        if let Some(p) = sys.process(*pid) {
            let _ = p.kill();
        }
    }

    CodexReloadResult {
        status: "reloaded".to_owned(),
        needs_manual_restart: false,
        message: "已精准重载 Antigravity 桌面端后台服务".to_owned(),
    }
}

pub fn launch_antigravity_desktop() -> AppResult<()> {
    #[cfg(target_os = "macos")]
    {
        let status = Command::new("open")
            .args(["-b", "com.google.antigravity"])
            .status()?;
        if !status.success() {
            return Err(AppError::InvalidInput("启动 Antigravity 桌面端失败".to_owned()));
        }
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = dirs::data_local_dir() {
            let exe = local.join("Programs").join("Antigravity").join("Antigravity.exe");
            if exe.is_file() {
                Command::new(exe).spawn()?;
                return Ok(());
            }
        }
        Err(AppError::NotFound("未找到 Antigravity 桌面端可执行文件".to_owned()))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Err(AppError::InvalidInput("当前平台暂不支持启动 Antigravity 桌面端".to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_server_matcher_should_require_desktop_hub_flags() {
        let exe = "/Applications/Antigravity.app/Contents/Resources/language_server_macos_arm";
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
