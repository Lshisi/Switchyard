use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::process::Command;
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::adapters::antigravity::credential::AntigravityCredentialBlob;
use crate::core::atomic_config::{sha256_hex, write_private_atomic};
use crate::error::{AppError, AppResult};
use crate::models::QuotaGroupSummary;

const CLI_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const CLI_TOKEN_FILE: &str = "antigravity-oauth-token";
pub(crate) const CLI_UNIFIED_TOKEN_FILE: &str = "antigravity-oauth-token-unified";
pub(crate) const CLI_UNIFIED_SESSION_FILE: &str = "antigravity-oauth-token-unified-session";
pub(crate) const INSTALLATION_ID_FILE: &str = "installation_id";

/// Allows up to 3 isolated `agy usage --json` subprocesses concurrently without saturating the machine.
static CLI_SLOTS: Semaphore = Semaphore::const_new(3);

#[derive(Debug, Clone)]
pub struct AntigravityQuotaOutcome {
    pub groups: Vec<QuotaGroupSummary>,
    pub subscription_tier: Option<String>,
    pub token_refreshed: bool,
}

#[derive(Debug, Deserialize)]
struct AgyCliOutput {
    #[serde(default)]
    status: String,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    command: Option<AgyCliCommand>,
}

#[derive(Debug, Deserialize)]
struct AgyCliCommand {
    #[serde(default)]
    name: String,
    #[serde(default)]
    data: Option<AgyUsageData>,
}

#[derive(Debug, Deserialize)]
struct AgyUsageData {
    #[serde(default)]
    groups: Vec<AgyUsageGroup>,
}

#[derive(Debug, Deserialize)]
struct AgyUsageGroup {
    #[serde(default)]
    name: String,
    #[serde(default)]
    buckets: Vec<AgyUsageBucket>,
}

#[derive(Debug, Deserialize)]
struct AgyUsageBucket {
    #[serde(default)]
    id: String,
    #[serde(default)]
    window: Option<String>,
    #[serde(default)]
    remaining_fraction: Option<f64>,
    #[serde(default)]
    reset_time: Option<String>,
    #[serde(default)]
    disabled: bool,
}

