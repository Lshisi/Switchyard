use std::fs;
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::Utc;
use serde::{Deserialize, Serialize};
#[cfg(any(target_os = "macos", target_os = "windows"))]
use sha2::{Digest, Sha256};

use crate::core::atomic_config::write_private_atomic;
use crate::error::{AppError, AppResult};

pub const CODEX_VAULT_CREDENTIAL_KIND: &str = "codex_oauth_credential";
#[cfg(any(target_os = "macos", target_os = "windows"))]
const CODEX_KEYCHAIN_SERVICE: &str = "Codex Auth";

/// Native `~/.codex/auth.json` schema compatible with official Codex CLI & Desktop.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexAuthFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_mode: Option<String>,
    #[serde(rename = "OPENAI_API_KEY", default)]
    pub openai_api_key: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<CodexAuthTokens>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_refresh: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexAuthTokens {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

/// Encrypted credential payload stored exclusively inside Switchyard's AES-256-GCM LocalVault.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexCredentialBlob {
    pub email: String,
    pub id_token: Option<String>,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub account_id: Option<String>,
    pub plan_type: Option<String>,
    pub last_refresh: Option<String>,
}

/// Non-sensitive identity claims parsed locally from a Codex JWT (`id_token` / `access_token`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexJwtClaims {
    pub email: Option<String>,
    pub subject: Option<String>,
    pub chatgpt_account_id: Option<String>,
    pub chatgpt_plan_type: Option<String>,
    pub exp: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexActiveMode {
    Official {
        email: Option<String>,
        canonical_identity: Option<String>,
    },
    Provider {
        provider_slug: String,
    },
    Unconfigured,
}

pub fn default_codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".codex")
        })
}

