use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use base64::{
    engine::general_purpose::{STANDARD as B64, URL_SAFE, URL_SAFE_NO_PAD},
    Engine,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::core::atomic_config::{sha256_hex, write_config_atomic, write_private_atomic};
use crate::error::{AppError, AppResult};
use crate::models::ConfigBackupRecord;

pub const ANTIGRAVITY_VAULT_CREDENTIAL_KIND: &str = "antigravity_oauth_credential";
const KEYRING_SERVICE: &str = "gemini";
const LEGACY_USER: &str = "antigravity";
const UNIFIED_USER: &str = "antigravity-unified";
const UNIFIED_MARKER: &str = "antigravity-unified-session";
const FILE_UNIFIED_MARKER: &str = "jetski-standalone-oauth-token-unified-session";
const KEYRING_TIMEOUT_MARKER: &str = "cache/antigravity-keyring-unavailable";
const FALLBACK_LEGACY_FILE: &str = "jetski-standalone-oauth-token";
const FALLBACK_UNIFIED_FILE: &str = "jetski-standalone-oauth-token-unified";
const CLI_DIR: &str = "antigravity-cli";
const CLI_TOKEN_FILE: &str = "antigravity-oauth-token";
const CLI_UNIFIED_TOKEN_FILE: &str = "antigravity-oauth-token-unified";
const CLI_UNIFIED_SESSION_FILE: &str = "antigravity-oauth-token-unified-session";
const CREDENTIAL_USER_SCOPE_FILE: &str = "credential-user-scope";
const APP_STORAGE_FILE: &str = "app_storage.json";
const LAST_LOGIN_USERNAME_KEY: &str = "agy.onboarding.lastLoginUsername";
const GO_KEYRING_B64_PREFIX: &str = "go-keyring-base64:";
const CLOUD_OAUTH_CLIENT_ID: &str =
    "884354919052-36trc1jjb3tguiac32ov6cod268c5blh.apps.googleusercontent.com";
const FLEXIBLE_API_SCOPE: &str = "https://www.googleapis.com/auth/flexible-api";
const BUSY_WINDOW: Duration = Duration::from_secs(8);
const KEYRING_TIMEOUT_WINDOW: Duration = Duration::from_secs(3600);
const WINDOWS_CRED_MAX_BLOB_SIZE: usize = 5 * 512;

#[derive(Debug, Clone, Deserialize)]
struct StoredTokenSection {
    access_token: Option<String>,
    refresh_token: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    token_type: Option<String>,
    #[serde(default)]
    scope: Option<String>,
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

#[cfg(target_os = "windows")]
fn delete_os_keyring_secret(user: &str) -> AppResult<()> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_NOT_FOUND;
    use windows::Win32::Security::Credentials::{CredDeleteW, CRED_TYPE_GENERIC};

    let target_name = format!("{KEYRING_SERVICE}:{user}");
    let target_wide: Vec<u16> = OsStr::new(&target_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `target_wide` is null-terminated UTF-16 valid for the duration of `CredDeleteW`.
    unsafe {
        match CredDeleteW(PCWSTR(target_wide.as_ptr()), CRED_TYPE_GENERIC, Some(0)) {
            Ok(()) => Ok(()),
            Err(err) if err.code() == ERROR_NOT_FOUND.to_hresult() => Ok(()),
            Err(err) => Err(AppError::Vault(format!(
                "清理 Windows 凭据管理器中的旧 Antigravity 凭据失败: {err}"
            ))),
        }
    }
}

pub fn default_gemini_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".gemini")
}

/// Default Antigravity Desktop user-data directory (`%APPDATA%\Antigravity` on Windows,
/// `~/Library/Application Support/Antigravity` on macOS, `~/.config/Antigravity` on Linux).
pub fn default_antigravity_desktop_profile_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("Antigravity"))
}

fn is_file_storage_forced() -> bool {
    std::env::var("AGY_CLI_FORCE_FILE_TOKEN_STORAGE")
        .is_ok_and(|s| s.trim() == "1" || s.trim().eq_ignore_ascii_case("true"))
}

fn has_recent_keyring_timeout(gemini_dir: &Path, now: SystemTime) -> bool {
    let Ok(meta) = fs::metadata(gemini_dir.join(KEYRING_TIMEOUT_MARKER)) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    now.duration_since(modified).unwrap_or_default() < KEYRING_TIMEOUT_WINDOW
}

pub fn resolve_route_at(gemini_dir: &Path, forced: bool, now: SystemTime) -> AntigravityRoute {
    let unified = if forced {
        gemini_dir.join(FILE_UNIFIED_MARKER).is_file()
    } else {
        gemini_dir.join(UNIFIED_MARKER).is_file()
    };
    let file_only = forced || has_recent_keyring_timeout(gemini_dir, now);
    AntigravityRoute { unified, file_only }
}

pub fn resolve_route(gemini_dir: &Path) -> AntigravityRoute {
    resolve_route_at(gemini_dir, is_file_storage_forced(), SystemTime::now())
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
    format!(
        "{GO_KEYRING_B64_PREFIX}{}",
        B64.encode(normalized_json.as_bytes())
    )
}

