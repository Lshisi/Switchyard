use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[cfg(not(target_os = "windows"))]
use sysinfo::Signal;
use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::error::{AppError, AppResult};
use crate::models::CodexReloadResult;

/// Antigravity Electron waits up to 5s for its `language_server` child to exit before
/// force-killing it, so Switchyard waits slightly longer to avoid preempting Electron's
/// own clean shutdown (and leaving dirty `SingletonLock` / session state behind).
const DESKTOP_GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_millis(6500);
const DESKTOP_FORCE_STOP_TIMEOUT: Duration = Duration::from_millis(2000);

/// Snapshot of a macOS standalone Antigravity App Hub (`agy --hub --app_data_dir antigravity`)
/// stopped before credential swap so it restarts cleanly with the new account.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone)]
pub struct StoppedAppHub {
    pub executable: PathBuf,
    pub args: Vec<std::ffi::OsString>,
}

/// Snapshot of running Antigravity Desktop state captured before stopping it for account switch.
#[derive(Debug, Clone)]
pub struct StoppedAntigravityState {
    pub was_running: bool,
    pub exe_path: Option<PathBuf>,
    #[cfg(target_os = "macos")]
    pub stopped_hubs: Vec<StoppedAppHub>,
}

/// Checks if a command-line matches Antigravity's standalone App Hub (`agy --hub --app_data_dir antigravity`).
pub fn is_antigravity_app_hub_args(args: &[String]) -> bool {
    let mut data_dirs = args.iter().enumerate().filter_map(|(i, arg)| {
        if arg == "--app_data_dir" {
            Some(args.get(i + 1).map(String::as_str))
        } else {
            arg.strip_prefix("--app_data_dir=").map(Some)
        }
    });
    args.iter().filter(|a| a.as_str() == "--hub").count() == 1
        && data_dirs.next() == Some(Some("antigravity"))
        && data_dirs.next().is_none()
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

#[cfg(target_os = "macos")]
fn is_ide_owned_hub(sys: &System, proc_info: &Process) -> bool {
    let mut parent = proc_info.parent();
    for _ in 0..16 {
        let Some(ancestor) = parent.and_then(|pid| sys.process(pid)) else {
            break;
        };
        if let Some(exe) = ancestor.exe().map(Path::to_string_lossy) {
            let lower = exe.to_ascii_lowercase();
            if lower.contains("antigravity ide.app") {
                return true;
            }
            if lower.contains("antigravity.app") {
                return false;
            }
        }
        parent = ancestor.parent();
    }
    false
}

#[cfg(target_os = "macos")]
fn scan_macos_app_hubs() -> Vec<(Pid, StoppedAppHub)> {
    let Some(expected_exe) = dirs::home_dir()
        .and_then(|home| home.join(".gemini/bin/agy").canonicalize().ok())
    else {
        return Vec::new();
    };
    let current_uid = unsafe { libc::geteuid() };
    let mut sys = System::new();
    let refresh = ProcessRefreshKind::nothing()
        .with_exe(UpdateKind::Always)
        .with_cmd(UpdateKind::Always)
        .with_user(UpdateKind::Always);
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh);

    let mut hubs = Vec::new();
    for (pid, proc_info) in sys.processes() {
        if proc_info.name().to_str() != Some("agy") {
            continue;
        }
        if !proc_info.user_id().is_some_and(|uid| **uid == current_uid) {
            continue;
        }
        let matches_exe = proc_info
            .exe()
            .and_then(|p| p.canonicalize().ok())
            .as_deref()
            == Some(expected_exe.as_path());
        if !matches_exe {
            continue;
        }
        let args_str: Vec<String> = proc_info
            .cmd()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        if !is_antigravity_app_hub_args(&args_str) || is_ide_owned_hub(&sys, proc_info) {
            continue;
        }
        hubs.push((
            *pid,
            StoppedAppHub {
                executable: expected_exe.clone(),
                args: proc_info.cmd().iter().skip(1).cloned().collect(),
            },
        ));
    }
    hubs
}

