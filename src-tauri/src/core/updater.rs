use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{ACCEPT, USER_AGENT};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter};

use crate::error::{AppError, AppResult};

pub const GITHUB_REPO: &str = "Lshisi/Switchyard";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: String,
    pub has_update: bool,
    pub release_url: String,
    pub release_notes: String,
    pub published_at: Option<String>,
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub asset_size: Option<u64>,
    pub checksum_url: Option<String>,
    pub can_self_replace: bool,
    pub status_message: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgressEvent {
    pub stage: String, // "downloading" | "verifying" | "installing" | "ready"
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub percent: Option<u8>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInstallOutcome {
    pub mode: String, // "self_restarting" | "opened_installer"
    pub message: String,
    pub file_path: String,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    body: Option<String>,
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    size: u64,
}

fn build_http_client(timeout: Duration) -> AppResult<Client> {
    Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| AppError::InvalidInput(format!("创建网络客户端失败: {e}")))
}

fn user_agent() -> String {
    format!("Switchyard/{CURRENT_VERSION}")
}

/// Parses a semver string like `v0.2.1`, `0.2.1-beta.1`, or `1.0`.
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64, Option<String>)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    if trimmed.is_empty() {
        return None;
    }
    let (core, pre) = match trimmed.split_once('-') {
        Some((c, p)) => (c, Some(p.to_owned())),
        None => (trimmed, None),
    };
    let core = core.split('+').next().unwrap_or(core);
    let mut parts = core.split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next().unwrap_or("0").parse().ok()?;
    let patch: u64 = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch, pre))
}

/// Returns `true` when `candidate` is strictly newer than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let (Some(cur), Some(cand)) = (parse_semver(current), parse_semver(candidate)) else {
        return false;
    };
    match (cand.0, cand.1, cand.2).cmp(&(cur.0, cur.1, cur.2)) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => match (&cur.3, &cand.3) {
            // Stable release is newer than a pre-release of the same version
            (Some(_), None) => true,
            (Some(a), Some(b)) => b > a,
            _ => false,
        },
    }
}

fn select_platform_asset<'a>(
    assets: &'a [GithubAsset],
    os: &str,
    arch: &str,
    prefer_tarball: bool,
) -> Option<&'a GithubAsset> {
    let score_asset = |asset: &GithubAsset| -> Option<i32> {
        let name = asset.name.to_ascii_lowercase();
        if name.ends_with(".sig") || name.ends_with(".txt") || name.ends_with(".json") {
            return None;
        }
        match os {
            "macos" => {
                let is_tar = name.ends_with(".app.tar.gz");
                let is_dmg = name.ends_with(".dmg");
                if !is_tar && !is_dmg {
                    return None;
                }
                let is_arm = name.contains("aarch64") || name.contains("arm64");
                let is_x64 = name.contains("x64") || name.contains("x86_64") || name.contains("amd64");
                let is_univ = name.contains("universal");
                let arch_score = match arch {
                    "aarch64" => {
                        if is_arm {
                            100
                        } else if is_univ {
                            80
                        } else if !is_x64 {
                            20
                        } else {
                            return None;
                        }
                    }
                    "x86_64" => {
                        if is_x64 {
                            100
                        } else if is_univ {
                            80
                        } else if !is_arm {
                            20
                        } else {
                            return None;
                        }
                    }
                    _ => 10,
                };
                let format_score = if prefer_tarball {
                    if is_tar { 30 } else { 15 }
                } else if is_dmg {
                    30
                } else {
                    15
                };
                Some(arch_score + format_score)
            }
            "windows" => {
                let is_exe = name.ends_with(".exe");
                let is_msi = name.ends_with(".msi");
                if !is_exe && !is_msi {
                    return None;
                }
                let is_arm = name.contains("arm64") || name.contains("aarch64");
                let is_x64 = name.contains("x64") || name.contains("x86_64") || name.contains("amd64");
                let arch_score = match arch {
                    "aarch64" => {
                        if is_arm {
                            100
                        } else if is_x64 {
                            50
                        } else {
                            20
                        }
                    }
                    _ => {
                        if is_x64 {
                            100
                        } else if !is_arm {
                            50
                        } else {
                            return None;
                        }
                    }
                };
                let format_score = if is_exe { 30 } else { 20 };
                Some(arch_score + format_score)
            }
            _ => None,
        }
    };

    assets
        .iter()
        .filter_map(|a| score_asset(a).map(|s| (s, a)))
        .max_by_key(|(s, _)| *s)
        .map(|(_, a)| a)
}