fn decode_jwt_claims(jwt: &str) -> Option<Value> {
    let payload_b64 = jwt.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD
        .decode(payload_b64.trim_end_matches('='))
        .or_else(|_| URL_SAFE.decode(payload_b64))
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn extract_email_from_jwt(jwt: &str) -> Option<String> {
    let val = decode_jwt_claims(jwt)?;
    val.get("email")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn jwt_uses_cloud_client(jwt: &str) -> bool {
    decode_jwt_claims(jwt).is_some_and(|claims| {
        ["azp", "aud"]
            .iter()
            .any(|key| claims[*key].as_str() == Some(CLOUD_OAUTH_CLIENT_ID))
    })
}

fn scope_has_flexible_api(scope: Option<&str>) -> bool {
    scope.is_some_and(|raw| raw.split_whitespace().any(|s| s == FLEXIBLE_API_SCOPE))
}

pub fn parse_antigravity_blob(
    raw_secret: &str,
    default_unified: bool,
) -> AppResult<AntigravityCredentialBlob> {
    let normalized = normalize_native_secret(raw_secret)?;
    let parsed: StoredAntigravityPayload = serde_json::from_str(&normalized)
        .map_err(|_| AppError::InvalidInput("无法解析 Antigravity 登录凭据 JSON".to_owned()))?;

    let token = parsed.token.as_ref().ok_or_else(|| {
        AppError::InvalidInput("Antigravity 凭据处于未登录状态（缺少 token）".to_owned())
    })?;

    let access_token = token
        .access_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let refresh_token = token
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    if access_token.is_none() && refresh_token.is_none() {
        return Err(AppError::InvalidInput(
            "Antigravity 凭据缺少有效的登录令牌".to_owned(),
        ));
    }

    let jwt_email = parsed.id_token.as_deref().and_then(extract_email_from_jwt);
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

    let inferred_unified = parsed.unified.unwrap_or(default_unified)
        || scope_has_flexible_api(token.scope.as_deref())
        || parsed.id_token.as_deref().is_some_and(jwt_uses_cloud_client);

    Ok(AntigravityCredentialBlob {
        email,
        raw_payload_json: normalized,
        access_token,
        refresh_token,
        id_token: parsed.id_token,
        unified: inferred_unified,
        saved_at: Utc::now().to_rfc3339(),
    })
}

/// Returns `true` when the credential blob carries a non-empty OAuth refresh token.
pub fn has_antigravity_refresh_token(blob: &AntigravityCredentialBlob) -> bool {
    blob.refresh_token
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
}

/// Checks whether the Antigravity OAuth `access_token` is missing, has an unparseable
/// expiry, or expires within `lead_seconds` of `now`.
pub fn is_antigravity_token_expiring_soon_at(
    blob: &AntigravityCredentialBlob,
    lead_seconds: i64,
    now: DateTime<Utc>,
) -> bool {
    let has_access = blob
        .access_token
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    if !has_access {
        return true;
    }

    let expiry = serde_json::from_str::<Value>(&blob.raw_payload_json)
        .ok()
        .and_then(|v| {
            v.pointer("/token/expiry")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
                .map(|dt| dt.with_timezone(&Utc))
        });

    match expiry {
        Some(exp) => exp <= now + chrono::Duration::seconds(lead_seconds),
        None => true,
    }
}

/// Convenience wrapper checking token expiry against `Utc::now()`.
pub fn is_antigravity_token_expiring_soon(
    blob: &AntigravityCredentialBlob,
    lead_seconds: i64,
) -> bool {
    is_antigravity_token_expiring_soon_at(blob, lead_seconds, Utc::now())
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

/// Reads the currently signed-in native Antigravity Desktop credential from OS keyring or fallback file.
/// Ignores signed-out slots (e.g. `{"token": null}`) so local import never mistakes an empty slot for a login.
pub fn read_native_credential(gemini_dir: &Path) -> AppResult<Option<(AntigravityRoute, String)>> {
    let route = resolve_route(gemini_dir);
    let mut candidates = Vec::with_capacity(4);
    if !route.file_only {
        candidates.push(AntigravityRoute {
            unified: route.unified,
            file_only: false,
        });
    }
    candidates.push(AntigravityRoute {
        unified: route.unified,
        file_only: true,
    });
    if !route.file_only {
        candidates.push(AntigravityRoute {
            unified: !route.unified,
            file_only: false,
        });
    }
    candidates.push(AntigravityRoute {
        unified: !route.unified,
        file_only: true,
    });

    for candidate in candidates {
        if let Some(raw) = read_native_route(gemini_dir, candidate)? {
            if parse_antigravity_blob(&raw, candidate.unified).is_ok() {
                return Ok(Some((candidate, raw)));
            }
        }
    }

    Ok(None)
}

/// Resolves the currently active Antigravity Desktop account identity (canonical lowercase email):
/// - On Windows, always reads Win32 Credential Manager / fallback file live (< 1ms, never prompts)
///   so external switches or sign-outs reflect immediately without spawning `agy`.
/// - On macOS / Linux, prefers the cached identity (updated on startup, switch, import, and quiet sync)
///   and falls back to local files so Keychain never prompts during UI renders.
pub fn resolve_active_antigravity_identity(cached: Option<&str>) -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        let _ = cached;
        detect_active_antigravity_email_silent(&default_gemini_dir())
    }
    #[cfg(not(target_os = "windows"))]
    {
        cached
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .or_else(|| detect_active_antigravity_email_silent(&default_gemini_dir()))
    }
}

/// Silently detects the active Antigravity account email without triggering OS authorization dialogs:
/// - On Windows, Win32 `CredReadW` never prompts, so we inspect the active Credential Manager slot first.
/// - On macOS / Linux, only local fallback files are read so startup/background polling never triggers Keychain prompts.
pub fn detect_active_antigravity_email_silent(gemini_dir: &Path) -> Option<String> {
    let route = resolve_route(gemini_dir);
    #[cfg(target_os = "windows")]
    if !route.file_only {
        if let Ok(Some(raw)) = read_os_keyring_secret(route.keyring_user()) {
            if let Ok(blob) = parse_antigravity_blob(&raw, route.unified) {
                return Some(blob.email.trim().to_ascii_lowercase());
            }
        }
    }

    let path = route.fallback_file(gemini_dir);
    if path.is_file() {
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(blob) = parse_antigravity_blob(&raw, route.unified) {
                return Some(blob.email.trim().to_ascii_lowercase());
            }
        }
    }
    None
}

