use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

#[cfg(target_os = "windows")]
use crate::adapters::codex::app_server::find_windows_standalone_codex_exe;
use crate::adapters::codex::auth_store::{
    default_codex_home, write_codex_auth_at, CodexCredentialBlob,
};
use crate::adapters::codex::relay::apply_provider_to_codex_home;
use crate::core::atomic_config::{render_codex_official_toml, write_config_atomic};
use crate::error::{AppError, AppResult};
use crate::models::{InstanceProfileSummary, ModelCatalogEntry, ProviderSummary};

const ALLOWED_SHARED_ASSETS: [&str; 4] = ["projects_sessions", "skills", "rules", "AGENTS.md"];
const CODEX_SQLITE_SNAPSHOT_FILES: [&str; 4] = [
    "state_5.sqlite",
    "thread_history_1.sqlite",
    "turn_metadata_1.sqlite",
    ".codex-global-state.sqlite",
];
const CODEX_COPY_FILES: [&str; 2] = [".codex-global-state.json", "session_index.jsonl"];
const CODEX_SYMLINK_DIRS: [&str; 3] = ["sessions", "archived_sessions", "attachments"];

/// Resolves the Codex Desktop binary path on macOS and Windows for launching isolated instances.
pub fn resolve_codex_desktop_executable() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let home = dirs::home_dir().unwrap_or_default();
        let candidates = [
            PathBuf::from("/Applications/ChatGPT.app/Contents/MacOS/ChatGPT"),
            PathBuf::from("/Applications/Codex.app/Contents/MacOS/Codex"),
            home.join("Applications/ChatGPT.app/Contents/MacOS/ChatGPT"),
            home.join("Applications/Codex.app/Contents/MacOS/Codex"),
        ];
        candidates.into_iter().find(|p| p.is_file())
    }
    #[cfg(target_os = "windows")]
    {
        find_windows_standalone_codex_exe()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        None
    }
}

/// Prepares an isolated instance directory (`config_dir` as `CODEX_HOME`, `user_data_dir` for Desktop)
/// and links selected non-sensitive shared assets (`skills`, `rules`, `AGENTS.md`) from default `~/.codex`.
pub fn prepare_isolated_codex_dirs(
    config_dir: &Path,
    user_data_dir: &Path,
    shared_assets: &[String],
) -> AppResult<()> {
    fs::create_dir_all(config_dir)?;
    fs::create_dir_all(user_data_dir)?;

    let default_home = default_codex_home();
    for asset in shared_assets {
        if !ALLOWED_SHARED_ASSETS.contains(&asset.as_str()) || asset == "projects_sessions" {
            continue;
        }
        let source = default_home.join(asset);
        let dest = config_dir.join(asset);
        if !source.exists() || dest.exists() || dest.symlink_metadata().is_ok() {
            continue;
        }
        link_asset(&source, &dest);
    }

    // Seed non-sensitive desktop preferences / plugins / MCP config from main ~/.codex/config.toml
    // when creating a brand-new isolated CODEX_HOME (target provider/account patch overwrites mode keys right after).
    let dest_config = config_dir.join("config.toml");
    let src_config = default_home.join("config.toml");
    if !dest_config.exists() && src_config.is_file() {
        if let Ok(raw) = fs::read_to_string(&src_config) {
            if let Ok(cleaned) = render_codex_official_toml(&raw) {
                let _ = write_config_atomic(&dest_config, cleaned.as_bytes());
            }
        }
    }

    Ok(())
}

fn instance_has_projects(config_dir: &Path) -> bool {
    let state_db = config_dir.join("state_5.sqlite");
    if !state_db.is_file() {
        return false;
    }
    let Ok(conn) = Connection::open_with_flags(&state_db, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return false;
    };
    conn.query_row("SELECT COUNT(*) FROM projects", [], |r| r.get::<_, i64>(0))
        .unwrap_or(0)
        > 0
}