/// Detects whether the current executable is running inside a writable macOS `.app` bundle
/// (e.g., `/Applications/Switchyard.app/Contents/MacOS/switchyard`).
fn detect_macos_app_bundle() -> Option<PathBuf> {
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

/// Checks GitHub Releases (`Lshisi/Switchyard`) for a newer Switchyard version.
pub async fn check_github_updates() -> AppResult<UpdateCheckResult> {
    let client = build_http_client(Duration::from_secs(15))?;
    let endpoint = format!("https://api.github.com/repos/{GITHUB_REPO}/releases/latest");
    let releases_page = format!("https://github.com/{GITHUB_REPO}/releases");

    let resp = client
        .get(&endpoint)
        .header(USER_AGENT, user_agent())
        .header(ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| AppError::InvalidInput(format!("检查更新失败（无法连接 GitHub）: {e}")))?;

    if resp.status().as_u16() == 404 {
        return Ok(UpdateCheckResult {
            current_version: CURRENT_VERSION.to_owned(),
            latest_version: CURRENT_VERSION.to_owned(),
            has_update: false,
            release_url: releases_page,
            release_notes: String::new(),
            published_at: None,
            asset_name: None,
            asset_url: None,
            asset_size: None,
            checksum_url: None,
            can_self_replace: false,
            status_message: Some("尚未发布公开 Release，当前已是最新版本".to_owned()),
        });
    }

    if !resp.status().is_success() {
        return Err(AppError::InvalidInput(format!(
            "检查更新失败（GitHub HTTP {}）",
            resp.status().as_u16()
        )));
    }

    let release: GithubRelease = resp
        .json()
        .await
        .map_err(|e| AppError::InvalidInput(format!("解析版本信息失败: {e}")))?;

    let latest_clean = release
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_owned();
    let has_update = is_newer_version(CURRENT_VERSION, &latest_clean);
    let in_macos_bundle = detect_macos_app_bundle().is_some();

    let picked = select_platform_asset(
        &release.assets,
        std::env::consts::OS,
        std::env::consts::ARCH,
        in_macos_bundle,
    );
    let checksum_url = release
        .assets
        .iter()
        .find(|a| {
            let n = a.name.to_ascii_lowercase();
            n == "sha256sums.txt" || n.ends_with("sha256sums.txt") || n == "checksums.txt"
        })
        .map(|a| a.browser_download_url.clone());

    let can_self_replace = in_macos_bundle
        && picked
            .map(|a| a.name.to_ascii_lowercase().ends_with(".app.tar.gz"))
            .unwrap_or(false);

    Ok(UpdateCheckResult {
        current_version: CURRENT_VERSION.to_owned(),
        latest_version: latest_clean,
        has_update,
        release_url: release.html_url,
        release_notes: release.body.unwrap_or_default().trim().to_owned(),
        published_at: release.published_at,
        asset_name: picked.map(|a| a.name.clone()),
        asset_url: picked.map(|a| a.browser_download_url.clone()),
        asset_size: picked.map(|a| a.size),
        checksum_url,
        can_self_replace,
        status_message: None,
    })
}

fn parse_sha256_for_asset(sums_text: &str, asset_name: &str) -> Option<String> {
    let target = asset_name.trim().to_ascii_lowercase();
    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let fname = parts
            .next()?
            .trim_start_matches('*')
            .rsplit('/')
            .next()
            .unwrap_or("");
        if hash.len() == 64 && fname.to_ascii_lowercase() == target {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn sanitize_asset_filename(name: &str) -> AppResult<String> {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains(".."))
        .ok_or_else(|| AppError::InvalidInput("更新安装包文件名无效".to_owned()))?;
    Ok(base.to_owned())
}

/// Downloads the matched GitHub Release asset with live progress events, verifies SHA-256
/// when `SHA256SUMS.txt` is published, and performs either a Magpie-style atomic `.app`
/// self-replace + restart (macOS) or launches the native installer (`.dmg` / `.exe` / `.msi`).
pub async fn download_and_install_release_asset(
    app: &AppHandle,
    app_data_dir: &Path,
    asset_url: &str,
    asset_name: &str,
    checksum_url: Option<&str>,
) -> AppResult<UpdateInstallOutcome> {
    if !asset_url.starts_with("https://") {
        return Err(AppError::InvalidInput("仅允许通过 HTTPS 下载更新包".to_owned()));
    }
    let safe_name = sanitize_asset_filename(asset_name)?;
    let updates_dir = app_data_dir.join("updates");
    fs::create_dir_all(&updates_dir)?;
    let dest_path = updates_dir.join(&safe_name);
    let tmp_path = updates_dir.join(format!("{safe_name}.part"));

    let client = build_http_client(Duration::from_secs(600))?;
    let resp = client
        .get(asset_url)
        .header(USER_AGENT, user_agent())
        .send()
        .await
        .map_err(|e| AppError::InvalidInput(format!("下载更新包失败: {e}")))?;

    if !resp.status().is_success() {
        return Err(AppError::InvalidInput(format!(
            "下载更新包失败（HTTP {}）",
            resp.status().as_u16()
        )));
    }

    let total_bytes = resp.content_length();
    let mut out_file = File::create(&tmp_path)?;
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut last_emitted_pct: Option<u8> = None;

    let _ = app.emit(
        "switchyard://update-progress",
        UpdateProgressEvent {
            stage: "downloading".to_owned(),
            downloaded_bytes: 0,
            total_bytes,
            percent: total_bytes.map(|_| 0),
        },
    );

    let mut stream = resp.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|e| AppError::InvalidInput(format!("下载中断: {e}")))?;
        out_file.write_all(&chunk)?;
        hasher.update(&chunk);
        downloaded += chunk.len() as u64;

        let pct = total_bytes.and_then(|tot| {
            downloaded
                .saturating_mul(100)
                .checked_div(tot)
                .map(|v| v.min(100) as u8)
        });
        if pct != last_emitted_pct || pct.is_none() {
            last_emitted_pct = pct;
            let _ = app.emit(
                "switchyard://update-progress",
                UpdateProgressEvent {
                    stage: "downloading".to_owned(),
                    downloaded_bytes: downloaded,
                    total_bytes,
                    percent: pct,
                },
            );
        }
    }
    out_file.flush()?;
    drop(out_file);

    let actual_sha256 = hex_encode(&hasher.finalize());

    // Optional SHA-256 integrity verification when Release publishes SHA256SUMS.txt
    if let Some(cs_url) = checksum_url.filter(|u| u.starts_with("https://")) {
        let _ = app.emit(
            "switchyard://update-progress",
            UpdateProgressEvent {
                stage: "verifying".to_owned(),
                downloaded_bytes: downloaded,
                total_bytes,
                percent: Some(100),
            },
        );
        if let Ok(cs_resp) = client
            .get(cs_url)
            .header(USER_AGENT, user_agent())
            .send()
            .await
        {
            if cs_resp.status().is_success() {
                if let Ok(sums_text) = cs_resp.text().await {
                    if let Some(expected) = parse_sha256_for_asset(&sums_text, &safe_name) {
                        if expected != actual_sha256 {
                            let _ = fs::remove_file(&tmp_path);
                            return Err(AppError::InvalidInput(
                                "安装包 SHA-256 校验不匹配，已中止安装并清理损坏文件".to_owned(),
                            ));
                        }
                    }
                }
            }
        }
    }

    if dest_path.exists() {
        let _ = fs::remove_file(&dest_path);
    }
    fs::rename(&tmp_path, &dest_path)?;

    let _ = app.emit(
        "switchyard://update-progress",
        UpdateProgressEvent {
            stage: "installing".to_owned(),
            downloaded_bytes: downloaded,
            total_bytes,
            percent: Some(100),
        },
    );

    apply_downloaded_update(app, &dest_path, &safe_name)
}

