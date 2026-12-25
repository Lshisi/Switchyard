use std::collections::HashSet;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::error::{AppError, AppResult};
use crate::models::CodexReloadResult;

const RESPAWN_WAIT_TIMEOUT: Duration = Duration::from_secs(18);
const POLL_INTERVAL: Duration = Duration::from_millis(350);

/// Checks if a process executable path + argv corresponds to Codex Desktop's direct `app-server`
/// (excluding `daemon` and excluding unrelated user terminal `codex` CLI sessions).
pub fn is_codex_desktop_app_server(exe_path: &str, args: &[String]) -> bool {
    let lower_exe = exe_path.to_ascii_lowercase();
    let is_bundled_binary = lower_exe.contains("chatgpt.app/contents/resources/")
        || lower_exe.contains("codex.app/contents/resources/")
        || (lower_exe.contains("openai.codex_") && lower_exe.ends_with("codex.exe"))
        || (lower_exe.contains("\\codex\\resources\\") && lower_exe.ends_with("codex.exe"));

    if !is_bundled_binary {
        return false;
    }

    has_direct_app_server_subcommand(args)
}

fn has_direct_app_server_subcommand(args: &[String]) -> bool {
    // Skip argv[0] when present and look for `app-server` without trailing `daemon`.
    let slice = if args.len() > 1 { &args[1..] } else { args };
    let mut i = 0;
    while i < slice.len() {
        match slice[i].as_str() {
            "app-server" => {
                return !slice[i + 1..].iter().any(|a| a == "daemon");
            }
            "-c" | "--config" | "--enable" | "--disable" => {
                i += 2;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    false
}

fn is_codex_desktop_main_process(exe_path: &str) -> bool {
    let lower = exe_path.to_ascii_lowercase();
    #[cfg(target_os = "macos")]
    {
        lower.ends_with("/chatgpt.app/contents/macos/chatgpt")
            || lower.ends_with("/codex.app/contents/macos/codex")
    }
    #[cfg(target_os = "windows")]
    {
        (lower.contains("\\windowsapps\\openai.codex_") && lower.ends_with("\\chatgpt.exe"))
            || lower.ends_with("\\codex\\codex.exe")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = lower;
        false
    }
}

/// Windows 桌面端也会从版本子目录启动服务，同一文件被终端调用时不能重载。
#[cfg(target_os = "windows")]
fn is_windows_cached_app_server(exe: &Path, args: &[String], parent: Option<&Path>) -> bool {
    let Some(bin) = exe.parent().and_then(Path::parent) else {
        return false;
    };
    exe.file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("codex.exe"))
        && bin
            .to_string_lossy()
            .to_ascii_lowercase()
            .ends_with(r"\appdata\local\openai\codex\bin")
        && parent.is_some_and(|path| is_codex_desktop_main_process(&path.to_string_lossy()))
        && has_direct_app_server_subcommand(args)
}

/// 只收集可重载的服务进程，单独记录桌面端是否仍在运行。
fn scan_codex_processes() -> (Vec<Pid>, bool) {
    let mut sys = System::new();
    let refresh = ProcessRefreshKind::nothing()
        .with_exe(UpdateKind::Always)
        .with_cmd(UpdateKind::Always);
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh);

    let mut app_servers = Vec::new();
    let mut desktop_running = false;

    for (pid, proc_info) in sys.processes() {
        let Some(path) = proc_info.exe() else {
            continue;
        };
        let exe = path.to_string_lossy();
        if is_codex_desktop_main_process(&exe) {
            desktop_running = true;
        }
        let args: Vec<String> = proc_info
            .cmd()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        if is_codex_desktop_app_server(&exe, &args) {
            app_servers.push(*pid);
            continue;
        }
        #[cfg(target_os = "windows")]
        {
            let parent = proc_info
                .parent()
                .and_then(|id| sys.process(id))
                .and_then(|p| p.exe());
            if is_windows_cached_app_server(path, &args, parent) {
                app_servers.push(*pid);
            }
        }
    }

    (app_servers, desktop_running)
}

/// 仅终止已识别的桌面端服务并等待其重新启动。Windows 超时后仅在用户允许时重启桌面端。
pub async fn reload_codex_app_server(allow_windows_auto_reopen: bool) -> CodexReloadResult {
    let (old_pids, desktop_running) = scan_codex_processes();
    if !desktop_running && old_pids.is_empty() {
        return CodexReloadResult {
            status: "app_not_running".to_owned(),
            needs_manual_restart: false,
            message: "Codex 桌面端未运行，下次打开即生效".to_owned(),
        };
    }

    if old_pids.is_empty() {
        return CodexReloadResult {
            status: "no_app_server".to_owned(),
            needs_manual_restart: true,
            message: "检测到 Codex 桌面端运行中，但未找到可重载的 app-server，建议重启 Codex".to_owned(),
        };
    }

    let old_set: HashSet<Pid> = old_pids.iter().copied().collect();
    {
        let mut sys = System::new();
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&old_pids),
            true,
            ProcessRefreshKind::nothing(),
        );
        for pid in &old_pids {
            if let Some(proc_info) = sys.process(*pid) {
                let _ = proc_info.kill();
            }
        }
    }

    let deadline = Instant::now() + RESPAWN_WAIT_TIMEOUT;
    while Instant::now() < deadline {
        tokio::time::sleep(POLL_INTERVAL).await;
        let (current_pids, still_running) = scan_codex_processes();
        if !still_running {
            return CodexReloadResult {
                status: "app_not_running".to_owned(),
                needs_manual_restart: false,
                message: "Codex 桌面端已关闭，下次打开即生效".to_owned(),
            };
        }
        let has_new = current_pids.iter().any(|p| !old_set.contains(p));
        let old_gone = current_pids.iter().all(|p| !old_set.contains(p));
        if has_new && old_gone {
            return CodexReloadResult {
                status: "reloaded".to_owned(),
                needs_manual_restart: false,
                message: "已无感重载 Codex app-server，窗口无需关闭".to_owned(),
            };
        }
    }

    #[cfg(target_os = "windows")]
    if allow_windows_auto_reopen && relaunch_codex_desktop().is_ok() {
        return CodexReloadResult {
            status: "desktop_reopened".to_owned(),
            needs_manual_restart: false,
            message: "等待 app-server 超时，已按设置自动重开 Codex 桌面端".to_owned(),
        };
    }
    #[cfg(not(target_os = "windows"))]
    let _ = allow_windows_auto_reopen;

    CodexReloadResult {
        status: "needs_manual_restart".to_owned(),
        needs_manual_restart: true,
        message: "app-server 未自动恢复，请重启 Codex 桌面端以生效".to_owned(),
    }
}

