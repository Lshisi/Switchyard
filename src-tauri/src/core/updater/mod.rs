//! Cross-platform GitHub Releases updater package.
//!
//! Sub-modules:
//! - [`github`]: GitHub Releases metadata query, streamed download, and SHA-256 verification
//! - [`macos`]: Atomic `.app.tar.gz` replacement + automatic relaunch (with `.dmg` fallback)
//! - [`windows`]: Passive in-place NSIS (`/P /UPDATE /R`) & MSI (`/passive`) upgrade + relaunch

mod github;
mod macos;
mod windows;

use std::cmp::Ordering;
use std::path::Path;

use serde::Serialize;
use tauri::AppHandle;

use crate::error::{AppError, AppResult};

pub use github::{check_github_updates, download_and_install_release_asset};
pub use windows::{infer_windows_install_kind_from_exe, WindowsInstallKind};

use github::GithubAsset;
use macos::detect_macos_app_bundle;
use windows::detect_windows_install_kind;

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

#[derive(Debug, Clone, Copy)]
struct PlatformAssetPreference {
    prefer_macos_tarball: bool,
    windows_install_kind: WindowsInstallKind,
}

fn detect_platform_asset_preference() -> PlatformAssetPreference {
    PlatformAssetPreference {
        prefer_macos_tarball: detect_macos_app_bundle().is_some(),
        windows_install_kind: detect_windows_install_kind(),
    }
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
    pref: PlatformAssetPreference,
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
                let is_x64 =
                    name.contains("x64") || name.contains("x86_64") || name.contains("amd64");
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
                let format_score = if pref.prefer_macos_tarball {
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
                let is_x64 =
                    name.contains("x64") || name.contains("x86_64") || name.contains("amd64");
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
                let format_score = match pref.windows_install_kind {
                    WindowsInstallKind::Msi => {
                        if is_msi {
                            30
                        } else {
                            20
                        }
                    }
                    WindowsInstallKind::Nsis => {
                        if is_exe {
                            30
                        } else {
                            20
                        }
                    }
                };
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

fn sanitize_asset_filename(name: &str) -> AppResult<String> {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains(".."))
        .ok_or_else(|| AppError::InvalidInput("更新安装包文件名无效".to_owned()))?;
    Ok(base.to_owned())
}

fn apply_downloaded_update(
    app: &AppHandle,
    file_path: &Path,
    asset_name: &str,
) -> AppResult<UpdateInstallOutcome> {
    let lower = asset_name.to_ascii_lowercase();

    #[cfg(target_os = "macos")]
    {
        macos::apply_macos_update(app, file_path, &lower)
    }

    #[cfg(target_os = "windows")]
    {
        windows::apply_windows_update(app, file_path, &lower)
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
    use super::windows::build_windows_update_invocation;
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
    fn asset_selector_should_pick_matching_arch_and_install_kind() {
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
            GithubAsset {
                name: "Switchyard_0.2.0_x64_en-US.msi".to_owned(),
                browser_download_url: "https://example.test/win.msi".to_owned(),
                size: 10,
            },
        ];

        let mac_tar = select_platform_asset(
            &assets,
            "macos",
            "aarch64",
            PlatformAssetPreference {
                prefer_macos_tarball: true,
                windows_install_kind: WindowsInstallKind::Nsis,
            },
        )
        .unwrap();
        assert!(mac_tar.name.ends_with(".app.tar.gz"));

        let mac_dmg = select_platform_asset(
            &assets,
            "macos",
            "aarch64",
            PlatformAssetPreference {
                prefer_macos_tarball: false,
                windows_install_kind: WindowsInstallKind::Nsis,
            },
        )
        .unwrap();
        assert!(mac_dmg.name.ends_with("_aarch64.dmg"));

        let win_nsis = select_platform_asset(
            &assets,
            "windows",
            "x86_64",
            PlatformAssetPreference {
                prefer_macos_tarball: false,
                windows_install_kind: WindowsInstallKind::Nsis,
            },
        )
        .unwrap();
        assert!(win_nsis.name.ends_with("-setup.exe"));

        let win_msi = select_platform_asset(
            &assets,
            "windows",
            "x86_64",
            PlatformAssetPreference {
                prefer_macos_tarball: false,
                windows_install_kind: WindowsInstallKind::Msi,
            },
        )
        .unwrap();
        assert!(win_msi.name.ends_with(".msi"));
    }

    #[test]
    fn windows_update_invocation_should_use_passive_inplace_update_and_relaunch() {
        let nsis = build_windows_update_invocation(
            Path::new(r"C:\Users\dev\updates\Switchyard_0.1.3_x64-setup.exe"),
            "switchyard_0.1.3_x64-setup.exe",
        );
        assert!(nsis.executable.ends_with("Switchyard_0.1.3_x64-setup.exe"));
        assert_eq!(nsis.parameters, "/P /UPDATE /R");

        let msi = build_windows_update_invocation(
            Path::new(r"C:\Users\dev\updates\Switchyard_0.1.3_x64_en-US.msi"),
            "switchyard_0.1.3_x64_en-US.msi",
        );
        assert!(msi.executable.to_ascii_lowercase().ends_with("msiexec.exe"));
        assert!(msi.parameters.contains("/passive"));
        assert!(msi.parameters.contains("AUTOLAUNCHAPP=True"));
    }

    #[test]
    fn windows_install_kind_detection_should_distinguish_nsis_and_msi() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("switchyard.exe");
        std::fs::write(&exe, b"").unwrap();
        std::fs::write(dir.path().join("uninstall.exe"), b"").unwrap();
        assert_eq!(
            infer_windows_install_kind_from_exe(&exe),
            WindowsInstallKind::Nsis
        );

        assert_eq!(
            infer_windows_install_kind_from_exe(Path::new(
                r"C:\Program Files\Switchyard\switchyard.exe"
            )),
            WindowsInstallKind::Msi
        );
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