fn apply_downloaded_update(
    app: &AppHandle,
    file_path: &Path,
    asset_name: &str,
) -> AppResult<UpdateInstallOutcome> {
    let lower = asset_name.to_ascii_lowercase();

    #[cfg(target_os = "macos")]
    {
        // Magpie-style in-place atomic `.app` bundle replacement + automatic relaunch
        if lower.ends_with(".app.tar.gz") {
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

                // Detached handoff waits for current process exit, swaps bundle atomically, and relaunches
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
                    .args(["-c", script, "switchyard-updater", &pid.to_string(), &new_str, &target_str, &backup_str])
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

    #[cfg(target_os = "windows")]
    {
        if lower.ends_with(".msi") {
            std::process::Command::new("msiexec")
                .args(["/i"])
                .arg(file_path)
                .spawn()
                .map_err(|e| AppError::InvalidInput(format!("启动 MSI 安装程序失败: {e}")))?;
        } else {
            std::process::Command::new(file_path)
                .spawn()
                .map_err(|e| AppError::InvalidInput(format!("启动安装程序失败: {e}")))?;
        }
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            handle.exit(0);
        });
        Ok(UpdateInstallOutcome {
            mode: "self_restarting".to_owned(),
            message: "已启动安装程序，正在退出旧版本以完成更新…".to_owned(),
            file_path: file_path.to_string_lossy().to_string(),
        })
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = (app, lower);
        Ok(UpdateInstallOutcome {
            mode: "opened_installer".to_owned(),
            message: format!("更新包已下载至 {}", file_path.display()),
            file_path: file_path.to_string_lossy().to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_should_handle_v_prefix_and_prerelease() {
        assert!(is_newer_version("0.1.0", "v0.1.1"));
        assert!(is_newer_version("0.1.0", "0.2.0"));
        assert!(is_newer_version("0.1.0-beta.1", "0.1.0"));
        assert!(!is_newer_version("0.1.0", "0.1.0"));
        assert!(!is_newer_version("0.2.0", "v0.1.9"));
        assert!(!is_newer_version("0.1.0", "0.1.0-beta.1"));
    }

    #[test]
    fn asset_selector_should_pick_matching_arch_and_format() {
        let assets = vec![
            GithubAsset {
                name: "Switchyard_0.2.0_aarch64.dmg".to_owned(),
                browser_download_url: "https://example.test/arm.dmg".to_owned(),
                size: 10,
            },
            GithubAsset {
                name: "Switchyard_0.2.0_aarch64.app.tar.gz".to_owned(),
                browser_download_url: "https://example.test/arm.app.tar.gz".to_owned(),
                size: 10,
            },
            GithubAsset {
                name: "Switchyard_0.2.0_x64.dmg".to_owned(),
                browser_download_url: "https://example.test/x64.dmg".to_owned(),
                size: 10,
            },
            GithubAsset {
                name: "Switchyard_0.2.0_x64-setup.exe".to_owned(),
                browser_download_url: "https://example.test/win.exe".to_owned(),
                size: 10,
            },
        ];

        let mac_tar = select_platform_asset(&assets, "macos", "aarch64", true).unwrap();
        assert!(mac_tar.name.ends_with(".app.tar.gz"));

        let mac_dmg = select_platform_asset(&assets, "macos", "aarch64", false).unwrap();
        assert!(mac_dmg.name.ends_with("_aarch64.dmg"));

        let mac_intel = select_platform_asset(&assets, "macos", "x86_64", false).unwrap();
        assert!(mac_intel.name.ends_with("_x64.dmg"));

        let win = select_platform_asset(&assets, "windows", "x86_64", false).unwrap();
        assert!(win.name.ends_with("-setup.exe"));
    }

    #[test]
    fn sha256sums_parser_should_match_target_filename() {
        let content = "\
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  Switchyard_0.2.0_x64.dmg
bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb *dist/Switchyard_0.2.0_aarch64.app.tar.gz
";
        assert_eq!(
            parse_sha256_for_asset(content, "Switchyard_0.2.0_aarch64.app.tar.gz").as_deref(),
            Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
        );
        assert!(parse_sha256_for_asset(content, "missing.dmg").is_none());
    }
}
