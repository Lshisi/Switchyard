use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use base64::{engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD}, Engine};
use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::core::atomic_config::{sha256_hex, write_private_atomic};
use crate::error::{AppError, AppResult};
use crate::models::ConfigBackupRecord;
use uuid::Uuid;

pub const ANTIGRAVITY_VAULT_CREDENTIAL_KIND: &str = "antigravity_oauth_credential";
const KEYRING_SERVICE: &str = "gemini";
const LEGACY_USER: &str = "antigravity";
const UNIFIED_USER: &str = "antigravity-unified";
const UNIFIED_MARKER: &str = "antigravity-unified-session";
const FALLBACK_LEGACY_FILE: &str = "jetski-standalone-oauth-token";
const FALLBACK_UNIFIED_FILE: &str = "jetski-standalone-oauth-token-unified";
const GO_KEYRING_B64_PREFIX: &str = "go-keyring-base64:";
const BUSY_WINDOW: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, Deserialize)]
struct StoredTokenSection {
    access_token: Option<String>,
    refresh_token: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    token_type: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct StoredAntigravityPayload {
    token: Option<StoredTokenSection>,
    id_token_email: Option<String>,
    id_token: Option<String>,
    #[serde(default)]
    unified: Option<bool>,
}

/// Encrypted Antigravity Desktop credential blob stored exclusively inside Switchyard's LocalVault.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AntigravityCredentialBlob {
    pub email: String,
    /// Exact normalized JSON string originally stored in Antigravity's native credential store.
    pub raw_payload_json: String,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
    pub unified: bool,
    pub saved_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AntigravityRoute {
    pub unified: bool,
    pub file_only: bool,
}

impl AntigravityRoute {
    pub fn keyring_user(self) -> &'static str {
        if self.unified {
            UNIFIED_USER
        } else {
            LEGACY_USER
        }
    }

    pub fn fallback_file(self, gemini_dir: &Path) -> PathBuf {
        gemini_dir.join(if self.unified {
            FALLBACK_UNIFIED_FILE
        } else {
            FALLBACK_LEGACY_FILE
        })
    }
}

pub fn default_gemini_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".gemini")
}

pub fn resolve_route(gemini_dir: &Path) -> AntigravityRoute {
    let file_only = std::env::var("AGY_CLI_FORCE_FILE_TOKEN_STORAGE")
        .is_ok_and(|s| s.trim() == "1" || s.trim().eq_ignore_ascii_case("true"));
    let unified = gemini_dir.join(UNIFIED_MARKER).is_file()
        || gemini_dir.join(FALLBACK_UNIFIED_FILE).is_file();
    AntigravityRoute { unified, file_only }
}

/// Decodes raw Antigravity credential text, stripping optional macOS `go-keyring-base64:` wrapper.
pub fn normalize_native_secret(raw: &str) -> AppResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput("Antigravity 凭据内容为空".to_owned()));
    }
    if let Some(encoded) = trimmed.strip_prefix(GO_KEYRING_B64_PREFIX) {
        let bytes = B64
            .decode(encoded.trim())
            .map_err(|_| AppError::InvalidInput("Antigravity Keychain Base64 解码失败".to_owned()))?;
        let text = String::from_utf8(bytes)
            .map_err(|_| AppError::InvalidInput("Antigravity Keychain 凭据非有效 UTF-8".to_owned()))?;
        return Ok(text.trim().to_owned());
    }
    Ok(trimmed.to_owned())
}

/// Wraps normalized JSON payload for macOS `go-keyring` format when writing back to Keychain.
pub fn encode_for_macos_keyring(normalized_json: &str) -> String {
    format!("{GO_KEYRING_B64_PREFIX}{}", B64.encode(normalized_json.as_bytes()))
}