/// Explicitly quits and relaunches Codex Desktop when confirmed by the user.
pub fn relaunch_codex_desktop() -> AppResult<()> {
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("osascript")
            .args(["-e", "tell application id \"com.openai.codex\" to quit"])
            .status();
        std::thread::sleep(Duration::from_millis(800));
        let status = Command::new("open")
            .args(["-b", "com.openai.codex"])
            .status()?;
        if !status.success() {
            return Err(AppError::InvalidInput("无法重新启动 Codex 桌面端".to_owned()));
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        let _ = Command::new("taskkill")
            .args(["/IM", "ChatGPT.exe", "/T", "/F"])
            .status();
        std::thread::sleep(Duration::from_millis(800));
        let status = Command::new("explorer.exe")
            .arg("shell:AppsFolder\\OpenAI.Codex_2p2nqsd0c76g0!App")
            .status()?;
        if !status.success() {
            return Err(AppError::InvalidInput("无法重新启动 Codex 桌面端".to_owned()));
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Err(AppError::InvalidInput("当前平台暂不支持自动重启 Codex 桌面端".to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 同一个缓存程序仅在桌面端直接启动服务时匹配，父进程未知时也应跳过。
    #[cfg(target_os = "windows")]
    #[test]
    fn windows_cached_server_requires_desktop_parent_and_direct_command() {
        let exe = Path::new(r"C:\Users\test\AppData\Local\OpenAI\Codex\bin\build1\codex.exe");
        let desktop = Some(Path::new(
            r"C:\Program Files\WindowsApps\OpenAI.Codex_26\app\ChatGPT.exe",
        ));
        let shell = Some(Path::new(r"C:\Windows\System32\cmd.exe"));
        let mut args = vec![
            "codex.exe".into(),
            "-c".into(),
            "foo=1".into(),
            "app-server".into(),
        ];
        assert!(is_windows_cached_app_server(exe, &args, desktop));
        assert!(!is_windows_cached_app_server(exe, &args, shell));
        assert!(!is_windows_cached_app_server(exe, &args, None));
        let unrelated = Path::new(r"C:\other\bin\build1\codex.exe");
        assert!(!is_windows_cached_app_server(unrelated, &args, desktop));
        args.push("daemon".into());
        assert!(!is_windows_cached_app_server(exe, &args, desktop));
    }

    #[test]
    fn app_server_matcher_should_match_bundled_macos_app_server_only() {
        let exe = "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex";
        assert!(is_codex_desktop_app_server(
            exe,
            &[exe.into(), "app-server".into()]
        ));
        assert!(is_codex_desktop_app_server(
            exe,
            &[exe.into(), "-c".into(), "foo=1".into(), "app-server".into()]
        ));
        // Must NOT match daemon mode
        assert!(!is_codex_desktop_app_server(
            exe,
            &[exe.into(), "app-server".into(), "daemon".into()]
        ));
        // Must NOT match standalone user CLI in /usr/local/bin
        assert!(!is_codex_desktop_app_server(
            "/usr/local/bin/codex",
            &["codex".into(), "app-server".into()]
        ));
    }
}