fn backup_sqlite_file_online(src: &Path, dest: &Path) -> AppResult<()> {
    if !src.is_file() {
        return Ok(());
    }
    // Remove stale WAL/SHM sidecars on destination before creating a clean snapshot.
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{}", dest.display(), suffix));
        if sidecar.exists() {
            let _ = fs::remove_file(sidecar);
        }
    }
    let src_conn = Connection::open_with_flags(
        src,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let _ = src_conn.busy_timeout(Duration::from_secs(3));
    let mut dst_conn = Connection::open(dest)?;
    let backup = Backup::new(&src_conn, &mut dst_conn)?;
    backup.run_to_completion(250, Duration::from_millis(5), None)?;
    Ok(())
}

/// Safely snapshots Codex projects, sidebar layout, and conversation history from default `~/.codex`
/// into an isolated `config_dir` using SQLite's online backup API (100% WAL-safe while main Codex runs).
/// Symlinks append-only `sessions/`, `archived_sessions/`, and `attachments/` directories to avoid duplication.
pub fn sync_codex_workspace_snapshot(config_dir: &Path, force: bool) -> AppResult<bool> {
    let src_home = default_codex_home();
    if !src_home.is_dir() || src_home == config_dir {
        return Ok(false);
    }
    if !force && instance_has_projects(config_dir) {
        return Ok(false);
    }
    fs::create_dir_all(config_dir)?;

    let mut copied_any = false;
    for db_name in CODEX_SQLITE_SNAPSHOT_FILES {
        let src = src_home.join(db_name);
        if src.is_file() {
            let dst = config_dir.join(db_name);
            if backup_sqlite_file_online(&src, &dst).is_ok() {
                copied_any = true;
            }
        }
    }
    for file_name in CODEX_COPY_FILES {
        let src = src_home.join(file_name);
        if src.is_file() {
            let dst = config_dir.join(file_name);
            if fs::copy(&src, &dst).is_ok() {
                copied_any = true;
            }
        }
    }
    for dir_name in CODEX_SYMLINK_DIRS {
        let src = src_home.join(dir_name);
        let dst = config_dir.join(dir_name);
        if !src.exists() {
            continue;
        }
        // Replace empty local sessions dir created by an earlier empty launch so real rollouts resolve cleanly.
        if let Ok(meta) = dst.symlink_metadata() {
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                let is_small = fs::read_dir(&dst)
                    .map(|mut rd| rd.next().is_none())
                    .unwrap_or(false);
                if is_small {
                    let _ = fs::remove_dir(&dst);
                } else {
                    continue;
                }
            }
        }
        link_asset(&src, &dst);
        copied_any = true;
    }

    Ok(copied_any)
}

#[cfg(unix)]
fn link_asset(source: &Path, dest: &Path) {
    let _ = std::os::unix::fs::symlink(source, dest);
}

#[cfg(windows)]
fn link_asset(source: &Path, dest: &Path) {
    if source.is_dir() {
        if std::os::windows::fs::symlink_dir(source, dest).is_ok() {
            return;
        }
        // Directory junctions (`mklink /J`) work on Windows without Administrator privileges
        // or Developer Mode, matching macOS symlink ergonomics for non-elevated users.
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new("cmd.exe")
            .args(["/C", "mklink", "/J"])
            .arg(dest)
            .arg(source)
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    } else if source.is_file() {
        if std::os::windows::fs::symlink_file(source, dest).is_ok() {
            return;
        }
        if fs::hard_link(source, dest).is_ok() {
            return;
        }
        let _ = fs::copy(source, dest);
    }
}

/// Materializes an isolated instance bound to an official Codex account.
pub fn write_official_instance_config(
    config_dir: &Path,
    blob: &CodexCredentialBlob,
) -> AppResult<()> {
    write_codex_auth_at(config_dir, blob)?;
    let config_path = config_dir.join("config.toml");
    if config_path.is_file() {
        let existing = fs::read_to_string(&config_path)?;
        let cleaned = render_codex_official_toml(&existing)?;
        if cleaned != existing {
            write_config_atomic(&config_path, cleaned.as_bytes())?;
        }
    }
    Ok(())
}