/// Gracefully stops Antigravity Desktop and its desktop-owned `language_server` (plus standalone
/// macOS App Hub `agy --hub` if running) BEFORE swapping credentials, preventing shutdown token
/// flushes or cached daemon state from overwriting the new account.
/// Uses POSIX `SIGTERM` rather than AppleScript so macOS never prompts for Automation permission.
pub async fn stop_antigravity_desktop_for_switch() -> StoppedAntigravityState {
    let (roots, ls_pids) = scan_desktop_processes();
    #[cfg(target_os = "macos")]
    let macos_hubs = scan_macos_app_hubs();
    #[cfg(target_os = "macos")]
    let has_hubs = !macos_hubs.is_empty();
    #[cfg(not(target_os = "macos"))]
    let has_hubs = false;

    if roots.is_empty() && ls_pids.is_empty() && !has_hubs {
        return StoppedAntigravityState {
            was_running: false,
            exe_path: None,
            #[cfg(target_os = "macos")]
            stopped_hubs: Vec::new(),
        };
    }

    let was_desktop_running = !roots.is_empty() || !ls_pids.is_empty();
    let saved_exe = roots.first().map(|(_, p)| p.clone());
    #[cfg(target_os = "macos")]
    let (hub_pids, stopped_hubs): (Vec<Pid>, Vec<StoppedAppHub>) = macos_hubs.into_iter().unzip();

    // 1. Politely ask Antigravity Desktop to exit first so Electron flushes cleanly:
    //    - On macOS/Unix: POSIX SIGTERM via sysinfo.
    //    - On Windows: `taskkill /IM Antigravity.exe` (without /F, hidden window) sends WM_CLOSE
    //      before falling back to TerminateProcess after the grace timeout.
    #[cfg(target_os = "windows")]
    {
        if !roots.is_empty() {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let _ = Command::new("taskkill")
                .args(["/IM", "Antigravity.exe"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        } else if !ls_pids.is_empty() {
            let mut sys = System::new();
            sys.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing(),
            );
            for pid in &ls_pids {
                if let Some(p) = sys.process(*pid) {
                    let _ = p.kill();
                }
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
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
        #[cfg(target_os = "macos")]
        for pid in &hub_pids {
            if let Some(p) = sys.process(*pid) {
                if p.kill_with(Signal::Term).is_none() {
                    let _ = p.kill();
                }
            }
        }
    }

    // 2. Wait up to 6.5s for graceful exit (exceeding Antigravity Electron's 5s LS timeout)
    let deadline = Instant::now() + DESKTOP_GRACEFUL_STOP_TIMEOUT;
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(150)).await;
        let (rem_roots, rem_ls) = scan_desktop_processes();
        #[cfg(target_os = "macos")]
        let rem_hubs_empty = scan_macos_app_hubs().is_empty();
        #[cfg(not(target_os = "macos"))]
        let rem_hubs_empty = true;
        if rem_roots.is_empty() && rem_ls.is_empty() && rem_hubs_empty {
            return StoppedAntigravityState {
                was_running: was_desktop_running,
                exe_path: saved_exe,
                #[cfg(target_os = "macos")]
                stopped_hubs,
            };
        }
    }

    // 3. Force-stop any remaining desktop root / desktop-owned language_server / hub
    let (rem_roots, rem_ls) = scan_desktop_processes();
    #[cfg(target_os = "macos")]
    let rem_hub_pids: Vec<Pid> = scan_macos_app_hubs().into_iter().map(|(pid, _)| pid).collect();
    #[cfg(not(target_os = "macos"))]
    let rem_hub_pids: Vec<Pid> = Vec::new();

    if !rem_roots.is_empty() || !rem_ls.is_empty() || !rem_hub_pids.is_empty() {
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
        for pid in &rem_hub_pids {
            if let Some(p) = sys.process(*pid) {
                let _ = p.kill();
            }
        }
        let kill_deadline = Instant::now() + DESKTOP_FORCE_STOP_TIMEOUT;
        while Instant::now() < kill_deadline {
            tokio::time::sleep(Duration::from_millis(120)).await;
            let (r, l) = scan_desktop_processes();
            #[cfg(target_os = "macos")]
            let h_empty = scan_macos_app_hubs().is_empty();
            #[cfg(not(target_os = "macos"))]
            let h_empty = true;
            if r.is_empty() && l.is_empty() && h_empty {
                break;
            }
        }
    }

    StoppedAntigravityState {
        was_running: was_desktop_running,
        exe_path: saved_exe,
        #[cfg(target_os = "macos")]
        stopped_hubs,
    }
}

/// Restores any desktop app or macOS App Hub stopped before a failed credential switch.
pub fn restore_antigravity_after_failed_switch(stopped: &StoppedAntigravityState) {
    #[cfg(target_os = "macos")]
    restart_macos_app_hubs(&stopped.stopped_hubs);
    if stopped.was_running {
        let _ = launch_antigravity_desktop_with_hint(stopped.exe_path.as_deref());
    }
}

#[cfg(target_os = "macos")]
fn restart_macos_app_hubs(hubs: &[StoppedAppHub]) {
    for hub in hubs {
        let _ = Command::new(&hub.executable)
            .args(&hub.args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}

/// Relaunches Antigravity Desktop after switching credentials ONLY if it was already running
/// (matching Codex Desktop switch behavior: when closed, leave it closed until the user opens it).
pub fn relaunch_antigravity_desktop_after_switch(
    stopped: &StoppedAntigravityState,
) -> CodexReloadResult {
    #[cfg(target_os = "macos")]
    restart_macos_app_hubs(&stopped.stopped_hubs);

    if !stopped.was_running {
        return CodexReloadResult {
            status: "app_not_running".to_owned(),
            needs_manual_restart: false,
            message: "Antigravity 桌面端未运行，下次打开即生效".to_owned(),
        };
    }

    let launch_res = launch_antigravity_desktop_with_hint(stopped.exe_path.as_deref());
    match launch_res {
        Ok(()) => CodexReloadResult {
            status: "restarted".to_owned(),
            needs_manual_restart: false,
            message: "已自动重启 Antigravity 桌面端并生效".to_owned(),
        },
        Err(_) => CodexReloadResult {
            status: "needs_manual_restart".to_owned(),
            needs_manual_restart: true,
            message: "凭据已切换，无法自动重启 Antigravity 桌面端，请手动打开".to_owned(),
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
        let home = dirs::home_dir().unwrap_or_default();
        for fallback in [
            PathBuf::from("/Applications/Antigravity.app"),
            home.join("Applications/Antigravity.app"),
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
        Err(AppError::InvalidInput("启动 Antigravity 桌面端失败".to_owned()))
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(exe) = exe_hint.filter(|p| p.is_file()) {
            Command::new(exe).spawn()?;
            return Ok(());
        }
        let mut candidates = Vec::new();
        if let Some(local) = dirs::data_local_dir() {
            candidates.push(
                local
                    .join("Programs")
                    .join("Antigravity")
                    .join("Antigravity.exe"),
            );
        }
        if let Some(pf) = std::env::var_os("ProgramFiles") {
            candidates.push(PathBuf::from(pf).join("Antigravity").join("Antigravity.exe"));
        }
        for exe in candidates {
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

    #[test]
    fn app_hub_args_matcher_should_match_only_antigravity_hub() {
        assert!(is_antigravity_app_hub_args(&[
            "agy".into(),
            "--hub".into(),
            "--app_data_dir".into(),
            "antigravity".into(),
        ]));
        assert!(is_antigravity_app_hub_args(&[
            "agy".into(),
            "--hub".into(),
            "--app_data_dir=antigravity".into(),
        ]));
        assert!(!is_antigravity_app_hub_args(&[
            "agy".into(),
            "--app_data_dir=antigravity".into(),
        ]));
        assert!(!is_antigravity_app_hub_args(&[
            "agy".into(),
            "--hub".into(),
            "--app_data_dir=other".into(),
        ]));
    }

    #[test]
    fn relaunch_after_switch_should_not_launch_when_desktop_was_not_running() {
        let stopped = StoppedAntigravityState {
            was_running: false,
            exe_path: None,
            #[cfg(target_os = "macos")]
            stopped_hubs: Vec::new(),
        };
        let res = relaunch_antigravity_desktop_after_switch(&stopped);
        assert_eq!(res.status, "app_not_running");
        assert!(!res.needs_manual_restart);
    }

    #[test]
    fn graceful_stop_timeout_should_exceed_antigravity_five_second_ls_timeout() {
        assert!(DESKTOP_GRACEFUL_STOP_TIMEOUT > Duration::from_secs(5));
        assert!(DESKTOP_FORCE_STOP_TIMEOUT >= Duration::from_millis(1500));
    }
}
