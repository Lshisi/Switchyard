//! Launches OAuth authorization links strictly in a browser's Incognito / Private window
//! so multi-account logins never leak cookies or accidentally authenticate the wrong session.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use url::Url;

use crate::error::{AppError, AppResult};

#[derive(Debug, Clone)]
struct PrivateBrowser {
    name: &'static str,
    #[cfg(target_os = "macos")]
    app_name: &'static str,
    #[cfg(not(target_os = "macos"))]
    executable: PathBuf,
    private_flag: &'static str,
}

/// Validates that `raw` is a clean `https://` URL without credentials or control chars.
pub fn validate_oauth_web_url(raw: &str) -> AppResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(AppError::InvalidInput("登录链接格式无效".to_owned()));
    }
    let parsed =
        Url::parse(trimmed).map_err(|_| AppError::InvalidInput("登录链接格式无效".to_owned()))?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(AppError::InvalidInput("仅允许打开 HTTPS 授权链接".to_owned()));
    }
    Ok(parsed.to_string())
}

#[cfg(target_os = "macos")]
fn detect_private_browser() -> Option<PrivateBrowser> {
    let home = dirs::home_dir().unwrap_or_default();
    const CANDIDATES: &[(&str, &str, &str)] = &[
        ("Google Chrome", "Google Chrome.app", "--incognito"),
        ("Microsoft Edge", "Microsoft Edge.app", "--inprivate"),
        ("Brave Browser", "Brave Browser.app", "--incognito"),
        ("Arc", "Arc.app", "--incognito"),
        ("Chromium", "Chromium.app", "--incognito"),
        ("Vivaldi", "Vivaldi.app", "--incognito"),
        ("Firefox", "Firefox.app", "-private-window"),
    ];

    for &(name, bundle, flag) in CANDIDATES {
        let sys_app = PathBuf::from("/Applications").join(bundle);
        let user_app = home.join("Applications").join(bundle);
        if sys_app.is_dir() || user_app.is_dir() {
            return Some(PrivateBrowser {
                name,
                app_name: name,
                private_flag: flag,
            });
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn detect_private_browser() -> Option<PrivateBrowser> {
    const CANDIDATES: &[(&str, &[&str], &str)] = &[
        (
            "Google Chrome",
            &["Google/Chrome/Application/chrome.exe"],
            "--incognito",
        ),
        (
            "Microsoft Edge",
            &["Microsoft/Edge/Application/msedge.exe"],
            "--inprivate",
        ),
        (
            "Brave Browser",
            &["BraveSoftware/Brave-Browser/Application/brave.exe"],
            "--incognito",
        ),
        ("Arc", &["Arc/Application/Arc.exe"], "--incognito"),
        ("Firefox", &["Mozilla Firefox/firefox.exe"], "-private-window"),
        (
            "Chromium",
            &["Chromium/Application/chrome.exe"],
            "--incognito",
        ),
        ("Vivaldi", &["Vivaldi/Application/vivaldi.exe"], "--incognito"),
    ];

    let roots: Vec<PathBuf> = [
        "LOCALAPPDATA",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
    ]
    .into_iter()
    .filter_map(std::env::var_os)
    .map(PathBuf::from)
    .collect();

    for &(name, rels, flag) in CANDIDATES {
        for root in &roots {
            for rel in rels {
                let path = root.join(rel);
                if path.is_file() {
                    return Some(PrivateBrowser {
                        name,
                        executable: path,
                        private_flag: flag,
                    });
                }
            }
        }
    }
    None
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn detect_private_browser() -> Option<PrivateBrowser> {
    const CANDIDATES: &[(&str, &[&str], &str)] = &[
        (
            "Google Chrome",
            &["google-chrome", "google-chrome-stable"],
            "--incognito",
        ),
        (
            "Microsoft Edge",
            &["microsoft-edge", "microsoft-edge-stable"],
            "--inprivate",
        ),
        ("Brave Browser", &["brave-browser"], "--incognito"),
        ("Chromium", &["chromium", "chromium-browser"], "--incognito"),
        ("Firefox", &["firefox"], "-private-window"),
    ];

    let path_var = std::env::var_os("PATH")?;
    for &(name, bins, flag) in CANDIDATES {
        for bin in bins {
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join(bin);
                if candidate.is_file() {
                    return Some(PrivateBrowser {
                        name,
                        executable: candidate,
                        private_flag: flag,
                    });
                }
            }
        }
    }
    None
}

/// Opens `raw_url` in an Incognito / Private window of an installed supported browser.
/// Never falls back silently to a normal (cookie-sharing) browser window.
pub fn open_url_in_incognito(raw_url: &str) -> AppResult<String> {
    let url = validate_oauth_web_url(raw_url)?;
    let Some(browser) = detect_private_browser() else {
        return Err(AppError::InvalidInput(
            "未检测到支持命令行无痕模式的浏览器（Chrome / Edge / Brave / Firefox），请点「复制链接」后手动粘贴到隐私窗口打开".to_owned(),
        ));
    };

    #[cfg(target_os = "macos")]
    {
        // `open -na` passes `--args --incognito` reliably even when the browser is already running.
        let status = Command::new("/usr/bin/open")
            .args(["-na", browser.app_name, "--args", browser.private_flag, &url])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| AppError::InvalidInput(format!("启动 {} 无痕窗口失败: {e}", browser.name)))?;
        if !status.success() {
            return Err(AppError::InvalidInput(format!(
                "启动 {} 无痕窗口失败，请点「复制链接」手动在无痕窗口打开",
                browser.name
            )));
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        let mut cmd = Command::new(&browser.executable);
        cmd.args([browser.private_flag, &url])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd.spawn()
            .map_err(|e| AppError::InvalidInput(format!("启动 {} 无痕窗口失败: {e}", browser.name)))?;
    }

    Ok(format!("已在 {} 无痕窗口打开", browser.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_oauth_web_url_should_require_clean_https() {
        assert!(validate_oauth_web_url("https://accounts.google.com/o/oauth2/auth?a=1").is_ok());
        assert!(validate_oauth_web_url("http://accounts.google.com/o/oauth2/auth").is_err());
        assert!(validate_oauth_web_url("https://user:pass@accounts.google.com/").is_err());
        assert!(validate_oauth_web_url("https://accounts.google.com/\nfoo").is_err());
    }
}
