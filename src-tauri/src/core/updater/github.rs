//! GitHub Releases check, streamed HTTPS download, and SHA-256 verification.

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{ACCEPT, USER_AGENT};
use reqwest::Client;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter};

use crate::error::{AppError, AppResult};

use super::{
    apply_downloaded_update, detect_platform_asset_preference, is_newer_version,
    parse_sha256_for_asset, sanitize_asset_filename, select_platform_asset, UpdateCheckResult,
    UpdateInstallOutcome, UpdateProgressEvent, CURRENT_VERSION, GITHUB_REPO,
};

#[derive(Debug, Deserialize)]
pub(super) struct GithubRelease {
    pub(super) tag_name: String,
    pub(super) html_url: String,
    pub(super) body: Option<String>,
    pub(super) published_at: Option<String>,
    #[serde(default)]
    pub(super) assets: Vec<GithubAsset>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct GithubAsset {
    pub(super) name: String,
    pub(super) browser_download_url: String,
    pub(super) size: u64,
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

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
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
    let pref = detect_platform_asset_preference();

    let picked = select_platform_asset(
        &release.assets,
        std::env::consts::OS,
        std::env::consts::ARCH,
        pref,
    );
    let checksum_url = release
        .assets
        .iter()
        .find(|a| {
            let n = a.name.to_ascii_lowercase();
            n == "sha256sums.txt" || n.ends_with("sha256sums.txt") || n == "checksums.txt"
        })
        .map(|a| a.browser_download_url.clone());

    let can_self_replace = match (std::env::consts::OS, picked) {
        ("macos", Some(asset)) => {
            pref.prefer_macos_tarball && asset.name.to_ascii_lowercase().ends_with(".app.tar.gz")
        }
        ("windows", Some(asset)) => {
            let lower = asset.name.to_ascii_lowercase();
            lower.ends_with(".exe") || lower.ends_with(".msi")
        }
        _ => false,
    };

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

/// Downloads the matched GitHub Release asset with live progress events, verifies SHA-256
/// when `SHA256SUMS.txt` is published, and performs an in-place upgrade + automatic relaunch.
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
