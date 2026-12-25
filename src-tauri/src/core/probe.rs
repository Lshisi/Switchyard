use std::path::PathBuf;
use std::process::Command;

use crate::adapters::antigravity::quota::find_agy_cli;
use crate::models::EnvironmentProbe;

/// Performs a read-only probe of local Codex and Antigravity Desktop installations.
/// Never reads private tokens, Keychain secrets, or auth file contents.
pub fn probe_local_environment() -> EnvironmentProbe {
    let home_dir = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let codex_home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir.join(".codex"));

    let antigravity_data_dir = home_dir.join(".gemini").join("antigravity");

    let codex_app_installed = detect_codex_desktop_installed();
    let codex_cli_version = detect_codex_cli_version();
    let antigravity_app_installed = detect_antigravity_desktop_installed();
    let agy_cli_path = find_agy_cli().map(|p| p.display().to_string());
    let agy_cli_installed = agy_cli_path.is_some();

    EnvironmentProbe {
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        codex_home_exists: codex_home.is_dir(),
        codex_config_exists: codex_home.join("config.toml").is_file(),
        codex_auth_file_exists: codex_home.join("auth.json").is_file(),
        codex_home_dir: codex_home.display().to_string(),
        codex_app_installed,
        codex_cli_version,
        antigravity_app_installed,
        antigravity_data_exists: antigravity_data_dir.is_dir(),
        antigravity_data_dir: antigravity_data_dir.display().to_string(),
        agy_cli_installed,
        agy_cli_path,
    }
}

fn detect_codex_desktop_installed() -> bool {
    #[cfg(target_os = "macos")]
    {
        let home = dirs::home_dir().unwrap_or_default();
        let candidates = [
            PathBuf::from("/Applications/ChatGPT.app/Contents/Resources/codex-cli"),
            PathBuf::from("/Applications/Codex.app"),
            home.join("Applications/ChatGPT.app/Contents/Resources/codex-cli"),
            home.join("Applications/Codex.app"),
        ];
        candidates.iter().any(|p| p.exists())
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = dirs::data_local_dir() {
            if local.join("Programs").join("Codex").exists() {
                return true;
            }
        }
        false
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        false
    }
}

fn detect_codex_cli_version() -> Option<String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    #[cfg(target_os = "macos")]
    {
        candidates.push(PathBuf::from(
            "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
        ));
        candidates.push(PathBuf::from(
            "/Applications/ChatGPT.app/Contents/Resources/codex",
        ));
    }
    candidates.push(PathBuf::from("codex"));

    for bin in candidates {
        if bin.is_absolute() && !bin.is_file() {
            continue;
        }
        let mut cmd = Command::new(&bin);
        cmd.arg("--version");
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        if let Ok(output) = cmd.output() {
            if output.status.success() {
                let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
    }
    None
}

fn detect_antigravity_desktop_installed() -> bool {
    #[cfg(target_os = "macos")]
    {
        let home = dirs::home_dir().unwrap_or_default();
        PathBuf::from("/Applications/Antigravity.app").is_dir()
            || home.join("Applications/Antigravity.app").is_dir()
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = dirs::data_local_dir() {
            if local.join("Programs").join("Antigravity").exists() {
                return true;
            }
        }
        false
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        false
    }
}