/// Locates the official `agy` CLI binary installed on macOS / Windows / Linux.
pub fn find_agy_cli() -> Option<PathBuf> {
    let home = dirs::home_dir();
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Some(ref h) = home {
        #[cfg(target_os = "windows")]
        {
            if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
                candidates.push(PathBuf::from(&local_app).join("agy").join("bin").join("agy.exe"));
                candidates.push(
                    PathBuf::from(&local_app)
                        .join("Programs")
                        .join("antigravity")
                        .join("agy.exe"),
                );
                candidates.push(PathBuf::from(&local_app).join("antigravity").join("agy.exe"));
            }
            if let Some(local_data) = dirs::data_local_dir() {
                candidates.push(local_data.join("agy").join("bin").join("agy.exe"));
            }
            candidates.push(h.join(".gemini").join("bin").join("agy.exe"));
            candidates.push(h.join(".local").join("bin").join("agy.exe"));
        }
        #[cfg(not(target_os = "windows"))]
        {
            candidates.push(h.join(".gemini").join("bin").join("agy"));
            candidates.push(h.join(".local").join("bin").join("agy"));
            candidates.push(h.join(".antigravity").join("bin").join("agy"));
        }
    }

    #[cfg(target_os = "macos")]
    {
        candidates.push(PathBuf::from("/opt/homebrew/bin/agy"));
        candidates.push(PathBuf::from("/usr/local/bin/agy"));
    }

    for p in candidates {
        if p.is_file() {
            return Some(p);
        }
    }

    // Fallback to PATH lookup
    if let Ok(path_env) = std::env::var("PATH") {
        let bin_name = if cfg!(target_os = "windows") { "agy.exe" } else { "agy" };
        for dir in std::env::split_paths(&path_env) {
            let p = dir.join(bin_name);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    None
}

/// Queries Antigravity 5h & weekly grouped quotas safely via the official `agy usage --json` CLI
/// inside an isolated private temporary `HOME` (never modifying the live desktop session and
/// fully compliant with Google ToS §6 — never calls Google OAuth APIs directly outside `agy`).
pub async fn fetch_antigravity_quota_via_cli(
    app_data_dir: &Path,
    blob: &mut AntigravityCredentialBlob,
) -> AppResult<AntigravityQuotaOutcome> {
    fetch_antigravity_quota_via_cli_with_refresh(app_data_dir, blob, false).await
}

/// Same as `fetch_antigravity_quota_via_cli`, with an option (`force_token_refresh`) to mark
/// the isolated token's expiry in the past so `agy` proactively mints a fresh access token
/// before switching Antigravity Desktop accounts.
pub async fn fetch_antigravity_quota_via_cli_with_refresh(
    app_data_dir: &Path,
    blob: &mut AntigravityCredentialBlob,
    force_token_refresh: bool,
) -> AppResult<AntigravityQuotaOutcome> {
    let binary = find_agy_cli().ok_or_else(|| {
        AppError::InvalidInput(
            "未检测到官方 agy CLI（建议先安装或执行 Antigravity CLI 初始化后再刷新额度）"
                .to_owned(),
        )
    })?;

    if blob
        .refresh_token
        .as_deref()
        .map(str::trim)
        .map_or(true, str::is_empty)
        && blob
            .access_token
            .as_deref()
            .map(str::trim)
            .map_or(true, str::is_empty)
    {
        return Err(AppError::InvalidInput(
            "该账号缺少登录凭据，请先在 Antigravity 桌面端登录后点击「导入本机」".to_owned(),
        ));
    }

    let _permit = CLI_SLOTS
        .acquire()
        .await
        .map_err(|_| AppError::InvalidInput("并发额度查询调度器已关闭".to_owned()))?;

    // Try the blob's recorded unified mode first; if a backup-imported token has no access_token
    // and fails auth, retry once with the alternate storage mode (legacy vs unified).
    let first_unified = blob.unified;
    match run_isolated_agy_usage(
        &binary,
        app_data_dir,
        blob,
        first_unified,
        force_token_refresh,
    )
    .await
    {
        Ok(outcome) => Ok(outcome),
        Err(first_err) => {
            let had_no_access = blob
                .access_token
                .as_deref()
                .map(str::trim)
                .map_or(true, str::is_empty);
            if had_no_access {
                if let Ok(outcome) = run_isolated_agy_usage(
                    &binary,
                    app_data_dir,
                    blob,
                    !first_unified,
                    force_token_refresh,
                )
                .await
                {
                    blob.unified = !first_unified;
                    return Ok(outcome);
                }
            }
            Err(first_err)
        }
    }
}

/// Returns `true` when an `agy` CLI error indicates revoked/invalid OAuth credentials
/// requiring user re-authentication (as opposed to transient network or missing-CLI errors).
pub fn is_antigravity_reauth_error(err: &AppError) -> bool {
    let msg = err.to_string();
    msg.contains("登录态已失效") || msg.contains("验证该账号身份")
}

async fn run_isolated_agy_usage(
    binary: &Path,
    app_data_dir: &Path,
    blob: &mut AntigravityCredentialBlob,
    use_unified: bool,
    force_token_refresh: bool,
) -> AppResult<AntigravityQuotaOutcome> {
    let tmp_dir = create_private_temp_home()?;
    let home = tmp_dir.path();
    let profile_dir = home.join(".gemini").join("antigravity-cli");
    fs::create_dir_all(&profile_dir)?;

    // Maintain a stable per-account installation_id so official CLI telemetry stays consistent.
    let install_id = get_or_create_installation_id(app_data_dir, &blob.email)?;
    write_private_atomic(&profile_dir.join(INSTALLATION_ID_FILE), install_id.as_bytes())?;

    let token_filename = if use_unified {
        CLI_UNIFIED_TOKEN_FILE
    } else {
        CLI_TOKEN_FILE
    };
    let payload_str = build_cli_token_payload(blob, use_unified, force_token_refresh)?;
    write_private_atomic(&profile_dir.join(token_filename), payload_str.as_bytes())?;
    if use_unified {
        write_private_atomic(&profile_dir.join(CLI_UNIFIED_SESSION_FILE), b"")?;
    }

    let mut cmd = Command::new(binary);
    cmd.args(["usage", "--json"])
        .current_dir(home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("TMPDIR", home)
        .env("TMP", home)
        .env("TEMP", home)
        .env("GEMINI_HOME", home.join(".gemini"))
        .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1")
        .env("AGY_CLI_NONINTERACTIVE_HEADLESS", "1")
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .env_remove("GEMINI_API_KEY")
        .env_remove("GOOGLE_API_KEY")
        .env_remove("GOOGLE_APPLICATION_CREDENTIALS")
        .env_remove("AGY_ADC_AUTH")
        .env_remove("GOOGLE_GEMINI_BASE_URL")
        .env_remove("CLOUD_CODE_URL")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = tokio::time::timeout(CLI_TIMEOUT, cmd.output())
        .await
        .map_err(|_| AppError::InvalidInput("官方 agy 查询额度超时，请检查网络连接".to_owned()))?
        .map_err(|e| AppError::InvalidInput(format!("启动官方 agy CLI 失败: {e}")))?;

    let groups = parse_agy_usage_cli_json(&output.stdout, &output.stderr, output.status.success())?;

    // If official `agy` refreshed the token inside the isolated profile, adopt it back into Switchyard's vault.
    let token_refreshed = adopt_renewed_cli_token(&profile_dir.join(token_filename), blob);

    Ok(AntigravityQuotaOutcome {
        groups,
        subscription_tier: None,
        token_refreshed,
    })
}

pub(crate) fn create_private_temp_home() -> AppResult<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("switchyard-agy-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir().map_err(Into::into)
}

pub(crate) fn get_or_create_installation_id(app_data_dir: &Path, email: &str) -> AppResult<String> {
    let dir = app_data_dir.join("agy_installations");
    fs::create_dir_all(&dir)?;
    let key = sha256_hex(email.trim().to_ascii_lowercase().as_bytes());
    let path = dir.join(key);
    if path.is_file() {
        if let Ok(existing) = fs::read_to_string(&path) {
            let trimmed = existing.trim();
            if Uuid::parse_str(trimmed).is_ok() {
                return Ok(trimmed.to_owned());
            }
        }
    }
    let id = Uuid::new_v4().to_string();
    write_private_atomic(&path, id.as_bytes())?;
    Ok(id)
}

pub(crate) fn build_cli_token_payload(
    blob: &AntigravityCredentialBlob,
    use_unified: bool,
    force_token_refresh: bool,
) -> AppResult<String> {
    // Preserve native payload fields when available (especially expiry/id_token/scope),
    // ensuring `auth_method`, `id_token_email`, and `token.expiry` are present for `agy`.
    let mut root = serde_json::from_str::<Value>(&blob.raw_payload_json)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();

    let mut token_obj = root
        .get("token")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    if let Some(ref at) = blob.access_token {
        if !at.trim().is_empty() {
            token_obj.insert("access_token".to_owned(), Value::String(at.clone()));
        }
    }
    token_obj
        .entry("access_token".to_owned())
        .or_insert_with(|| Value::String(String::new()));
    token_obj
        .entry("token_type".to_owned())
        .or_insert_with(|| Value::String("Bearer".to_owned()));
    if let Some(ref rt) = blob.refresh_token {
        if !rt.trim().is_empty() {
            token_obj.insert("refresh_token".to_owned(), Value::String(rt.clone()));
        }
    }
    // If expiry is missing (e.g. from backup import) or refresh is forced before switching,
    // set a past RFC3339 timestamp so `agy` proactively mints a fresh 1h access_token.
    let has_expiry = token_obj
        .get("expiry")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if force_token_refresh || !has_expiry {
        let expired_ts = (Utc::now() - chrono::Duration::hours(1))
            .to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
        token_obj.insert("expiry".to_owned(), Value::String(expired_ts));
    }

    root.insert("token".to_owned(), Value::Object(token_obj));
    root.entry("auth_method".to_owned())
        .or_insert_with(|| Value::String("consumer".to_owned()));
    root.insert(
        "id_token_email".to_owned(),
        Value::String(blob.email.trim().to_owned()),
    );
    if let Some(ref idt) = blob.id_token {
        if !idt.trim().is_empty() {
            root.insert("id_token".to_owned(), Value::String(idt.clone()));
        }
    }
    if use_unified {
        root.insert("unified".to_owned(), json!(true));
    } else {
        root.remove("unified");
    }

    Ok(serde_json::to_string(&Value::Object(root))?)
}

pub(crate) fn adopt_renewed_cli_token(token_file: &Path, blob: &mut AntigravityCredentialBlob) -> bool {
    let Ok(raw) = fs::read_to_string(token_file) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    let new_at = val
        .pointer("/token/access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let new_rt = val
        .pointer("/token/refresh_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let new_idt = val
        .get("id_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let changed = (new_at.is_some() && new_at != blob.access_token)
        || (new_rt.is_some() && new_rt != blob.refresh_token)
        || (new_idt.is_some() && new_idt != blob.id_token);

    if !changed {
        return false;
    }
    if let Some(at) = new_at {
        blob.access_token = Some(at);
    }
    if let Some(rt) = new_rt {
        blob.refresh_token = Some(rt);
    }
    if let Some(idt) = new_idt {
        blob.id_token = Some(idt);
    }
    let mut patched = val;
    if let Some(obj) = patched.as_object_mut() {
        let has_email = obj
            .get("id_token_email")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if !has_email && !blob.email.trim().is_empty() {
            obj.insert(
                "id_token_email".to_owned(),
                Value::String(blob.email.trim().to_owned()),
            );
        }
    }
    blob.raw_payload_json =
        serde_json::to_string(&patched).unwrap_or_else(|_| raw.trim().to_owned());
    blob.saved_at = Utc::now().to_rfc3339();
    true
}

fn short_group_label(raw_name: &str) -> String {
    let trimmed = raw_name.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("claude") && lower.contains("gpt") {
        "Claude / GPT".to_owned()
    } else if lower == "gemini models" {
        "Gemini".to_owned()
    } else if trimmed.is_empty() {
        "默认组".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn bucket_period_label(bucket_id: &str, raw_window: Option<&str>) -> Option<&'static str> {
    let w = raw_window.unwrap_or("").trim().to_ascii_lowercase();
    let id = bucket_id.trim().to_ascii_lowercase();
    if w == "5h" || id.ends_with("5h") || id.contains("-5h") || id.contains("_5h") {
        Some("5h")
    } else if w == "weekly" || id.ends_with("weekly") || id.contains("week") {
        Some("周")
    } else {
        None
    }
}

fn is_retired_argon_bucket(bucket_id: &str) -> bool {
    let lower = bucket_id.trim().to_ascii_lowercase();
    lower == "argon" || lower.starts_with("argon") || lower.contains("gemini-argon")
}

/// Parses `agy usage --json` stdout into concise 5h & weekly grouped quota summaries.
pub fn parse_agy_usage_cli_json(
    stdout: &[u8],
    stderr: &[u8],
    success: bool,
) -> AppResult<Vec<QuotaGroupSummary>> {
    let stdout_str = String::from_utf8_lossy(stdout);
    let parsed = serde_json::from_str::<AgyCliOutput>(stdout_str.trim()).ok();

    if let Some(ref out) = parsed {
        if !out.status.eq_ignore_ascii_case("SUCCESS") {
            let err_msg = out
                .error
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("官方 agy 返回未登录或查询失败");
            return Err(AppError::InvalidInput(format_friendly_cli_error(err_msg)));
        }
        if let Some(ref cmd) = out.command {
            if cmd.name.trim_start_matches('/') == "usage" {
                if let Some(ref data) = cmd.data {
                    let collected_at = Utc::now().to_rfc3339();
                    let mut summaries = Vec::new();
                    for group in &data.groups {
                        let base_label = short_group_label(&group.name);
                        let mut by_period: BTreeMap<&'static str, (f64, Option<String>)> =
                            BTreeMap::new();
                        let mut fallback_min: Option<(f64, Option<String>)> = None;

                        for bucket in &group.buckets {
                            if bucket.disabled || is_retired_argon_bucket(&bucket.id) {
                                continue;
                            }
                            let Some(frac) = bucket.remaining_fraction else {
                                continue;
                            };
                            if !(0.0..=1.0).contains(&frac) {
                                continue;
                            }
                            let reset = bucket
                                .reset_time
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToOwned::to_owned);

                            if let Some(period) =
                                bucket_period_label(&bucket.id, bucket.window.as_deref())
                            {
                                by_period
                                    .entry(period)
                                    .and_modify(|(cur_f, cur_r)| {
                                        if frac < *cur_f {
                                            *cur_f = frac;
                                        }
                                        if cur_r.is_none() {
                                            *cur_r = reset.clone();
                                        }
                                    })
                                    .or_insert((frac, reset));
                            } else {
                                match fallback_min {
                                    Some((cur_f, ref mut cur_r)) => {
                                        if frac < cur_f {
                                            fallback_min = Some((frac, cur_r.clone().or(reset)));
                                        } else if cur_r.is_none() {
                                            *cur_r = reset;
                                        }
                                    }
                                    None => fallback_min = Some((frac, reset)),
                                }
                            }
                        }

                        if !by_period.is_empty() {
                            for period in ["5h", "周"] {
                                if let Some((frac, reset_at)) = by_period.get(period) {
                                    summaries.push(QuotaGroupSummary {
                                        group_name: format!("{base_label} · {period}"),
                                        remaining_percent: (frac * 100.0).ceil().clamp(0.0, 100.0)
                                            as i32,
                                        reset_at: reset_at.clone(),
                                        collected_at: collected_at.clone(),
                                    });
                                }
                            }
                        } else if let Some((frac, reset_at)) = fallback_min {
                            summaries.push(QuotaGroupSummary {
                                group_name: base_label,
                                remaining_percent: (frac * 100.0).ceil().clamp(0.0, 100.0) as i32,
                                reset_at,
                                collected_at: collected_at.clone(),
                            });
                        }
                    }

                    if !summaries.is_empty() {
                        return Ok(summaries);
                    }
                    return Err(AppError::InvalidInput(
                        "该账号未返回可用额度分组（可能不支持或受限）".to_owned(),
                    ));
                }
            }
        }
    }

    let stderr_str = String::from_utf8_lossy(stderr);
    let snippet = stderr_str
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .or_else(|| stdout_str.lines().rev().find(|l| !l.trim().is_empty()))
        .unwrap_or(if success {
            "官方 agy 返回内容格式无法识别"
        } else {
            "官方 agy 执行失败"
        });
    Err(AppError::InvalidInput(format_friendly_cli_error(snippet)))
}

fn format_friendly_cli_error(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("invalid_grant") || lower.contains("re-authenticate") || lower.contains("sign in") {
        return "Antigravity 登录态已失效，请在桌面端重新登录该账号后点「导入本机」".to_owned();
    }
    if lower.contains("not eligible") || lower.contains("not currently available in your location") {
        return "当前网络地区不受 Antigravity 支持，请检查代理节点".to_owned();
    }
    if lower.contains("verify your account") || lower.contains("validation_required") {
        return "Google 要求验证该账号身份，请在浏览器完成验证后重试".to_owned();
    }
    let clean: String = raw.trim().chars().take(180).collect();
    format!("官方 agy 查询失败：{clean}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_agy_usage_cli_json_should_extract_5h_and_weekly_per_group() {
        let sample = br#"{
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.2579, "reset_time": "2026-12-25T02:45:45Z"},
                                {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.3403, "reset_time": "2026-12-24T06:02:51Z"}
                            ]
                        },
                        {
                            "name": "Claude and GPT models",
                            "buckets": [
                                {"id": "3p-weekly", "window": "weekly", "remaining_fraction": 1},
                                {"id": "3p-5h", "window": "5h", "remaining_fraction": 0.85}
                            ]
                        }
                    ]
                }
            }
        }"#;

        let groups = parse_agy_usage_cli_json(sample, b"", true).unwrap();
        assert_eq!(groups.len(), 4);
        assert_eq!(groups[0].group_name, "Gemini · 5h");
        assert_eq!(groups[0].remaining_percent, 35);
        assert_eq!(groups[1].group_name, "Gemini · 周");
        assert_eq!(groups[1].remaining_percent, 26);
        assert_eq!(groups[2].group_name, "Claude / GPT · 5h");
        assert_eq!(groups[2].remaining_percent, 85);
        assert_eq!(groups[3].group_name, "Claude / GPT · 周");
        assert_eq!(groups[3].remaining_percent, 100);
    }

    #[test]
    fn parse_agy_usage_cli_json_should_surface_friendly_auth_error() {
        let sample = br#"{"status":"ERROR","error":"invalid_grant: token expired"}"#;
        let err = parse_agy_usage_cli_json(sample, b"", false).unwrap_err();
        assert!(err.to_string().contains("登录态已失效"));
        assert!(is_antigravity_reauth_error(&err));
    }

    #[test]
    fn reauth_error_classifier_should_ignore_transient_and_missing_cli_errors() {
        let timeout_err =
            AppError::InvalidInput("官方 agy 查询额度超时，请检查网络连接".to_owned());
        assert!(!is_antigravity_reauth_error(&timeout_err));

        let missing_cli = AppError::InvalidInput("未检测到官方 agy CLI".to_owned());
        assert!(!is_antigravity_reauth_error(&missing_cli));

        let verify_err =
            AppError::InvalidInput("Google 要求验证该账号身份，请在浏览器完成验证后重试".to_owned());
        assert!(is_antigravity_reauth_error(&verify_err));
    }

    #[test]
    fn build_cli_token_payload_should_backdate_expiry_when_force_refresh_requested() {
        let future = (Utc::now() + chrono::Duration::minutes(3)).to_rfc3339();
        let blob = AntigravityCredentialBlob {
            email: "dev@example.test".to_owned(),
            raw_payload_json: format!(
                r#"{{"id_token_email":"dev@example.test","token":{{"access_token":"at_old","refresh_token":"rt_1","expiry":"{future}"}}}}"#
            ),
            access_token: Some("at_old".to_owned()),
            refresh_token: Some("rt_1".to_owned()),
            id_token: None,
            unified: false,
            saved_at: Utc::now().to_rfc3339(),
        };

        let kept: Value =
            serde_json::from_str(&build_cli_token_payload(&blob, false, false).unwrap()).unwrap();
        assert_eq!(kept["token"]["expiry"].as_str(), Some(future.as_str()));

        let forced: Value =
            serde_json::from_str(&build_cli_token_payload(&blob, false, true).unwrap()).unwrap();
        let forced_exp = chrono::DateTime::parse_from_rfc3339(
            forced["token"]["expiry"].as_str().unwrap(),
        )
        .unwrap()
        .with_timezone(&Utc);
        assert!(forced_exp < Utc::now());
    }

    #[test]
    fn adopt_renewed_cli_token_should_patch_missing_email_and_update_access_token() {
        let dir = tempfile::tempdir().unwrap();
        let token_file = dir.path().join(CLI_TOKEN_FILE);
        fs::write(
            &token_file,
            r#"{"token":{"access_token":"at_new","refresh_token":"rt_1","expiry":"2026-12-30T00:00:00Z"}}"#,
        )
        .unwrap();

        let mut blob = AntigravityCredentialBlob {
            email: "dev@example.test".to_owned(),
            raw_payload_json: r#"{"id_token_email":"dev@example.test","token":{"access_token":"at_old","refresh_token":"rt_1"}}"#.to_owned(),
            access_token: Some("at_old".to_owned()),
            refresh_token: Some("rt_1".to_owned()),
            id_token: None,
            unified: false,
            saved_at: "2026-12-29T00:00:00Z".to_owned(),
        };

        assert!(adopt_renewed_cli_token(&token_file, &mut blob));
        assert_eq!(blob.access_token.as_deref(), Some("at_new"));
        let parsed: Value = serde_json::from_str(&blob.raw_payload_json).unwrap();
        assert_eq!(parsed["id_token_email"], "dev@example.test");
    }
}
