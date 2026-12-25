use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
use sysinfo::Signal;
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

/// Detects a Windows Microsoft Store / MSIX Codex package family name (`OpenAI.Codex_*`)
/// from the user-readable `%LOCALAPPDATA%\Packages` directory.
#[cfg(target_os = "windows")]
pub fn detect_windows_codex_store_package_family() -> Option<String> {
    let packages_dir = dirs::data_local_dir()?.join("Packages");
    let entries = std::fs::read_dir(packages_dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.to_ascii_lowercase().starts_with("openai.codex_") {
            return Some(name);
        }
    }
    None
}

/// Finds a standalone Windows Codex Desktop executable (`Codex.exe`), if installed.
#[cfg(target_os = "windows")]
pub fn find_windows_standalone_codex_exe() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(local) = dirs::data_local_dir() {
        candidates.push(local.join("Programs").join("Codex").join("Codex.exe"));
    }
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        candidates.push(PathBuf::from(pf).join("Codex").join("Codex.exe"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn scan_codex_main_processes() -> Vec<(Pid, PathBuf)> {
    let mut sys = System::new();
    let refresh = ProcessRefreshKind::nothing().with_exe(UpdateKind::Always);
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh);

    let mut mains = Vec::new();
    for (pid, proc_info) in sys.processes() {
        let Some(exe) = proc_info.exe() else {
            continue;
        };
        if is_codex_desktop_main_process(&exe.to_string_lossy()) {
            mains.push((*pid, exe.to_path_buf()));
        }
    }
    mains
}

#[cfg(target_os = "macos")]
fn app_bundle_from_macos_exe(exe: &Path) -> Option<PathBuf> {
    exe.parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("app"))
        .map(Path::to_path_buf)
}

/// Explicitly quits and relaunches Codex Desktop when confirmed by the user.
/// Uses polite process termination (`SIGTERM` on macOS, `WM_CLOSE` via hidden `taskkill` on Windows)
/// to avoid macOS AppleScript Automation popups and Windows console window flashes.
pub fn relaunch_codex_desktop() -> AppResult<()> {
    #[cfg(target_os = "macos")]
    {
        let running = scan_codex_main_processes();
        let bundle_hint = running
            .first()
            .and_then(|(_, exe)| app_bundle_from_macos_exe(exe));

        if !running.is_empty() {
            let mut sys = System::new();
            sys.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing(),
            );
            for (pid, _) in &running {
                if let Some(p) = sys.process(*pid) {
                    if p.kill_with(Signal::Term).is_none() {
                        let _ = p.kill();
                    }
                }
            }
            let deadline = Instant::now() + Duration::from_millis(3500);
            while Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(120));
                if scan_codex_main_processes().is_empty() {
                    break;
                }
            }
            let remaining = scan_codex_main_processes();
            if !remaining.is_empty() {
                let mut sys = System::new();
                sys.refresh_processes_specifics(
                    ProcessesToUpdate::All,
                    true,
                    ProcessRefreshKind::nothing(),
                );
                for (pid, _) in &remaining {
                    if let Some(p) = sys.process(*pid) {
                        let _ = p.kill();
                    }
                }
                std::thread::sleep(Duration::from_millis(300));
            }
        }

        if let Some(bundle) = bundle_hint.filter(|p| p.exists()) {
            if Command::new("open")
                .arg(&bundle)
                .status()
                .is_ok_and(|s| s.success())
            {
                return Ok(());
            }
        }
        if Command::new("open")
            .args(["-b", "com.openai.codex"])
            .status()
            .is_ok_and(|s| s.success())
        {
            return Ok(());
        }
        let home = dirs::home_dir().unwrap_or_default();
        for fallback in [
            PathBuf::from("/Applications/Codex.app"),
            home.join("Applications/Codex.app"),
            PathBuf::from("/Applications/ChatGPT.app"),
            home.join("Applications/ChatGPT.app"),
        ] {
            if fallback.exists()
                && Command::new("open")
                    .arg(&fallback)
                    .status()
                    .is_ok_and(|s| s.success())
            {
                return Ok(());
            }
        }
        Err(AppError::InvalidInput("无法重新启动 Codex 桌面端".to_owned()))
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let running = scan_codex_main_processes();
        let was_store = running.iter().any(|(_, exe)| {
            exe.to_string_lossy()
                .to_ascii_lowercase()
                .contains("\\windowsapps\\openai.codex_")
        });
        let standalone_hint = running
            .iter()
            .find(|(_, exe)| {
                !exe.to_string_lossy()
                    .to_ascii_lowercase()
                    .contains("\\windowsapps\\")
            })
            .map(|(_, exe)| exe.clone());

        if !running.is_empty() {
            // Send polite WM_CLOSE first (no /F, no flashing console window).
            for (pid, _) in &running {
                let _ = Command::new("taskkill")
                    .args(["/PID", &pid.as_u32().to_string()])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .creation_flags(CREATE_NO_WINDOW)
                    .status();
            }
            let deadline = Instant::now() + Duration::from_millis(3500);
            while Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(120));
                if scan_codex_main_processes().is_empty() {
                    break;
                }
            }
            let remaining = scan_codex_main_processes();
            if !remaining.is_empty() {
                let mut sys = System::new();
                sys.refresh_processes_specifics(
                    ProcessesToUpdate::All,
                    true,
                    ProcessRefreshKind::nothing(),
                );
                for (pid, _) in &remaining {
                    if let Some(p) = sys.process(*pid) {
                        let _ = p.kill();
                    }
                }
                std::thread::sleep(Duration::from_millis(300));
            }
        }

        if let Some(exe) = standalone_hint
            .filter(|p| p.is_file())
            .or_else(|| (!was_store).then(find_windows_standalone_codex_exe).flatten())
        {
            Command::new(exe).spawn()?;
            return Ok(());
        }

        let family = detect_windows_codex_store_package_family()
            .unwrap_or_else(|| "OpenAI.Codex_2p2nqsd0c76g0".to_owned());
        let status = Command::new("explorer.exe")
            .arg(format!("shell:AppsFolder\\{family}!App"))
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