/// Materializes an isolated instance bound to a single relay provider (never touches `~/.codex`).
pub fn write_provider_instance_config(
    config_dir: &Path,
    provider: &ProviderSummary,
    api_key: Option<&str>,
    models: &[ModelCatalogEntry],
) -> AppResult<()> {
    // Ensure no stale official auth.json sits inside a relay-only isolated CODEX_HOME.
    let auth_path = config_dir.join("auth.json");
    if auth_path.is_file() {
        let _ = fs::remove_file(auth_path);
    }
    apply_provider_to_codex_home(config_dir, provider, api_key, models, None)?;
    Ok(())
}

/// Checks whether a specific isolated instance (identified by its `--user-data-dir`) is currently running.
pub fn find_running_instance_pids(user_data_dir: &str) -> Vec<u32> {
    if user_data_dir.trim().is_empty() {
        return Vec::new();
    }
    let needle = format!("--user-data-dir={user_data_dir}");
    let mut sys = System::new();
    let refresh = ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always);
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh);

    let mut pids = Vec::new();
    for (pid, info) in sys.processes() {
        let args: Vec<String> = info
            .cmd()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        let matched = args.iter().any(|a| a == &needle)
            || args
                .windows(2)
                .any(|w| w[0] == "--user-data-dir" && w[1] == user_data_dir);
        if matched {
            pids.push(pid.as_u32());
        }
    }
    pids.sort_unstable();
    pids
}

/// Launches an isolated Codex Desktop window bound strictly to `config_dir` (`CODEX_HOME`)
/// and `user_data_dir` (`--user-data-dir`), running side-by-side without colliding with `~/.codex`.
pub fn launch_isolated_codex_desktop(
    config_dir: &Path,
    user_data_dir: &Path,
) -> AppResult<u32> {
    let exe = resolve_codex_desktop_executable().ok_or_else(|| {
        AppError::NotFound(
            "未检测到 Codex 桌面端可执行文件，你仍可直接复制 CLI 命令在终端独立运行".to_owned(),
        )
    })?;

    let mut cmd = Command::new(exe);
    cmd.env("CODEX_HOME", config_dir)
        .arg(format!("--user-data-dir={}", user_data_dir.display()));

    let child = cmd.spawn()?;
    Ok(child.id())
}

/// Stops all processes belonging to an isolated instance's `--user-data-dir`.
pub fn stop_isolated_codex_instance(user_data_dir: &str) -> usize {
    let raw_pids = find_running_instance_pids(user_data_dir);
    if raw_pids.is_empty() {
        return 0;
    }
    let pids: Vec<Pid> = raw_pids.iter().map(|&p| Pid::from_u32(p)).collect();
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        true,
        ProcessRefreshKind::nothing(),
    );
    let mut killed = 0;
    for pid in pids {
        if let Some(proc_info) = sys.process(pid) {
            if proc_info.kill() {
                killed += 1;
            }
        }
    }
    killed
}

pub fn build_cli_launch_command(config_dir: &str) -> String {
    #[cfg(target_os = "windows")]
    {
        format!("$env:CODEX_HOME=\"{config_dir}\"; codex")
    }
    #[cfg(not(target_os = "windows"))]
    {
        format!("CODEX_HOME=\"{config_dir}\" codex")
    }
}

pub fn hydrate_instance_runtime_state(mut instances: Vec<InstanceProfileSummary>) -> Vec<InstanceProfileSummary> {
    for inst in &mut instances {
        inst.cli_command = build_cli_launch_command(&inst.config_dir);
        if let Some(ref data_dir) = inst.user_data_dir {
            let pids = find_running_instance_pids(data_dir);
            inst.running = !pids.is_empty();
            inst.pid = pids.first().copied();
        }
    }
    instances
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_command_should_include_isolated_codex_home() {
        let cmd = build_cli_launch_command("/tmp/switchyard/inst-1");
        assert!(cmd.contains("CODEX_HOME"));
        assert!(cmd.contains("/tmp/switchyard/inst-1"));
        assert!(cmd.contains("codex"));
    }
}