/// Builds the exact normalized JSON payload to write into Antigravity's native slot.
/// Preserves client-owned metadata from `existing_raw` (including signed-out `"token": null` slots)
/// while replacing identity & OAuth token fields cleanly so old account JWTs never leak forward.
pub fn build_switch_payload_json(
    target: &AntigravityCredentialBlob,
    existing_raw: Option<&str>,
) -> AppResult<String> {
    let target_root = serde_json::from_str::<Value>(&target.raw_payload_json)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();

    let mut root = existing_raw
        .and_then(|raw| normalize_native_secret(raw).ok())
        .and_then(|norm| serde_json::from_str::<Value>(&norm).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_else(|| target_root.clone());

    let mut token_obj = root
        .get("token")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    let target_token = target_root
        .get("token")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    if let Some(at) = target
        .access_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        token_obj.insert("access_token".to_owned(), Value::String(at.to_owned()));
    } else if let Some(at) = target_token.get("access_token") {
        token_obj.insert("access_token".to_owned(), at.clone());
    } else {
        token_obj.insert("access_token".to_owned(), Value::String(String::new()));
    }

    if let Some(rt) = target
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        token_obj.insert("refresh_token".to_owned(), Value::String(rt.to_owned()));
    } else if let Some(rt) = target_token.get("refresh_token") {
        token_obj.insert("refresh_token".to_owned(), rt.clone());
    }

    let token_type = target_token
        .get("token_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Bearer");
    token_obj.insert("token_type".to_owned(), Value::String(token_type.to_owned()));

    if let Some(expiry) = target_token.get("expiry").filter(|v| !v.is_null()) {
        token_obj.insert("expiry".to_owned(), expiry.clone());
    } else if !token_obj.contains_key("expiry") {
        let expired_ts = (Utc::now() - chrono::Duration::hours(1))
            .to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
        token_obj.insert("expiry".to_owned(), Value::String(expired_ts));
    }

    if let Some(expires_in) = target_token.get("expires_in").filter(|v| !v.is_null()) {
        token_obj.insert("expires_in".to_owned(), expires_in.clone());
    }

    if target.unified {
        token_obj.remove("scope");
    } else if let Some(scope) = target_token.get("scope").filter(|v| !v.is_null()) {
        token_obj.insert("scope".to_owned(), scope.clone());
    } else {
        token_obj.remove("scope");
    }

    root.insert("token".to_owned(), Value::Object(token_obj));
    root.entry("auth_method".to_owned())
        .or_insert_with(|| Value::String("consumer".to_owned()));
    root.insert(
        "id_token_email".to_owned(),
        Value::String(target.email.trim().to_owned()),
    );

    if let Some(idt) = target
        .id_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        root.insert("id_token".to_owned(), Value::String(idt.to_owned()));
    } else {
        // Never leave a previous account's id_token in the slot.
        root.remove("id_token");
    }

    if target.unified {
        root.insert("unified".to_owned(), Value::Bool(true));
    } else {
        root.remove("unified");
    }

    Ok(serde_json::to_string(&Value::Object(root))?)
}

fn validate_windows_credential_size(byte_len: usize) -> AppResult<()> {
    if byte_len > WINDOWS_CRED_MAX_BLOB_SIZE {
        return Err(AppError::Vault(format!(
            "Antigravity 凭据长度 ({byte_len} 字节) 超出 Windows 凭据管理器上限 ({WINDOWS_CRED_MAX_BLOB_SIZE} 字节)"
        )));
    }
    Ok(())
}

struct FileRollbackEntry {
    path: PathBuf,
    previous: Option<Vec<u8>>,
}

impl FileRollbackEntry {
    fn capture_and_set(path: PathBuf, next: Option<&[u8]>) -> AppResult<Self> {
        let previous = match fs::symlink_metadata(&path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(AppError::Vault(format!(
                        "拒绝修改符号链接文件: {}",
                        path.display()
                    )));
                }
                if meta.is_file() {
                    Some(fs::read(&path)?)
                } else {
                    return Err(AppError::Vault(format!(
                        "目标路径不是常规文件: {}",
                        path.display()
                    )));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(err.into()),
        };

        match next {
            Some(bytes) => {
                if previous.as_deref() != Some(bytes) {
                    write_private_atomic(&path, bytes)?;
                }
            }
            None => {
                if previous.is_some() {
                    fs::remove_file(&path)?;
                }
            }
        }

        Ok(Self { path, previous })
    }