/// Parses claims from the payload segment of a JWT without logging raw token bytes.
pub fn parse_jwt_claims(token: &str) -> Option<CodexJwtClaims> {
    let payload_b64 = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .or_else(|_| {
            // Handle occasional padded base64url payloads
            let trimmed = payload_b64.trim_end_matches('=');
            URL_SAFE_NO_PAD.decode(trimmed)
        })
        .ok()?;
    let val: serde_json::Value = serde_json::from_slice(&bytes).ok()?;

    let auth_claim = val.get("https://api.openai.com/auth");
    let profile_claim = val.get("https://api.openai.com/profile");

    let email = val
        .get("email")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            profile_claim
                .and_then(|p| p.get("email"))
                .and_then(serde_json::Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let subject = val
        .get("sub")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let chatgpt_account_id = auth_claim
        .and_then(|a| a.get("chatgpt_account_id"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let chatgpt_plan_type = auth_claim
        .and_then(|a| a.get("chatgpt_plan_type"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let exp = val.get("exp").and_then(serde_json::Value::as_i64);

    Some(CodexJwtClaims {
        email,
        subject,
        chatgpt_account_id,
        chatgpt_plan_type,
        exp,
    })
}

pub fn is_token_expiring_soon(access_token: &str, lead_seconds: i64) -> bool {
    let Some(claims) = parse_jwt_claims(access_token) else {
        return false;
    };
    let Some(exp) = claims.exp else {
        return false;
    };
    Utc::now().timestamp() + lead_seconds >= exp
}

pub fn extract_credential_blob(auth: &CodexAuthFile) -> AppResult<CodexCredentialBlob> {
    let tokens = auth
        .tokens
        .as_ref()
        .ok_or_else(|| AppError::InvalidInput("当前 auth.json 不包含官方 OAuth 登录凭据".to_owned()))?;

    let id_claims = tokens
        .id_token
        .as_deref()
        .and_then(parse_jwt_claims)
        .unwrap_or_default();
    let access_claims = parse_jwt_claims(&tokens.access_token).unwrap_or_default();

    let email = id_claims
        .email
        .or(access_claims.email)
        .ok_or_else(|| AppError::InvalidInput("无法从 Codex 登录凭据解析账号邮箱".to_owned()))?;

    let account_id = tokens
        .account_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or(access_claims.chatgpt_account_id)
        .or(id_claims.chatgpt_account_id);

    let plan_type = access_claims
        .chatgpt_plan_type
        .or(id_claims.chatgpt_plan_type);

    let last_refresh = auth.last_refresh.as_ref().and_then(|v| match v {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    });

    Ok(CodexCredentialBlob {
        email,
        id_token: tokens.id_token.clone(),
        access_token: tokens.access_token.clone(),
        refresh_token: tokens.refresh_token.clone().filter(|s| !s.trim().is_empty()),
        account_id,
        plan_type,
        last_refresh,
    })
}

pub fn read_codex_auth_at(codex_home: &Path) -> AppResult<Option<CodexAuthFile>> {
    let auth_path = codex_home.join("auth.json");
    if auth_path.is_file() {
        let content = fs::read_to_string(&auth_path)?;
        let parsed: CodexAuthFile = serde_json::from_str(&content)?;
        return Ok(Some(parsed));
    }

    #[cfg(target_os = "macos")]
    if let Some(raw) = read_macos_codex_keychain_auth(codex_home) {
        if let Ok(parsed) = serde_json::from_str::<CodexAuthFile>(&raw) {
            return Ok(Some(parsed));
        }
    }

    #[cfg(target_os = "windows")]
    if let Some(raw) = read_windows_codex_keyring_auth(codex_home) {
        if let Ok(parsed) = serde_json::from_str::<CodexAuthFile>(&raw) {
            return Ok(Some(parsed));
        }
    }

    Ok(None)
}

/// Atomically writes a ChatGPT OAuth credential blob into `~/.codex/auth.json` (0600 on Unix),
/// and updates Codex OS keyring (`Codex Auth`) if configured & present on macOS or Windows.
pub fn write_codex_auth_at(codex_home: &Path, blob: &CodexCredentialBlob) -> AppResult<()> {
    let auth_file = CodexAuthFile {
        auth_mode: Some("chatgpt".to_owned()),
        openai_api_key: Some(serde_json::Value::Null),
        tokens: Some(CodexAuthTokens {
            id_token: blob.id_token.clone(),
            access_token: blob.access_token.clone(),
            refresh_token: blob.refresh_token.clone(),
            account_id: blob.account_id.clone(),
        }),
        last_refresh: Some(serde_json::Value::String(Utc::now().to_rfc3339())),
    };

    let bytes = serde_json::to_vec_pretty(&auth_file)?;
    write_private_atomic(&codex_home.join("auth.json"), &bytes)?;

    #[cfg(target_os = "macos")]
    {
        if let Ok(compact) = serde_json::to_string(&auth_file) {
            let _ = sync_macos_codex_keychain_if_present(codex_home, &compact);
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(compact) = serde_json::to_string(&auth_file) {
            let _ = sync_windows_codex_keyring_if_present(codex_home, &compact);
        }
    }

    Ok(())
}

/// Inspects `config.toml` and `auth.json` at `codex_home` to determine the current active mode.
pub fn detect_codex_active_mode(codex_home: &Path) -> CodexActiveMode {
    let config_path = codex_home.join("config.toml");
    if let Ok(raw) = fs::read_to_string(&config_path) {
        if let Ok(doc) = raw.parse::<toml_edit::DocumentMut>() {
            if let Some(provider) = doc
                .get("model_provider")
                .and_then(toml_edit::Item::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("openai"))
            {
                return CodexActiveMode::Provider {
                    provider_slug: provider.to_owned(),
                };
            }
        }
    }

    if let Ok(Some(auth)) = read_codex_auth_at(codex_home) {
        if let Ok(blob) = extract_credential_blob(&auth) {
            let canonical = blob.email.trim().to_ascii_lowercase();
            return CodexActiveMode::Official {
                email: Some(blob.email),
                canonical_identity: Some(canonical),
            };
        }
    }

    CodexActiveMode::Unconfigured
}

/// Computes Codex CLI's OS keyring account identifier: `cli|<first 16 hex of SHA-256(canonical CODEX_HOME)>`.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn codex_keychain_account_key(codex_home: &Path) -> String {
    let canonical = fs::canonicalize(codex_home).unwrap_or_else(|_| codex_home.to_path_buf());
    let digest = Sha256::digest(canonical.to_string_lossy().as_bytes());
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    format!("cli|{hex}")
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn codex_credentials_store_mode(codex_home: &Path) -> String {
    let config_path = codex_home.join("config.toml");
    fs::read_to_string(&config_path)
        .ok()
        .and_then(|raw| raw.parse::<toml_edit::DocumentMut>().ok())
        .and_then(|doc| {
            doc.get("cli_auth_credentials_store")
                .and_then(toml_edit::Item::as_str)
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "file".to_owned())
}

#[cfg(target_os = "windows")]
fn read_windows_codex_keyring_auth(codex_home: &Path) -> Option<String> {
    let store_mode = codex_credentials_store_mode(codex_home);
    if store_mode != "keyring" && store_mode != "auto" {
        return None;
    }
    let account_key = codex_keychain_account_key(codex_home);
    let entry = keyring::Entry::new(CODEX_KEYCHAIN_SERVICE, &account_key).ok()?;
    let text = entry.get_password().ok()?.trim().to_owned();
    (!text.is_empty()).then_some(text)
}

#[cfg(target_os = "windows")]
fn sync_windows_codex_keyring_if_present(codex_home: &Path, json_line: &str) -> Result<(), ()> {
    // Only touch Windows Credential Manager when Codex is explicitly configured for keyring storage
    // and already has an existing entry (official Rust Codex CLI uses `keyring` crate directly).
    let store_mode = codex_credentials_store_mode(codex_home);
    if store_mode != "keyring" && store_mode != "auto" {
        return Ok(());
    }
    let account_key = codex_keychain_account_key(codex_home);
    let entry = keyring::Entry::new(CODEX_KEYCHAIN_SERVICE, &account_key).map_err(|_| ())?;
    if entry.get_password().is_err() {
        return Ok(());
    }
    let _ = entry.set_password(json_line);
    Ok(())
}

#[cfg(target_os = "macos")]
fn macos_codex_keychain_exists(account_key: &str) -> bool {
    std::process::Command::new("/usr/bin/security")
        .args([
            "find-generic-password",
            "-s",
            CODEX_KEYCHAIN_SERVICE,
            "-a",
            account_key,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(target_os = "macos")]
fn read_macos_codex_keychain_auth(codex_home: &Path) -> Option<String> {
    let store_mode = codex_credentials_store_mode(codex_home);
    if store_mode != "keyring" && store_mode != "auto" {
        return None;
    }

    let account_key = codex_keychain_account_key(codex_home);
    if !macos_codex_keychain_exists(&account_key) {
        return None;
    }
    let output = std::process::Command::new("/usr/bin/security")
        .args([
            "find-generic-password",
            "-s",
            CODEX_KEYCHAIN_SERVICE,
            "-a",
            &account_key,
            "-w",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

#[cfg(target_os = "macos")]
fn sync_macos_codex_keychain_if_present(codex_home: &Path, json_line: &str) -> Result<(), ()> {
    // Only touch macOS Keychain when the user explicitly configured Codex keyring storage.
    let store_mode = codex_credentials_store_mode(codex_home);
    if store_mode != "keyring" && store_mode != "auto" {
        return Ok(());
    }
    let account_key = codex_keychain_account_key(codex_home);
    if !macos_codex_keychain_exists(&account_key) {
        return Ok(());
    }
    use std::io::Write;
    use std::process::{Command, Stdio};
    let escaped = json_line.replace('\\', "\\\\").replace('"', "\\\"");
    let mut child = Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| ())?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = writeln!(
            stdin,
            "add-generic-password -U -s \"{CODEX_KEYCHAIN_SERVICE}\" -a \"{account_key}\" -w \"{escaped}\""
        );
    }
    let _ = child.wait();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_jwt(payload: &serde_json::Value) -> String {
        let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","typ":"JWT"}"#);
        let body = URL_SAFE_NO_PAD.encode(payload.to_string());
        format!("{header}.{body}.signature")
    }

    #[test]
    fn parse_jwt_claims_should_extract_email_account_and_plan() {
        let jwt = fake_jwt(&serde_json::json!({
            "email": "dev@example.test",
            "sub": "auth0|12345",
            "exp": 1_900_000_000_i64,
            "https://api.openai.com/auth": {
                "chatgpt_account_id": "acct_abc123",
                "chatgpt_plan_type": "team"
            }
        }));
        let claims = parse_jwt_claims(&jwt).unwrap();
        assert_eq!(claims.email.as_deref(), Some("dev@example.test"));
        assert_eq!(claims.chatgpt_account_id.as_deref(), Some("acct_abc123"));
        assert_eq!(claims.chatgpt_plan_type.as_deref(), Some("team"));
        assert_eq!(claims.exp, Some(1_900_000_000));
    }

    #[test]
    fn write_and_detect_active_mode_should_distinguish_official_and_provider() {
        let dir = tempfile::tempdir().unwrap();
        let jwt = fake_jwt(&serde_json::json!({
            "email": "coder@example.test",
            "https://api.openai.com/auth": {
                "chatgpt_account_id": "acct_01",
                "chatgpt_plan_type": "plus"
            }
        }));
        let blob = CodexCredentialBlob {
            email: "coder@example.test".to_owned(),
            id_token: Some(jwt.clone()),
            access_token: jwt,
            refresh_token: Some("rt_test_123".to_owned()),
            account_id: Some("acct_01".to_owned()),
            plan_type: Some("plus".to_owned()),
            last_refresh: None,
        };
        write_codex_auth_at(dir.path(), &blob).unwrap();

        assert_eq!(
            detect_codex_active_mode(dir.path()),
            CodexActiveMode::Official {
                email: Some("coder@example.test".to_owned()),
                canonical_identity: Some("coder@example.test".to_owned()),
            }
        );

        fs::write(
            dir.path().join("config.toml"),
            "model_provider = \"my_relay\"\n",
        )
        .unwrap();
        assert_eq!(
            detect_codex_active_mode(dir.path()),
            CodexActiveMode::Provider {
                provider_slug: "my_relay".to_owned(),
            }
        );
    }
}