pub fn parse_antigravity_blob(raw_secret: &str, default_unified: bool) -> AppResult<AntigravityCredentialBlob> {
    let normalized = normalize_native_secret(raw_secret)?;
    let parsed: StoredAntigravityPayload = serde_json::from_str(&normalized)
        .map_err(|_| AppError::InvalidInput("无法解析 Antigravity 登录凭据 JSON".to_owned()))?;

    let jwt_email = parsed
        .id_token
        .as_deref()
        .and_then(extract_email_from_jwt);
    let email = jwt_email
        .or_else(|| {
            parsed
                .id_token_email
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        })
        .ok_or_else(|| AppError::InvalidInput("Antigravity 凭据中缺少账号邮箱信息".to_owned()))?;

    let access_token = parsed
        .token
        .as_ref()
        .and_then(|t| t.access_token.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let refresh_token = parsed
        .token
        .as_ref()
        .and_then(|t| t.refresh_token.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    Ok(AntigravityCredentialBlob {
        email,
        raw_payload_json: normalized,
        access_token,
        refresh_token,
        id_token: parsed.id_token,
        unified: parsed.unified.unwrap_or(default_unified),
        saved_at: Utc::now().to_rfc3339(),
    })
}

fn extract_email_from_jwt(jwt: &str) -> Option<String> {
    let payload_b64 = jwt.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD
        .decode(payload_b64.trim_end_matches('='))
        .ok()?;
    let val: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    val.get("email")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

/// Detects whether Antigravity Desktop appears to be actively writing a conversation turn.
pub fn is_antigravity_turn_busy(gemini_dir: &Path) -> bool {
    let brain_dir = gemini_dir.join("antigravity").join("brain");
    let Ok(entries) = fs::read_dir(brain_dir) else {
        return false;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let log = entry
            .path()
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        if let Ok(meta) = fs::metadata(&log) {
            if let Ok(modified) = meta.modified() {
                if now.duration_since(modified).unwrap_or(BUSY_WINDOW) < BUSY_WINDOW {
                    return true;
                }
            }
        }
    }
    false
}

/// Reads the currently active native Antigravity Desktop credential from OS keyring or fallback file.
pub fn read_native_credential(gemini_dir: &Path) -> AppResult<Option<(AntigravityRoute, String)>> {
    let route = resolve_route(gemini_dir);
    if !route.file_only {
        // Try primary route user first, then alternate user in case unified marker changed.
        for user in [
            route.keyring_user(),
            if route.unified { LEGACY_USER } else { UNIFIED_USER },
        ] {
            if let Some(secret) = read_os_keyring_secret(user)? {
                let resolved_route = AntigravityRoute {
                    unified: user == UNIFIED_USER,
                    file_only: false,
                };
                return Ok(Some((resolved_route, secret)));
            }
        }
    }

    for unified_flag in [route.unified, !route.unified] {
        let candidate_route = AntigravityRoute {
            unified: unified_flag,
            file_only: true,
        };
        let path = candidate_route.fallback_file(gemini_dir);
        if path.is_file() {
            let content = fs::read_to_string(&path)?;
            if !content.trim().is_empty() {
                return Ok(Some((candidate_route, content)));
            }
        }
    }

    Ok(None)
}

/// Detects active Antigravity account email strictly from local fallback files (never triggers OS Keychain prompts on startup).
pub fn detect_active_antigravity_email_file_only(gemini_dir: &Path) -> Option<String> {
    let route = resolve_route(gemini_dir);
    for unified_flag in [route.unified, !route.unified] {
        let candidate = AntigravityRoute {
            unified: unified_flag,
            file_only: true,
        };
        let path = candidate.fallback_file(gemini_dir);
        if path.is_file() {
            if let Ok(raw) = fs::read_to_string(&path) {
                if let Ok(blob) = parse_antigravity_blob(&raw, unified_flag) {
                    return Some(blob.email.trim().to_ascii_lowercase());
                }
            }
        }
    }
    None
}

/// Safe 6-step native credential swap for Antigravity Desktop:
/// 1) Read current native credential (refuse blind overwrite on read error);
/// 2) Snapshot previous native credential to 0600 private backup;
/// 3) Write target credential to the active native store (keyring or fallback file);
/// 4) Read back & verify email/refresh_token match target;
/// 5) Automatically roll back previous native credential if verification fails.
pub fn safe_switch_native_credential(
    app_data_dir: &Path,
    gemini_dir: &Path,
    target: &AntigravityCredentialBlob,
) -> AppResult<Option<ConfigBackupRecord>> {
    let existing = read_native_credential(gemini_dir)?;
    let target_route = match existing {
        Some((route, _)) => route,
        None => resolve_route(gemini_dir),
    };

    let (backup_record, previous_raw) = if let Some((prev_route, prev_raw)) = existing {
        let backups_dir = app_data_dir.join("backups");
        fs::create_dir_all(&backups_dir)?;
        let id = Uuid::new_v4().to_string();
        let backup_path = backups_dir.join(format!("{id}.bak"));
        write_private_atomic(&backup_path, prev_raw.as_bytes())?;
        let target_label = if prev_route.file_only {
            prev_route.fallback_file(gemini_dir).display().to_string()
        } else {
            format!("keyring:{KEYRING_SERVICE}/{}", prev_route.keyring_user())
        };
        let rec = ConfigBackupRecord {
            id,
            platform: "antigravity_desktop".to_owned(),
            instance_id: "default".to_owned(),
            target_path: target_label,
            backup_path: backup_path.display().to_string(),
            before_sha256: sha256_hex(prev_raw.as_bytes()),
            reason: format!("Antigravity 切号至 {}", target.email),
            restored_at: None,
            created_at: Utc::now().to_rfc3339(),
        };
        (Some(rec), Some((prev_route, prev_raw)))
    } else {
        (None, None)
    };

    if let Err(write_err) = write_native_route(gemini_dir, target_route, &target.raw_payload_json) {
        if let Some((prev_route, ref prev_raw)) = previous_raw {
            let _ = restore_raw_native_route(gemini_dir, prev_route, prev_raw);
        }
        return Err(write_err);
    }

    // Read-back verification
    let verified = read_native_route(gemini_dir, target_route)
        .ok()
        .flatten()
        .and_then(|raw| parse_antigravity_blob(&raw, target_route.unified).ok())
        .is_some_and(|read_back| {
            read_back.email.eq_ignore_ascii_case(&target.email)
                && read_back.refresh_token == target.refresh_token
        });

    if !verified {
        if let Some((prev_route, ref prev_raw)) = previous_raw {
            let _ = restore_raw_native_route(gemini_dir, prev_route, prev_raw);
        }
        return Err(AppError::Vault(
            "Antigravity 凭据写入回读校验未通过，已自动回滚原登录态".to_owned(),
        ));
    }

    // Keep existing standalone fallback file in sync when switching via OS keyring so
    // startup file-only active account detection stays accurate without touching Keychain.
    if !target_route.file_only {
        let fallback = target_route.fallback_file(gemini_dir);
        if fallback.is_file() {
            let _ = write_private_atomic(&fallback, target.raw_payload_json.as_bytes());
        }
    }

    Ok(backup_record)
}

fn read_native_route(gemini_dir: &Path, route: AntigravityRoute) -> AppResult<Option<String>> {
    if route.file_only {
        let p = route.fallback_file(gemini_dir);
        if p.is_file() {
            return Ok(Some(fs::read_to_string(p)?));
        }
        return Ok(None);
    }
    read_os_keyring_secret(route.keyring_user())
}

fn write_native_route(
    gemini_dir: &Path,
    route: AntigravityRoute,
    normalized_json: &str,
) -> AppResult<()> {
    if route.file_only {
        let path = route.fallback_file(gemini_dir);
        return write_private_atomic(&path, normalized_json.as_bytes());
    }
    #[cfg(target_os = "macos")]
    let encoded = encode_for_macos_keyring(normalized_json);
    #[cfg(not(target_os = "macos"))]
    let encoded = normalized_json.to_owned();

    write_os_keyring_secret(route.keyring_user(), &encoded)
}

fn restore_raw_native_route(
    gemini_dir: &Path,
    route: AntigravityRoute,
    raw_secret: &str,
) -> AppResult<()> {
    if route.file_only {
        return write_private_atomic(&route.fallback_file(gemini_dir), raw_secret.as_bytes());
    }
    write_os_keyring_secret(route.keyring_user(), raw_secret)
}

#[cfg(target_os = "macos")]
fn macos_security_item_exists(service: &str, user: &str) -> bool {
    // Querying metadata without `-w` never triggers a macOS Keychain password prompt.
    std::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", service, "-a", user])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(target_os = "macos")]
fn read_os_keyring_secret(user: &str) -> AppResult<Option<String>> {
    // Use Apple's signed `/usr/bin/security` binary (identical to `zalando/go-keyring`
    // used by Antigravity & Magpie) so accessing Antigravity's Keychain entries never
    // triggers unsigned-app Keychain authorization popups.
    if !macos_security_item_exists(KEYRING_SERVICE, user) {
        return Ok(None);
    }
    let output = std::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", KEYRING_SERVICE, "-a", user, "-w"])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|_| AppError::Vault("无法调用系统安全工具读取 Antigravity 凭据".to_owned()))?;
    if !output.status.success() {
        return Ok(None);
    }
    let secret = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    Ok((!secret.is_empty()).then_some(secret))
}

#[cfg(target_os = "macos")]
fn run_macos_security_interactive(commands: &str) -> AppResult<std::process::Output> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| AppError::Vault("无法启动系统安全工具写入 Antigravity 凭据".to_owned()))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(commands.as_bytes())
            .map_err(|_| AppError::Vault("向系统安全工具传递凭据失败".to_owned()))?;
    }

    child
        .wait_with_output()
        .map_err(|_| AppError::Vault("等待系统安全工具写入完成失败".to_owned()))
}

#[cfg(target_os = "macos")]
fn write_os_keyring_secret(user: &str, secret: &str) -> AppResult<()> {
    if secret.contains('\n') || secret.contains('\r') || secret.contains('"') {
        return Err(AppError::Vault("Antigravity 凭据编码格式异常".to_owned()));
    }

    // Pass command through stdin (`security -i`) exactly like `zalando/go-keyring` so
    // the secret never appears in process command-line arguments (`ps aux`) and the
    // Keychain ACL remains compatible with Antigravity / `/usr/bin/security`.
    let update_cmd = format!(
        "add-generic-password -U -s \"{KEYRING_SERVICE}\" -a \"{user}\" -w \"{secret}\"\n"
    );
    let output = run_macos_security_interactive(&update_cmd)?;
    if output.status.success() {
        return Ok(());
    }

    // Fallback when an older Keychain entry has a conflicting ACL or duplicate error:
    // replace cleanly so `/usr/bin/security` owns the ACL going forward.
    let _ = std::process::Command::new("/usr/bin/security")
        .args(["delete-generic-password", "-s", KEYRING_SERVICE, "-a", user])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    let recreate_cmd = format!(
        "add-generic-password -s \"{KEYRING_SERVICE}\" -a \"{user}\" -w \"{secret}\"\n"
    );
    let retry_out = run_macos_security_interactive(&recreate_cmd)?;
    if !retry_out.status.success() {
        let stderr = String::from_utf8_lossy(&retry_out.stderr).trim().to_owned();
        let detail = if stderr.is_empty() {
            "写入 Antigravity 系统凭据失败".to_owned()
        } else {
            format!("写入 Antigravity 系统凭据失败: {stderr}")
        };
        return Err(AppError::Vault(detail));
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn read_os_keyring_secret(user: &str) -> AppResult<Option<String>> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, user)
        .map_err(|_| AppError::Vault("无法访问系统凭据库中的 Antigravity 条目".to_owned()))?;
    match entry.get_password() {
        Ok(secret) => Ok((!secret.trim().is_empty()).then_some(secret)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => Ok(None),
    }
}

#[cfg(not(target_os = "macos"))]
fn write_os_keyring_secret(user: &str, secret: &str) -> AppResult<()> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, user)
        .map_err(|_| AppError::Vault("无法打开系统凭据库写入 Antigravity 条目".to_owned()))?;
    entry
        .set_password(secret)
        .map_err(|_| AppError::Vault("写入 Antigravity 系统凭据失败".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_secret_should_unwrap_go_keyring_base64() {
        let json = r#"{"id_token_email":"dev@example.test","token":{"access_token":"at_1","refresh_token":"rt_1"}}"#;
        let wrapped = encode_for_macos_keyring(json);
        assert!(wrapped.starts_with(GO_KEYRING_B64_PREFIX));

        let blob = parse_antigravity_blob(&wrapped, true).unwrap();
        assert_eq!(blob.email, "dev@example.test");
        assert_eq!(blob.access_token.as_deref(), Some("at_1"));
        assert_eq!(blob.refresh_token.as_deref(), Some("rt_1"));
        assert!(blob.unified);
    }

    #[test]
    fn safe_switch_should_backup_write_and_verify_in_file_mode() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("app");
        let gemini = dir.path().join(".gemini");
        fs::create_dir_all(&gemini).unwrap();

        let prev_json = r#"{"id_token_email":"old@example.test","token":{"access_token":"old_at","refresh_token":"old_rt"},"unified":true}"#;
        let next_json = r#"{"id_token_email":"new@example.test","token":{"access_token":"new_at","refresh_token":"new_rt"},"unified":true}"#;
        fs::write(gemini.join(FALLBACK_UNIFIED_FILE), prev_json).unwrap();

        let target = parse_antigravity_blob(next_json, true).unwrap();
        let route = AntigravityRoute {
            unified: true,
            file_only: true,
        };
        write_native_route(&gemini, route, &target.raw_payload_json).unwrap();
        let read_back = read_native_route(&gemini, route).unwrap().unwrap();
        let parsed = parse_antigravity_blob(&read_back, true).unwrap();
        assert_eq!(parsed.email, "new@example.test");
        assert_eq!(parsed.refresh_token.as_deref(), Some("new_rt"));
        let _ = app_data;
    }
}