    fn rollback(self) {
        match self.previous {
            Some(bytes) => {
                let _ = write_private_atomic(&self.path, &bytes);
            }
            None => {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}

/// Synchronizes Antigravity Desktop profile metadata (`app_storage.json` onboarding username)
/// after credential switch so the desktop client opens directly into the switched account.
pub fn sync_desktop_app_storage_username(profile_dir: &Path, email: &str) -> AppResult<()> {
    let trimmed_email = email.trim();
    if trimmed_email.is_empty() {
        return Ok(());
    }
    match fs::symlink_metadata(profile_dir) {
        Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => {}
        Ok(_) | Err(_) => return Ok(()),
    }

    let storage_path = profile_dir.join(APP_STORAGE_FILE);
    match fs::symlink_metadata(&storage_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Ok(());
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    }

    let current = fs::read_to_string(&storage_path)?;
    let mut root = if current.trim().is_empty() {
        serde_json::Map::new()
    } else {
        match serde_json::from_str::<Value>(&current) {
            Ok(Value::Object(map)) => map,
            _ => return Ok(()),
        }
    };

    if root
        .get(LAST_LOGIN_USERNAME_KEY)
        .and_then(Value::as_str)
        == Some(trimmed_email)
    {
        return Ok(());
    }

    root.insert(
        LAST_LOGIN_USERNAME_KEY.to_owned(),
        Value::String(trimmed_email.to_owned()),
    );
    let updated = serde_json::to_string_pretty(&Value::Object(root))?;
    write_config_atomic(&storage_path, updated.as_bytes())
}

fn remove_regular_file_if_exists(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if !meta.file_type().is_symlink() && meta.is_file() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Safe native credential swap for Antigravity Desktop (macOS & Windows):
/// 1) Resolve current route & target route (unified vs legacy strictly follows target blob);
/// 2) Snapshot previous native credential to 0600 private backup;
/// 3) Sync unified session marker, optional initialized CLI profile, and remove stale `credential-user-scope`;
/// 4) Write target credential to the native store (`gemini:antigravity-unified` / `gemini:antigravity` or file);
/// 5) Read back & verify email/refresh_token match target, rolling back all mutations on failure;
/// 6) Sync fallback mirror (if present), clean up stale opposite slot (unified <-> legacy),
///    and update desktop `app_storage.json` last login username.
pub fn safe_switch_native_credential(
    app_data_dir: &Path,
    gemini_dir: &Path,
    target: &AntigravityCredentialBlob,
) -> AppResult<Option<ConfigBackupRecord>> {
    let profile_dir = default_antigravity_desktop_profile_dir();
    safe_switch_native_credential_with_ops(
        app_data_dir,
        gemini_dir,
        profile_dir.as_deref(),
        target,
        is_file_storage_forced(),
        SystemTime::now(),
        cfg!(target_os = "windows"),
        |route| read_native_route(gemini_dir, route),
        |route, json| write_native_route(gemini_dir, route, json),
        |route, raw| restore_raw_native_route(gemini_dir, route, raw),
        |route| delete_native_route(gemini_dir, route),
    )
}

#[allow(clippy::too_many_arguments)]
fn safe_switch_native_credential_with_ops<FR, FW, FRB, FD>(
    app_data_dir: &Path,
    gemini_dir: &Path,
    desktop_profile_dir: Option<&Path>,
    target: &AntigravityCredentialBlob,
    forced_file_storage: bool,
    now: SystemTime,
    enforce_windows_blob_limit: bool,
    read_route: FR,
    write_route: FW,
    restore_route: FRB,
    delete_route: FD,
) -> AppResult<Option<ConfigBackupRecord>>
where
    FR: Fn(AntigravityRoute) -> AppResult<Option<String>>,
    FW: Fn(AntigravityRoute, &str) -> AppResult<()>,
    FRB: Fn(AntigravityRoute, &str) -> AppResult<()>,
    FD: Fn(AntigravityRoute) -> AppResult<()>,
{
    let current_route = resolve_route_at(gemini_dir, forced_file_storage, now);
    let target_route = AntigravityRoute {
        unified: target.unified,
        file_only: current_route.file_only,
    };

    // Read previous state at target slot (for client-field merge & rollback) and active slot (for backup).
    let prev_target_raw = read_route(target_route)?;
    let prev_active = if current_route == target_route {
        prev_target_raw
            .as_ref()
            .map(|raw| (current_route, raw.clone()))
    } else {
        match read_route(current_route)? {
            Some(raw) => Some((current_route, raw)),
            None => prev_target_raw
                .as_ref()
                .map(|raw| (target_route, raw.clone())),
        }
    };

    let payload_json = build_switch_payload_json(target, prev_target_raw.as_deref())?;
    if enforce_windows_blob_limit && !target_route.file_only {
        validate_windows_credential_size(payload_json.len())?;
    }

    let backup_record = if let Some((prev_route, ref prev_raw)) = prev_active {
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
        Some(ConfigBackupRecord {
            id,
            platform: "antigravity_desktop".to_owned(),
            instance_id: "default".to_owned(),
            target_path: target_label,
            backup_path: backup_path.display().to_string(),
            before_sha256: sha256_hex(prev_raw.as_bytes()),
            reason: format!("Antigravity 切号至 {}", target.email),
            restored_at: None,
            created_at: Utc::now().to_rfc3339(),
        })
    } else {
        None
    };

    let mut rollbacks: Vec<FileRollbackEntry> = Vec::new();
    let rollback_all = |entries: Vec<FileRollbackEntry>, restore_cred: bool| {
        if restore_cred {
            if let Some(ref prev_raw) = prev_target_raw {
                let _ = restore_route(target_route, prev_raw);
            }
        }
        for entry in entries.into_iter().rev() {
            entry.rollback();
        }
    };

    // 1. Update session marker (`antigravity-unified-session` or file-only equivalent)
    let marker_path = gemini_dir.join(if forced_file_storage {
        FILE_UNIFIED_MARKER
    } else {
        UNIFIED_MARKER
    });
    let marker_next = if target.unified {
        Some(b"".as_slice())
    } else {
        None
    };
    match FileRollbackEntry::capture_and_set(marker_path, marker_next) {
        Ok(entry) => rollbacks.push(entry),
        Err(err) => {
            rollback_all(rollbacks, false);
            return Err(err);
        }
    }

    // 2. Keep initialized `~/.gemini/antigravity-cli` session files synchronized
    let cli_dir = gemini_dir.join(CLI_DIR);
    if cli_dir.is_dir() {
        let cli_changes: [(PathBuf, Option<&[u8]>); 2] = if target.unified {
            [
                (
                    cli_dir.join(CLI_UNIFIED_TOKEN_FILE),
                    Some(payload_json.as_bytes()),
                ),
                (cli_dir.join(CLI_UNIFIED_SESSION_FILE), Some(b"")),
            ]
        } else {
            [
                (cli_dir.join(CLI_TOKEN_FILE), Some(payload_json.as_bytes())),
                (cli_dir.join(CLI_UNIFIED_SESSION_FILE), None),
            ]
        };
        for (path, next) in cli_changes {
            match FileRollbackEntry::capture_and_set(path, next) {
                Ok(entry) => rollbacks.push(entry),
                Err(err) => {
                    rollback_all(rollbacks, false);
                    return Err(err);
                }
            }
        }
    }

    // 3. Remove cached Desktop `credential-user-scope` so Desktop picks up the new identity cleanly
    if let Some(profile_dir) = desktop_profile_dir {
        if fs::symlink_metadata(profile_dir)
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
        {
            let scope_path = profile_dir.join(CREDENTIAL_USER_SCOPE_FILE);
            match FileRollbackEntry::capture_and_set(scope_path, None) {
                Ok(entry) => rollbacks.push(entry),
                Err(err) => {
                    rollback_all(rollbacks, false);
                    return Err(err);
                }
            }
        }
    }

    // 4. Write target credential to the native store
    if let Err(write_err) = write_route(target_route, &payload_json) {
        rollback_all(rollbacks, true);
        return Err(write_err);
    }

    // 5. Read-back verification
    let verified = read_route(target_route)
        .ok()
        .flatten()
        .and_then(|raw| parse_antigravity_blob(&raw, target_route.unified).ok())
        .is_some_and(|read_back| {
            read_back.email.eq_ignore_ascii_case(&target.email)
                && read_back.refresh_token == target.refresh_token
        });

    if !verified {
        rollback_all(rollbacks, true);
        return Err(AppError::Vault(
            "Antigravity 凭据写入回读校验未通过，已自动回滚原登录态".to_owned(),
        ));
    }

    // 6. Keep existing standalone fallback file in sync when switching via OS keyring
    if !target_route.file_only {
        let fallback = target_route.fallback_file(gemini_dir);
        if fallback.is_file() {
            let _ = write_private_atomic(&fallback, payload_json.as_bytes());
        }
    }

    // 7. Best-effort cleanup of the inactive opposite slot (unified <-> legacy) ONLY AFTER
    //    target write & read-back verification succeeded, so two accounts never coexist across
    //    `gemini:antigravity` and `gemini:antigravity-unified` or CLI token files.
    let stale_opposite_route = AntigravityRoute {
        unified: !target_route.unified,
        file_only: target_route.file_only,
    };
    let _ = delete_route(stale_opposite_route);
    remove_regular_file_if_exists(&stale_opposite_route.fallback_file(gemini_dir));
    if cli_dir.is_dir() {
        let stale_cli_token = cli_dir.join(if target.unified {
            CLI_TOKEN_FILE
        } else {
            CLI_UNIFIED_TOKEN_FILE
        });
        remove_regular_file_if_exists(&stale_cli_token);
    }

    // 8. Best-effort update of `app_storage.json` onboarding username
    if let Some(profile_dir) = desktop_profile_dir {
        let _ = sync_desktop_app_storage_username(profile_dir, &target.email);
    }

    Ok(backup_record)
}

/// Restores a previously captured Antigravity OS keyring backup snapshot (`keyring:gemini/<user>`).
pub fn restore_keyring_backup(record: &ConfigBackupRecord) -> AppResult<()> {
    let target = record
        .target_path
        .strip_prefix("keyring:")
        .ok_or_else(|| AppError::InvalidInput("无效的凭据库备份目标".to_owned()))?;
    let (service, user) = target
        .split_once('/')
        .ok_or_else(|| AppError::InvalidInput("无效的凭据库备份条目格式".to_owned()))?;
    if service != KEYRING_SERVICE || (user != LEGACY_USER && user != UNIFIED_USER) {
        return Err(AppError::InvalidInput(
            "不支持还原未知的凭据库目标条目".to_owned(),
        ));
    }
    let backup_path = Path::new(&record.backup_path);
    if !backup_path.is_file() {
        return Err(AppError::NotFound("备份文件不存在".to_owned()));
    }
    let raw = fs::read_to_string(backup_path)?;
    #[cfg(target_os = "macos")]
    {
        if raw.trim().starts_with(GO_KEYRING_B64_PREFIX) {
            write_os_keyring_secret(user, raw.trim())?;
        } else {
            let encoded = encode_for_macos_keyring(raw.trim());
            write_os_keyring_secret(user, &encoded)?;
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let normalized = normalize_native_secret(&raw)?;
        write_os_keyring_secret(user, &normalized)?;
    }

    // Keep unified session marker aligned with the restored keyring slot.
    let marker_path = default_gemini_dir().join(UNIFIED_MARKER);
    if user == UNIFIED_USER {
        let _ = write_private_atomic(&marker_path, b"");
    } else {
        remove_regular_file_if_exists(&marker_path);
    }
    Ok(())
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
    #[cfg(target_os = "macos")]
    {
        let trimmed = raw_secret.trim();
        if trimmed.starts_with(GO_KEYRING_B64_PREFIX) {
            return write_os_keyring_secret(route.keyring_user(), trimmed);
        }
        let encoded = encode_for_macos_keyring(trimmed);
        write_os_keyring_secret(route.keyring_user(), &encoded)
    }
    #[cfg(not(target_os = "macos"))]
    write_os_keyring_secret(route.keyring_user(), raw_secret)
}

fn delete_native_route(gemini_dir: &Path, route: AntigravityRoute) -> AppResult<()> {
    remove_regular_file_if_exists(&route.fallback_file(gemini_dir));
    if route.file_only {
        return Ok(());
    }
    delete_os_keyring_secret(route.keyring_user())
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
        .args([
            "find-generic-password",
            "-s",
            KEYRING_SERVICE,
            "-a",
            user,
            "-w",
        ])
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

#[cfg(target_os = "macos")]
fn delete_os_keyring_secret(user: &str) -> AppResult<()> {
    if !macos_security_item_exists(KEYRING_SERVICE, user) {
        return Ok(());
    }
    let _ = std::process::Command::new("/usr/bin/security")
        .args(["delete-generic-password", "-s", KEYRING_SERVICE, "-a", user])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    Ok(())
}

/// Reads Antigravity's Windows Credential Manager entry using exact `zalando/go-keyring`
/// conventions: TargetName = `gemini:{user}` and raw UTF-8 credential blob bytes.
/// (Rust's `keyring` crate uses `{user}.{service}` + UTF-16LE, which is incompatible with Antigravity.)
#[cfg(target_os = "windows")]
fn read_os_keyring_secret(user: &str) -> AppResult<Option<String>> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_NOT_FOUND;
    use windows::Win32::Security::Credentials::{
        CredFree, CredReadW, CREDENTIALW, CRED_TYPE_GENERIC,
    };

    let target_name = format!("{KEYRING_SERVICE}:{user}");
    let target_wide: Vec<u16> = OsStr::new(&target_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut cred_ptr: *mut CREDENTIALW = ptr::null_mut();
    // SAFETY: `target_wide` is null-terminated UTF-16; `cred_ptr` is initialized by `CredReadW`
    // and freed unconditionally via `CredFree` on success.
    unsafe {
        if let Err(err) = CredReadW(
            PCWSTR(target_wide.as_ptr()),
            CRED_TYPE_GENERIC,
            Some(0),
            &mut cred_ptr,
        ) {
            if err.code() == ERROR_NOT_FOUND.to_hresult() {
                return Ok(None);
            }
            return Err(AppError::Vault(format!(
                "读取 Windows 凭据管理器中的 Antigravity 凭据失败: {err}"
            )));
        }

        if cred_ptr.is_null() {
            return Ok(None);
        }

        let cred = &*cred_ptr;
        let secret = if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
            String::new()
        } else {
            let bytes =
                std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize);
            String::from_utf8_lossy(bytes).trim().to_owned()
        };
        CredFree(cred_ptr.cast());

        Ok((!secret.is_empty()).then_some(secret))
    }
}

/// Writes Antigravity's Windows Credential Manager entry using exact `zalando/go-keyring`
/// conventions: TargetName = `gemini:{user}`, UserName = `{user}`, raw UTF-8 bytes, `CRED_PERSIST_LOCAL_MACHINE`.
#[cfg(target_os = "windows")]
fn write_os_keyring_secret(user: &str, secret: &str) -> AppResult<()> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    use windows::core::PWSTR;
    use windows::Win32::Foundation::{ERROR_NOT_ENOUGH_MEMORY, FILETIME};
    use windows::Win32::Security::Credentials::{
        CredWriteW, CREDENTIALW, CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
    };

    let bytes = secret.as_bytes();
    validate_windows_credential_size(bytes.len())?;

    let target_name = format!("{KEYRING_SERVICE}:{user}");
    let mut target_wide: Vec<u16> = OsStr::new(&target_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut user_wide: Vec<u16> = OsStr::new(user)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let credential = CREDENTIALW {
        Flags: CRED_FLAGS(0),
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target_wide.as_mut_ptr()),
        Comment: PWSTR(ptr::null_mut()),
        LastWritten: FILETIME::default(),
        CredentialBlobSize: bytes.len() as u32,
        CredentialBlob: bytes.as_ptr().cast_mut(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        AttributeCount: 0,
        Attributes: ptr::null_mut(),
        TargetAlias: PWSTR(ptr::null_mut()),
        UserName: PWSTR(user_wide.as_mut_ptr()),
    };

    // SAFETY: All pointers in `credential` remain valid for the duration of `CredWriteW`.
    unsafe {
        CredWriteW(&credential, 0).map_err(|err| {
            if err.code() == ERROR_NOT_ENOUGH_MEMORY.to_hresult() {
                AppError::Vault(
                    "Windows 凭据管理器容量不足，请清理旧凭据后重试".to_owned(),
                )
            } else {
                AppError::Vault(format!(
                    "写入 Windows 凭据管理器 Antigravity 凭据失败: {err}"
                ))
            }
        })
    }
}

#[cfg(target_os = "windows")]
fn delete_os_keyring_secret(user: &str) -> AppResult<()> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_NOT_FOUND;
    use windows::Win32::Security::Credentials::{CredDeleteW, CRED_TYPE_GENERIC};

    let target_name = format!("{KEYRING_SERVICE}:{user}");
    let target_wide: Vec<u16> = OsStr::new(&target_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `target_wide` is null-terminated UTF-16 valid for the duration of `CredDeleteW`.
    unsafe {
        match CredDeleteW(PCWSTR(target_wide.as_ptr()), CRED_TYPE_GENERIC, Some(0)) {
            Ok(()) => Ok(()),
            Err(err) if err.code() == ERROR_NOT_FOUND.to_hresult() => Ok(()),
            Err(err) => Err(AppError::Vault(format!(
                "清理 Windows 凭据管理器中的旧 Antigravity 凭据失败: {err}"
            ))),
        }
    }
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn read_os_keyring_secret(user: &str) -> AppResult<Option<String>> {
    let output = match std::process::Command::new("secret-tool")
        .args(["lookup", "service", KEYRING_SERVICE, "username", user])
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(out) => out,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(AppError::Vault(format!(
                "调用 Linux secret-tool 读取 Antigravity 凭据失败: {err}"
            )));
        }
    };
    if output.status.success() {
        let secret = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        return Ok((!secret.is_empty()).then_some(secret));
    }
    Ok(None)
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn write_os_keyring_secret(user: &str, secret: &str) -> AppResult<()> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = Command::new("secret-tool")
        .args([
            "store",
            "--label=gemini",
            "service",
            KEYRING_SERVICE,
            "username",
            user,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            AppError::Vault(format!(
                "调用 Linux secret-tool 写入 Antigravity 凭据失败: {err}"
            ))
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(secret.as_bytes()).map_err(|err| {
            AppError::Vault(format!("向 secret-tool 传递凭据失败: {err}"))
        })?;
    }
    let output = child.wait_with_output().map_err(|err| {
        AppError::Vault(format!("等待 secret-tool 写入完成失败: {err}"))
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(AppError::Vault(format!(
            "Linux secret-tool 写入失败: {stderr}"
        )));
    }
    Ok(())
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn delete_os_keyring_secret(user: &str) -> AppResult<()> {
    let _ = std::process::Command::new("secret-tool")
        .args(["clear", "service", KEYRING_SERVICE, "username", user])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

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
    fn parse_blob_should_reject_signed_out_null_token_slot() {
        let signed_out = r#"{"token":null,"unified":true,"auth_method":"consumer","id_token_email":"old@example.test"}"#;
        assert!(parse_antigravity_blob(signed_out, true).is_err());

        let empty_token = r#"{"token":{"access_token":"","refresh_token":""},"id_token_email":"old@example.test"}"#;
        assert!(parse_antigravity_blob(empty_token, true).is_err());
    }

    #[test]
    fn resolve_route_should_respect_timeout_marker_and_forced_file_flag() {
        let dir = tempfile::tempdir().unwrap();
        let gemini = dir.path();
        fs::create_dir_all(gemini.join("cache")).unwrap();
        let timeout_path = gemini.join(KEYRING_TIMEOUT_MARKER);
        let file = fs::File::create(&timeout_path).unwrap();
        let start = file.metadata().unwrap().modified().unwrap();
        fs::write(gemini.join(UNIFIED_MARKER), "").unwrap();

        assert_eq!(
            resolve_route_at(gemini, false, start + Duration::from_secs(3599)),
            AntigravityRoute {
                unified: true,
                file_only: true
            }
        );
        assert_eq!(
            resolve_route_at(gemini, false, start + KEYRING_TIMEOUT_WINDOW),
            AntigravityRoute {
                unified: true,
                file_only: false
            }
        );
        assert_eq!(
            resolve_route_at(gemini, true, start),
            AntigravityRoute {
                unified: false,
                file_only: true
            }
        );
        fs::write(gemini.join(FILE_UNIFIED_MARKER), "").unwrap();
        assert_eq!(
            resolve_route_at(gemini, true, start),
            AntigravityRoute {
                unified: true,
                file_only: true
            }
        );
    }

    #[test]
    fn safe_switch_should_sync_unified_marker_cli_scope_and_app_storage() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("app_data");
        let gemini = dir.path().join(".gemini");
        let profile = dir.path().join("Antigravity");
        fs::create_dir_all(gemini.join(CLI_DIR)).unwrap();
        fs::create_dir_all(&profile).unwrap();

        // Simulate signed-out Desktop state with stale scope and onboarding username
        fs::write(profile.join(CREDENTIAL_USER_SCOPE_FILE), "stale-scope").unwrap();
        fs::write(
            profile.join(APP_STORAGE_FILE),
            r#"{"agy.onboarding.lastLoginUsername":"old@example.test","keepMe":true}"#,
        )
        .unwrap();

        let store: RefCell<HashMap<(&'static str, bool), String>> = RefCell::new(HashMap::new());
        store.borrow_mut().insert(
            (UNIFIED_USER, false),
            r#"{"token":null,"unified":true,"auth_method":"consumer","writer_id":"desktop-1"}"#
                .to_owned(),
        );

        let target_json = r#"{"id_token_email":"new@example.test","token":{"access_token":"new_at","refresh_token":"new_rt","expiry":"2026-12-30T00:00:00Z"},"unified":true}"#;
        let target = parse_antigravity_blob(target_json, true).unwrap();

        let backup = safe_switch_native_credential_with_ops(
            &app_data,
            &gemini,
            Some(&profile),
            &target,
            false,
            SystemTime::now(),
            true,
            |r| Ok(store.borrow().get(&(r.keyring_user(), r.file_only)).cloned()),
            |r, payload| {
                store
                    .borrow_mut()
                    .insert((r.keyring_user(), r.file_only), payload.to_owned());
                Ok(())
            },
            |r, raw| {
                store
                    .borrow_mut()
                    .insert((r.keyring_user(), r.file_only), raw.to_owned());
                Ok(())
            },
            |r| {
                store.borrow_mut().remove(&(r.keyring_user(), r.file_only));
                Ok(())
            },
        )
        .unwrap();

        assert!(backup.is_some());
        assert!(gemini.join(UNIFIED_MARKER).is_file());
        assert!(gemini.join(CLI_DIR).join(CLI_UNIFIED_TOKEN_FILE).is_file());
        assert!(gemini.join(CLI_DIR).join(CLI_UNIFIED_SESSION_FILE).is_file());
        assert!(!profile.join(CREDENTIAL_USER_SCOPE_FILE).exists());

        let saved_raw = store
            .borrow()
            .get(&(UNIFIED_USER, false))
            .cloned()
            .unwrap();
        let saved_val: Value = serde_json::from_str(&saved_raw).unwrap();
        assert_eq!(saved_val["writer_id"], "desktop-1");
        assert_eq!(saved_val["unified"], true);
        assert_eq!(saved_val["id_token_email"], "new@example.test");
        assert_eq!(saved_val["token"]["refresh_token"], "new_rt");

        let app_storage: Value =
            serde_json::from_str(&fs::read_to_string(profile.join(APP_STORAGE_FILE)).unwrap())
                .unwrap();
        assert_eq!(app_storage[LAST_LOGIN_USERNAME_KEY], "new@example.test");
        assert_eq!(app_storage["keepMe"], true);
    }

    #[test]
    fn safe_switch_should_rollback_marker_cli_scope_and_credential_on_write_failure() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("app_data");
        let gemini = dir.path().join(".gemini");
        let profile = dir.path().join("Antigravity");
        fs::create_dir_all(gemini.join(CLI_DIR)).unwrap();
        fs::create_dir_all(&profile).unwrap();

        fs::write(profile.join(CREDENTIAL_USER_SCOPE_FILE), "orig-scope").unwrap();
        let prev_slot = r#"{"token":{"access_token":"old_at","refresh_token":"old_rt"},"id_token_email":"old@example.test","unified":true}"#;
        let store: RefCell<HashMap<(&'static str, bool), String>> = RefCell::new(HashMap::new());
        store
            .borrow_mut()
            .insert((UNIFIED_USER, false), prev_slot.to_owned());

        let target_json = r#"{"id_token_email":"new@example.test","token":{"access_token":"new_at","refresh_token":"new_rt"},"unified":true}"#;
        let target = parse_antigravity_blob(target_json, true).unwrap();

        let err = safe_switch_native_credential_with_ops(
            &app_data,
            &gemini,
            Some(&profile),
            &target,
            false,
            SystemTime::now(),
            true,
            |r| Ok(store.borrow().get(&(r.keyring_user(), r.file_only)).cloned()),
            |_, _| Err(AppError::Vault("simulated keyring denial".to_owned())),
            |r, raw| {
                store
                    .borrow_mut()
                    .insert((r.keyring_user(), r.file_only), raw.to_owned());
                Ok(())
            },
            |_| panic!("must not delete opposite slot on write failure"),
        )
        .unwrap_err();

        assert!(err.to_string().contains("simulated keyring denial"));
        assert!(!gemini.join(UNIFIED_MARKER).exists());
        assert!(!gemini.join(CLI_DIR).join(CLI_UNIFIED_TOKEN_FILE).exists());
        assert_eq!(
            fs::read_to_string(profile.join(CREDENTIAL_USER_SCOPE_FILE)).unwrap(),
            "orig-scope"
        );
        assert_eq!(
            store.borrow().get(&(UNIFIED_USER, false)).map(String::as_str),
            Some(prev_slot)
        );
    }

    #[test]
    fn safe_switch_should_reject_oversized_windows_credential_before_mutating() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("app_data");
        let gemini = dir.path().join(".gemini");
        let profile = dir.path().join("Antigravity");
        fs::create_dir_all(&gemini).unwrap();
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join(CREDENTIAL_USER_SCOPE_FILE), "keep-me").unwrap();

        let oversized_idt = "x".repeat(2600);
        let target_json = format!(
            r#"{{"id_token_email":"big@example.test","id_token":"{oversized_idt}","token":{{"access_token":"at","refresh_token":"rt"}},"unified":true}}"#
        );
        let target = parse_antigravity_blob(&target_json, true).unwrap();

        let err = safe_switch_native_credential_with_ops(
            &app_data,
            &gemini,
            Some(&profile),
            &target,
            false,
            SystemTime::now(),
            true,
            |_| Ok(None),
            |_, _| panic!("must not write oversized blob"),
            |_, _| Ok(()),
            |_| panic!("must not delete opposite slot when oversized"),
        )
        .unwrap_err();

        assert!(err.to_string().contains("2560"));
        assert!(!gemini.join(UNIFIED_MARKER).exists());
        assert!(profile.join(CREDENTIAL_USER_SCOPE_FILE).exists());
    }

    #[test]
    fn token_expiry_check_should_detect_expired_expiring_and_fresh_tokens() {
        let now = DateTime::parse_from_rfc3339("2026-12-29T08:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        let make_blob = |expiry: Option<&str>, at: &str| {
            let exp_part = expiry
                .map(|e| format!(r#","expiry":"{e}""#))
                .unwrap_or_default();
            let raw = format!(
                r#"{{"id_token_email":"dev@example.test","token":{{"access_token":"{at}","refresh_token":"rt_1"{exp_part}}}}}"#
            );
            parse_antigravity_blob(&raw, false).unwrap()
        };

        // Already expired
        let expired = make_blob(Some("2026-12-29T07:58:00Z"), "at_1");
        assert!(is_antigravity_token_expiring_soon_at(&expired, 300, now));

        // Expiring within 5-minute lead window
        let soon = make_blob(Some("2026-12-29T08:04:00Z"), "at_1");
        assert!(is_antigravity_token_expiring_soon_at(&soon, 300, now));

        // Fresh beyond lead window
        let fresh = make_blob(Some("2026-12-29T08:30:00Z"), "at_1");
        assert!(!is_antigravity_token_expiring_soon_at(&fresh, 300, now));

        // Missing expiry field
        let no_expiry = make_blob(None, "at_1");
        assert!(is_antigravity_token_expiring_soon_at(&no_expiry, 300, now));

        // Missing access_token (only refresh_token)
        let no_access = make_blob(Some("2026-12-29T08:30:00Z"), "");
        assert!(is_antigravity_token_expiring_soon_at(&no_access, 300, now));
        assert!(has_antigravity_refresh_token(&no_access));
    }

    #[test]
    fn safe_switch_should_clean_up_stale_opposite_slot_after_verified_switch() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("app_data");
        let gemini = dir.path().join(".gemini");
        let profile = dir.path().join("Antigravity");
        fs::create_dir_all(gemini.join(CLI_DIR)).unwrap();
        fs::create_dir_all(&profile).unwrap();

        // Start in unified mode with stale unified artifacts
        fs::write(gemini.join(UNIFIED_MARKER), "").unwrap();
        fs::write(gemini.join(FALLBACK_UNIFIED_FILE), "stale-unified-fallback").unwrap();
        fs::write(
            gemini.join(CLI_DIR).join(CLI_UNIFIED_TOKEN_FILE),
            "stale-unified-cli",
        )
        .unwrap();
        fs::write(gemini.join(CLI_DIR).join(CLI_UNIFIED_SESSION_FILE), "").unwrap();

        let store: RefCell<HashMap<(&'static str, bool), String>> = RefCell::new(HashMap::new());
        store.borrow_mut().insert(
            (UNIFIED_USER, false),
            r#"{"token":{"access_token":"u_at","refresh_token":"u_rt"},"id_token_email":"uni@example.test","unified":true}"#
                .to_owned(),
        );

        let legacy_target = parse_antigravity_blob(
            r#"{"id_token_email":"legacy@example.test","token":{"access_token":"l_at","refresh_token":"l_rt","expiry":"2026-12-30T00:00:00Z"}}"#,
            false,
        )
        .unwrap();
        assert!(!legacy_target.unified);

        safe_switch_native_credential_with_ops(
            &app_data,
            &gemini,
            Some(&profile),
            &legacy_target,
            false,
            SystemTime::now(),
            true,
            |r| Ok(store.borrow().get(&(r.keyring_user(), r.file_only)).cloned()),
            |r, payload| {
                store
                    .borrow_mut()
                    .insert((r.keyring_user(), r.file_only), payload.to_owned());
                Ok(())
            },
            |r, raw| {
                store
                    .borrow_mut()
                    .insert((r.keyring_user(), r.file_only), raw.to_owned());
                Ok(())
            },
            |r| {
                store.borrow_mut().remove(&(r.keyring_user(), r.file_only));
                Ok(())
            },
        )
        .unwrap();

        // Target legacy slot populated; stale unified slot & files cleaned up
        assert!(store.borrow().contains_key(&(LEGACY_USER, false)));
        assert!(!store.borrow().contains_key(&(UNIFIED_USER, false)));
        assert!(!gemini.join(UNIFIED_MARKER).exists());
        assert!(!gemini.join(FALLBACK_UNIFIED_FILE).exists());
        assert!(!gemini.join(CLI_DIR).join(CLI_UNIFIED_TOKEN_FILE).exists());
        assert!(!gemini.join(CLI_DIR).join(CLI_UNIFIED_SESSION_FILE).exists());
        assert!(gemini.join(CLI_DIR).join(CLI_TOKEN_FILE).is_file());
    }
}
