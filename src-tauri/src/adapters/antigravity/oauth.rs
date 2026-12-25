//! Official Google Antigravity (`agy`) unified OAuth login & verification flow.
//!
//! 首次官方授权使用本机统一登录，已有会话时在临时目录中添加账号。

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;

use base64::{
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
    Engine,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use url::Url;
use uuid::Uuid;

use crate::adapters::antigravity::cli_install::probe_binary_version;
use crate::adapters::antigravity::credential::{
    normalize_native_secret, AntigravityCredentialBlob,
};
use crate::adapters::antigravity::quota::find_agy_cli;
use crate::error::{AppError, AppResult};

pub const UNIFIED_LOGIN_MIN_VERSION: (u32, u32, u32) = (1, 5, 28);
const OUTPUT_LIMIT: u64 = 256 * 1024;
const AUTH_URL_PREFIX: &str = "https://accounts.google.com/o/oauth2/auth";
const AUTH_URL_V2_PREFIX: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const CLI_TOKEN_FILE: &str = "antigravity-oauth-token";
const CLI_UNIFIED_TOKEN_FILE: &str = "antigravity-oauth-token-unified";
const URL_READY_TIMEOUT: Duration = Duration::from_secs(20);
const FINISH_TIMEOUT: Duration = Duration::from_secs(45);
const STATUS_TIMEOUT: Duration = Duration::from_secs(20);
const SESSION_TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedOAuthFlow {
    pub flow_id: String,
    pub auth_url: String,
    pub expected_email: Option<String>,
}

pub struct AntigravityOAuthSession {
    pub auth_url: String,
    pub expected_email: Option<String>,
    binary: PathBuf,
    desktop: bool,
    process: Option<(Child, tempfile::TempDir)>,
    stderr: tokio::task::JoinHandle<io::Result<Vec<u8>>>,
}

impl Drop for AntigravityOAuthSession {
    fn drop(&mut self) {
        self.stderr.abort();
        if let Some((mut child, _temp_dir)) = self.process.take() {
            let _ = child.start_kill();
        }
    }
}

/// Manages active isolated `agy login` sessions by `flow_id`.
#[derive(Default)]
pub struct PendingAntigravityOAuth {
    sessions: Mutex<HashMap<String, AntigravityOAuthSession>>,
}

impl PendingAntigravityOAuth {
    pub fn insert(&self, flow_id: String, session: AntigravityOAuthSession) {
        let mut guard = match self.sessions.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        // Keep only the latest session active so stale child processes cannot accumulate.
        guard.clear();
        guard.insert(flow_id, session);
    }

    pub fn take(&self, flow_id: &str) -> Option<AntigravityOAuthSession> {
        let mut guard = match self.sessions.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.remove(flow_id)
    }

    /// 官方进程等待回调时仍可被取消或超时清理，锁只覆盖单次状态查询。
    pub async fn wait_for_callback(&self, flow_id: &str) -> AppResult<AntigravityOAuthSession> {
        loop {
            {
                let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
                let (child, _) = sessions
                    .get_mut(flow_id)
                    .and_then(|session| session.process.as_mut())
                    .ok_or_else(|| AppError::InvalidInput("登录已取消或过期，请重新登录".to_owned()))?;
                if child.try_wait()?.is_some() {
                    return sessions.remove(flow_id).ok_or_else(|| {
                        AppError::InvalidInput("登录会话已过期".to_owned())
                    });
                }
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
    }

    pub fn cancel(&self, flow_id: Option<&str>) {
        let mut guard = match self.sessions.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(id) = flow_id {
            guard.remove(id);
        } else {
            guard.clear();
        }
    }
}

fn create_isolated_home(prefix: &str) -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir()
}

/// 本机模式沿用官方默认用户目录，不指定凭据存储方式或继承外部认证参数。
fn build_local_agy_command(binary: &Path) -> Command {
    let mut cmd = Command::new(binary);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    cmd.env_remove("AGY_CLI_FORCE_FILE_TOKEN_STORAGE")
        .env_remove("GEMINI_HOME")
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .env("AGY_UNIFIED_LOGIN", "1")
        .env("NO_BROWSER", "1")
        .env_remove("GEMINI_API_KEY")
        .env_remove("GOOGLE_API_KEY")
        .env_remove("GOOGLE_APPLICATION_CREDENTIALS")
        .env_remove("AGY_ADC_AUTH")
        .env_remove("GOOGLE_GEMINI_BASE_URL")
        .env_remove("CLOUD_CODE_URL")
        .kill_on_drop(true);
    cmd
}

/// 管理账号时只在隔离目录中运行，不影响本机客户端。
fn build_isolated_agy_command(binary: &Path, home: &Path) -> Command {
    let mut cmd = build_local_agy_command(binary);
    cmd.current_dir(home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("TMPDIR", home)
        .env("TMP", home)
        .env("TEMP", home)
        .env("GEMINI_HOME", home.join(".gemini"))
        .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1");
    cmd
}

async fn read_bounded(pipe: impl AsyncRead + Unpin) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.take(OUTPUT_LIMIT + 1).read_to_end(&mut bytes).await?;
    if bytes.len() as u64 > OUTPUT_LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "agy CLI 输出超出安全限制",
        ));
    }
    Ok(bytes)
}

pub fn extract_auth_url(output: &str) -> Option<String> {
    for token in output.split_whitespace() {
        let cleaned = token.trim_matches(|ch: char| {
            matches!(ch, '"' | '\'' | '<' | '>' | '(' | ')' | '[' | ']' | ',')
        });
        if cleaned.starts_with(AUTH_URL_PREFIX) || cleaned.starts_with(AUTH_URL_V2_PREFIX) {
            if let Ok(parsed) = Url::parse(cleaned) {
                if parsed.scheme() == "https" && parsed.host_str() == Some("accounts.google.com") {
                    return Some(cleaned.to_owned());
                }
            }
        }
    }
    None
}

pub fn extract_complete_auth_url(output: &str, eof: bool) -> Option<String> {
    if eof {
        return extract_auth_url(output);
    }
    let (head, _) = output.rsplit_once(char::is_whitespace)?;
    extract_auth_url(head)
}

pub fn sanitize_login_input(raw: &str) -> AppResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput(
            "请粘贴 Google 登录完成后的回调链接或授权码".to_owned(),
        ));
    }
    if trimmed
        .chars()
        .any(|ch| ch == '\r' || ch == '\n' || ch.is_control())
    {
        return Err(AppError::InvalidInput(
            "回调链接或授权码包含无效控制字符，请重新复制粘贴".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

pub fn verified_email_from_jwt(jwt: &str) -> Option<String> {
    let payload_b64 = jwt.split('.').nth(1)?;
    let decoded = URL_SAFE_NO_PAD
        .decode(payload_b64.trim_end_matches('='))
        .or_else(|_| URL_SAFE.decode(payload_b64))
        .ok()?;
    let claims: Value = serde_json::from_slice(&decoded).ok()?;
    if claims.get("email_verified").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    claims
        .get("email")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

/// 仅识别一条官方登录结果，兼容带登录方式和仅带句号的邮箱输出。
pub fn parse_status_email(stdout: &[u8]) -> AppResult<String> {
    let text = std::str::from_utf8(stdout)
        .map_err(|_| AppError::InvalidInput("无法解析 agy 登录状态输出".to_owned()))?;
    let mut lines = text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("Signed in as "));
    let value = lines.next().ok_or_else(|| {
        AppError::InvalidInput("agy 登录态验证未返回已登录账号信息".to_owned())
    })?;
    if lines.next().is_some() {
        return Err(AppError::InvalidInput(
            "agy 登录状态输出包含多个账号，验证中止".to_owned(),
        ));
    }
    let email = value
        .split_once(" (")
        .map(|(mail, _)| mail)
        .unwrap_or_else(|| value.strip_suffix('.').unwrap_or(value))
        .trim();
    let (local, domain) = email
        .split_once('@')
        .ok_or_else(|| AppError::InvalidInput("agy 登录态邮箱格式无效".to_owned()))?;
    if local.is_empty()
        || domain.is_empty()
        || domain.contains('@')
        || email.chars().any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(AppError::InvalidInput("agy 登录态邮箱格式无效".to_owned()));
    }
    Ok(email.to_owned())
}

pub fn verify_expected_email(expected: Option<&str>, actual: &str) -> AppResult<()> {
    if let Some(exp) = expected.map(str::trim).filter(|s| !s.is_empty()) {
        if !exp.eq_ignore_ascii_case(actual.trim()) {
            return Err(AppError::InvalidInput(format!(
                "授权的 Google 账号 ({actual}) 与目标账号 ({exp}) 不一致，已中止覆盖"
            )));
        }
    }
    Ok(())
}

pub fn classify_login_error(output: &str) -> String {
    let lower = output.to_ascii_lowercase();
    if lower.contains("not eligible") || lower.contains("not currently available in your location")
    {
        return "当前网络地区不受 Antigravity 支持，请切换代理节点后重试".to_owned();
    }
    if lower.contains("verify your account") || lower.contains("validation_required") {
        return "Google 要求验证该账号身份，请在浏览器完成验证后重试".to_owned();
    }
    if lower.contains("invalid_grant") || lower.contains("invalid authorization code") {
        return "授权码无效或已过期，请重新生成登录链接后再试".to_owned();
    }
    if lower.contains("access_denied") {
        return "Google 授权已被拒绝或取消".to_owned();
    }
    if lower.contains("dial tcp")
        || lower.contains("context deadline exceeded")
        || lower.contains("network error")
        || lower.contains("connection refused")
        || lower.contains("eof")
    {
        return "与 Google 交换授权令牌时网络异常，请检查代理或网络后重试".to_owned();
    }
    let snippet: String = output
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("官方 agy 登录授权失败")
        .trim()
        .chars()
        .take(180)
        .collect();
    format!("官方 agy 登录失败：{snippet}")
}

async fn resolve_unified_agy_binary() -> AppResult<PathBuf> {
    let binary = tokio::task::spawn_blocking(find_agy_cli)
        .await
        .map_err(|_| AppError::InvalidInput("定位官方 agy CLI 失败".to_owned()))?
        .ok_or_else(|| {
            AppError::InvalidInput(
                "尚未安装官方 agy CLI，请先点击页面上方的「一键安装」后再使用官方登录".to_owned(),
            )
        })?;

    let (ver_str, parsed) = probe_binary_version(&binary).await.map_err(|e| {
        AppError::InvalidInput(format!("检测官方 agy CLI 版本失败: {e}"))
    })?;
    if parsed < UNIFIED_LOGIN_MIN_VERSION {
        return Err(AppError::InvalidInput(format!(
            "当前官方 agy CLI 版本 (v{ver_str}) 过低，官方登录需要 >= {}.{}.{}，请升级后再试",
            UNIFIED_LOGIN_MIN_VERSION.0,
            UNIFIED_LOGIN_MIN_VERSION.1,
            UNIFIED_LOGIN_MIN_VERSION.2
        )));
    }
    Ok(binary)
}

/// 只有官方明确返回未登录时才使用本机环境，查询异常时保留隔离授权。
fn use_shared_login(status: AppResult<Option<String>>) -> bool {
    matches!(status, Ok(None))
}

#[cfg(unix)]
fn create_unix_no_browser_shim_dir(temp_root: &Path) -> io::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    let bin_dir = temp_root.join("no-browser-bin");
    fs::create_dir_all(&bin_dir)?;
    fs::set_permissions(&bin_dir, fs::Permissions::from_mode(0o700))?;

    for name in ["open", "xdg-open"] {
        let shim = bin_dir.join(name);
        fs::write(&shim, b"#!/bin/sh\nexit 0\n")?;
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
    }
    Ok(bin_dir)
}

#[cfg(unix)]
fn prepend_path_env(dir: &Path) -> io::Result<std::ffi::OsString> {
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let paths = std::iter::once(dir.to_path_buf()).chain(std::env::split_paths(&existing));
    std::env::join_paths(paths).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}

/// 根据本机状态选择授权环境，自动和手动回调都使用同一选择规则。
pub async fn prepare_antigravity_oauth_session(
    expected_email: Option<String>,
    manual: bool,
) -> AppResult<(String, AntigravityOAuthSession)> {
    let binary = resolve_unified_agy_binary().await?;
    let temp_dir = tokio::task::spawn_blocking(|| create_isolated_home("switchyard-agy-login-"))
        .await
        .map_err(|_| AppError::InvalidInput("创建隔离登录目录失败".to_owned()))?
        .map_err(|e| AppError::InvalidInput(format!("创建隔离登录目录失败: {e}")))?;

    let desktop = use_shared_login(read_login_status(build_local_agy_command(&binary)).await);
    let mut cmd = if desktop {
        let mut cmd = build_local_agy_command(&binary);
        cmd.current_dir(temp_dir.path());
        cmd
    } else {
        build_isolated_agy_command(&binary, temp_dir.path())
    };
    cmd.arg("login");
    if manual {
        cmd.arg("--no-browser");
    } else {
        #[cfg(windows)]
        {
            // 仅限制子进程查找 rundll32，避免 agy 拉起有登录记录的默认浏览器，
            // 同时保留本地 localhost 回环回调服务器实现免粘贴自动完成。
            cmd.env("PATH", temp_dir.path()).env_remove("NO_BROWSER");
        }
        #[cfg(unix)]
        {
            // macOS / Linux 通过在 PATH 最前放置无害的 `open` / `xdg-open` shim
            // 阻止 agy 拉起默认浏览器，同时保留原 PATH（含 `/usr/bin/security` 等系统工具）
            // 并启用本地 localhost 回环自动回调。
            let temp_root = temp_dir.path().to_path_buf();
            let shim_dir =
                tokio::task::spawn_blocking(move || create_unix_no_browser_shim_dir(&temp_root))
                    .await
                    .map_err(|_| AppError::InvalidInput("准备无痕登录环境失败".to_owned()))?
                    .map_err(|e| AppError::InvalidInput(format!("准备无痕登录环境失败: {e}")))?;
            let next_path = prepend_path_env(&shim_dir)
                .map_err(|e| AppError::InvalidInput(format!("配置无痕登录 PATH 失败: {e}")))?;
            cmd.env("PATH", next_path).env_remove("NO_BROWSER");
        }
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| AppError::InvalidInput(format!("启动官方 agy 登录流程失败: {e}")))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| AppError::InvalidInput("无法接管 agy 错误输出".to_owned()))?;

    let mut session = AntigravityOAuthSession {
        auth_url: String::new(),
        expected_email: expected_email
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
        binary,
        desktop,
        process: Some((child, temp_dir)),
        stderr: tokio::spawn(read_bounded(stderr)),
    };

    let auth_url = {
        let Some((child, _)) = session.process.as_mut() else {
            return Err(AppError::InvalidInput("agy 登录进程异常中止".to_owned()));
        };
        let stdout = child
            .stdout
            .as_mut()
            .ok_or_else(|| AppError::InvalidInput("无法接管 agy 标准输出".to_owned()))?;
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 1024];

        tokio::time::timeout(URL_READY_TIMEOUT, async {
            loop {
                let n = stdout
                    .read(&mut chunk)
                    .await
                    .map_err(|e| AppError::InvalidInput(format!("读取 agy 授权链接失败: {e}")))?;
                if n == 0 {
                    if let Some(url) =
                        extract_complete_auth_url(&String::from_utf8_lossy(&buffer), true)
                    {
                        return Ok(url);
                    }
                    break;
                }
                buffer.extend_from_slice(&chunk[..n]);
                if buffer.len() as u64 > OUTPUT_LIMIT {
                    return Err(AppError::InvalidInput("agy 登录输出过长".to_owned()));
                }
                if let Some(url) =
                    extract_complete_auth_url(&String::from_utf8_lossy(&buffer), false)
                {
                    return Ok(url);
                }
            }

            let err_bytes = (&mut session.stderr)
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&err_bytes),
                String::from_utf8_lossy(&buffer)
            );
            Err(AppError::InvalidInput(classify_login_error(&combined)))
        })
        .await
        .map_err(|_| AppError::InvalidInput("等待官方 agy 生成登录链接超时".to_owned()))??
    };

    session.auth_url = auth_url;
    let flow_id = Uuid::new_v4().to_string();
    Ok((flow_id, session))
}

/// 查询本机官方登录状态（无需重复探测 `--version` 子进程；Windows 侧优先走毫秒级原生凭据读取）。
pub async fn local_login_email() -> AppResult<Option<String>> {
    #[cfg(target_os = "windows")]
    {
        return Ok(
            crate::adapters::antigravity::credential::detect_active_antigravity_email_silent(
                &crate::adapters::antigravity::credential::default_gemini_dir(),
            ),
        );
    }
    #[cfg(not(target_os = "windows"))]
    {
        let binary = tokio::task::spawn_blocking(find_agy_cli)
            .await
            .map_err(|_| AppError::InvalidInput("定位官方 agy CLI 失败".to_owned()))?
            .ok_or_else(|| {
                AppError::InvalidInput(
                    "尚未安装官方 agy CLI，请先点击页面上方的「一键安装」后再使用官方登录".to_owned(),
                )
            })?;
        read_login_status(build_local_agy_command(&binary)).await
    }
}

/// 区分官方明确未登录和命令执行异常，检查失败不能显示为已登录。
async fn read_login_status(mut cmd: Command) -> AppResult<Option<String>> {
    cmd.args(["login", "--status"])
        .env("AGY_CLI_NONINTERACTIVE_HEADLESS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let output = tokio::time::timeout(STATUS_TIMEOUT, cmd.output())
        .await
        .map_err(|_| AppError::InvalidInput("校验 agy 登录状态超时，请检查网络".to_owned()))?
        .map_err(|e| AppError::InvalidInput(format!("执行 agy 登录状态校验失败: {e}")))?;

    if !output.status.success() {
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );
        if combined.to_ascii_lowercase().contains("not signed in") {
            return Ok(None);
        }
        return Err(AppError::InvalidInput(classify_login_error(&combined)));
    }
    parse_status_email(&output.stdout).map(Some)
}

/// Validates the raw `agy` token file against token completeness, expiry, JWT verified email,
/// live `agy login --status` email, and optional expected email target.
pub fn build_verified_oauth_blob(
    raw_token: &str,
    is_unified_file: bool,
    status_email: &str,
    expected_email: Option<&str>,
) -> AppResult<AntigravityCredentialBlob> {
    let normalized = normalize_native_secret(raw_token)?;
    let val: Value = serde_json::from_str(&normalized)
        .map_err(|_| AppError::InvalidInput("无法解析官方 agy 返回的凭据 JSON".to_owned()))?;

    let access_token = val
        .pointer("/token/access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let refresh_token = val
        .pointer("/token/refresh_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    if access_token.is_none() || refresh_token.is_none() {
        return Err(AppError::InvalidInput(
            "官方登录返回的凭据不完整（缺少 access_token 或 refresh_token）".to_owned(),
        ));
    }

    if let Some(exp_str) = val.pointer("/token/expiry").and_then(Value::as_str) {
        let dt = DateTime::parse_from_rfc3339(exp_str)
            .map_err(|_| AppError::InvalidInput("官方登录返回的令牌过期时间格式无效".to_owned()))?;
        if dt.timestamp() <= Utc::now().timestamp() {
            return Err(AppError::InvalidInput(
                "官方登录返回的令牌已过期，请重新登录".to_owned(),
            ));
        }
    }

    let id_token = val
        .get("id_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    // If `id_token` carries `email_verified == true`, require it to match live `agy login --status`.
    if let Some(jwt_email) = id_token.as_deref().and_then(verified_email_from_jwt) {
        verify_expected_email(Some(&jwt_email), status_email)?;
    }

    verify_expected_email(expected_email, status_email)?;

    let json_unified = val.get("unified").and_then(Value::as_bool).unwrap_or(false);
    let clean_email = status_email.trim().to_owned();

    // Ensure `raw_payload_json` carries `id_token_email` when `id_token` is omitted so
    // `parse_antigravity_blob` & native switch read-back verification always resolve the account.
    let mut patched_val = val;
    if let Some(obj) = patched_val.as_object_mut() {
        let has_id_email = obj
            .get("id_token_email")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if id_token.is_none() && !has_id_email {
            obj.insert(
                "id_token_email".to_owned(),
                Value::String(clean_email.clone()),
            );
        }
    }
    let final_raw_json =
        serde_json::to_string(&patched_val).unwrap_or_else(|_| normalized.clone());

    Ok(AntigravityCredentialBlob {
        email: clean_email,
        raw_payload_json: final_raw_json,
        access_token,
        refresh_token,
        id_token,
        unified: is_unified_file || json_unified,
        saved_at: Utc::now().to_rfc3339(),
    })
}

/// 本机授权只返回官方确认的邮箱，不把桌面端凭据带回管理流程。
pub enum LoginResult {
    Desktop(String),
    Isolated(AntigravityCredentialBlob),
}

/// 仅手动模式写入授权码，随后在发起授权的环境中复核登录账号。
pub async fn finish_antigravity_oauth_session(
    mut session: AntigravityOAuthSession,
    raw_input: Option<&str>,
) -> AppResult<LoginResult> {
    let input = raw_input.map(sanitize_login_input).transpose()?;
    let (child, temp_dir) = session
        .process
        .as_mut()
        .ok_or_else(|| AppError::InvalidInput("登录会话已失效，请重新发起登录".to_owned()))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| AppError::InvalidInput("登录会话输入通道已关闭，请重试".to_owned()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AppError::InvalidInput("登录会话输出通道已关闭，请重试".to_owned()))?;

    let (status, stdout_bytes, stderr_bytes) = tokio::time::timeout(FINISH_TIMEOUT, async {
        let write_fut = async move {
            let Some(input) = input else { return Ok(()) };
            let line = format!("{input}\n");
            stdin.write_all(line.as_bytes()).await?;
            stdin.flush().await
        };
        let stderr_fut = async {
            (&mut session.stderr)
                .await
                .map_err(io::Error::other)?
        };
        let (write_res, wait_res, out_res, err_res) =
            tokio::join!(write_fut, child.wait(), read_bounded(stdout), stderr_fut);
        let status =
            wait_res.map_err(|e| AppError::InvalidInput(format!("等待 agy 授权结束失败: {e}")))?;
        if status.success() {
            write_res
                .map_err(|e| AppError::InvalidInput(format!("向 agy 提交授权码失败: {e}")))?;
        }
        Ok::<_, AppError>((
            status,
            out_res.map_err(|e| AppError::InvalidInput(e.to_string()))?,
            err_res.map_err(|e| AppError::InvalidInput(e.to_string()))?,
        ))
    })
    .await
    .map_err(|_| AppError::InvalidInput("提交授权码超时，请检查代理或重试".to_owned()))??;

    if !status.success() {
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&stderr_bytes),
            String::from_utf8_lossy(&stdout_bytes)
        );
        return Err(AppError::InvalidInput(classify_login_error(&combined)));
    }

    let status_cmd = if session.desktop {
        build_local_agy_command(&session.binary)
    } else {
        build_isolated_agy_command(&session.binary, temp_dir.path())
    };
    let status_email = read_login_status(status_cmd).await?.ok_or_else(|| {
        AppError::InvalidInput("官方 agy 未确认登录，请完成 Google 授权后重试".into())
    })?;
    if session.desktop {
        verify_expected_email(session.expected_email.as_deref(), &status_email)?;
        return Ok(LoginResult::Desktop(status_email));
    }

    let profile_dir = temp_dir.path().join(".gemini").join("antigravity-cli");
    let (raw_token, is_unified_file) = tokio::task::spawn_blocking(move || {
        let unified_path = profile_dir.join(CLI_UNIFIED_TOKEN_FILE);
        match fs::read_to_string(&unified_path) {
            Ok(raw) => Ok((raw, true)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::read_to_string(profile_dir.join(CLI_TOKEN_FILE)).map(|raw| (raw, false))
            }
            Err(e) => Err(e),
        }
    })
    .await
    .map_err(|_| AppError::InvalidInput("读取 agy 凭据文件线程异常".to_owned()))?
    .map_err(|e| AppError::InvalidInput(format!("读取 agy 登录凭据失败: {e}")))?;

    build_verified_oauth_blob(
        &raw_token,
        is_unified_file,
        &status_email,
        session.expected_email.as_deref(),
    )
    .map(LoginResult::Isolated)
}

pub fn session_ttl() -> Duration {
    SESSION_TTL
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 已登录或无法确认时都不能覆盖现有账号。
    #[test]
    fn shared_login_requires_explicit_signed_out_status() {
        assert!(use_shared_login(Ok(None)));
        assert!(!use_shared_login(Ok(Some("dev@example.com".into()))));
        assert!(!use_shared_login(Err(AppError::InvalidInput("超时".into()))));
    }

    /// 模拟官方进程完成回调，确认两种登录目标都只消费一次。
    #[cfg(windows)]
    #[tokio::test]
    async fn local_callback_should_verify_each_login_target_once() {
        verify_callback_target(false).await;
        verify_callback_target(true).await;
    }

    /// 本机流程不提供凭据文件，必须仅根据官方状态确认登录。
    #[cfg(windows)]
    async fn verify_callback_target(desktop: bool) {
        let home = create_isolated_home("switchyard-test-").unwrap();
        let binary = home.path().join("fixture.cmd");
        fs::write(
            &binary,
            r#"@echo off
if "%2"=="--status" echo Signed in as dev@example.com.
exit /b 0
"#,
        )
        .unwrap();
        if !desktop {
            let profile = home.path().join(".gemini/antigravity-cli");
            fs::create_dir_all(&profile).unwrap();
            fs::write(
                profile.join(CLI_UNIFIED_TOKEN_FILE),
                r#"{"token":{"access_token":"fixture","refresh_token":"fixture"}}"#,
            )
            .unwrap();
        }
        let mut child = build_isolated_agy_command(&binary, home.path())
            .arg("login")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = tokio::spawn(read_bounded(child.stderr.take().unwrap()));
        let pending = PendingAntigravityOAuth::default();
        pending.insert(
            "test".into(),
            AntigravityOAuthSession {
                auth_url: String::new(),
                expected_email: Some("dev@example.com".into()),
                binary,
                desktop,
                process: Some((child, home)),
                stderr,
            },
        );
        let session = pending.wait_for_callback("test").await.unwrap();
        assert!(pending.wait_for_callback("test").await.is_err());
        match finish_antigravity_oauth_session(session, None).await.unwrap() {
            LoginResult::Desktop(email) => {
                assert!(desktop);
                assert_eq!(email, "dev@example.com");
            }
            LoginResult::Isolated(blob) => {
                assert!(!desktop);
                assert_eq!(blob.email, "dev@example.com");
            }
        }
    }

    #[test]
    fn extract_complete_auth_url_should_wait_for_whitespace_or_eof() {
        let full = "https://accounts.google.com/o/oauth2/auth?client_id=demo&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&state=abc123";
        let partial = format!("Open URL:\n  {}", &full[..full.len() - 10]);
        assert_eq!(extract_complete_auth_url(&partial, false), None);

        let complete = format!("Open URL:\n  {full}\n\nPaste code:");
        assert_eq!(
            extract_complete_auth_url(&complete, false).as_deref(),
            Some(full)
        );
        assert_eq!(
            extract_complete_auth_url(&format!("Open URL:\n  {full}"), true).as_deref(),
            Some(full)
        );
    }

    /// 输出包含多账号时拒绝保存，句尾标点不属于邮箱。
    #[test]
    fn parse_status_email_should_extract_signed_in_account_strictly() {
        assert_eq!(
            parse_status_email(b"Signed in as dev@example.com (Google OAuth).\n").unwrap(),
            "dev@example.com"
        );
        assert_eq!(
            parse_status_email(b"Signed in as dev@example.com.\r\n").unwrap(),
            "dev@example.com"
        );
        assert!(parse_status_email(b"Warning: hint@example.com\n").is_err());
        assert!(parse_status_email(b"Signed in as a@x.com\nSigned in as b@x.com\n").is_err());
    }

    #[test]
    fn verified_email_from_jwt_should_require_email_verified_true() {
        let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
        let ok_body = URL_SAFE_NO_PAD.encode(r#"{"email":"ok@example.com","email_verified":true}"#);
        let bad_body =
            URL_SAFE_NO_PAD.encode(r#"{"email":"unverified@example.com","email_verified":false}"#);

        assert_eq!(
            verified_email_from_jwt(&format!("{header}.{ok_body}.sig")).as_deref(),
            Some("ok@example.com")
        );
        assert_eq!(
            verified_email_from_jwt(&format!("{header}.{bad_body}.sig")),
            None
        );
    }

    #[test]
    fn sanitize_and_expected_email_checks_should_reject_bad_inputs() {
        assert!(sanitize_login_input("   ").is_err());
        assert!(sanitize_login_input("code\nwhoami").is_err());
        assert!(sanitize_login_input("https://antigravity.google/oauth-callback?code=123").is_ok());

        assert!(verify_expected_email(Some("A@Example.com"), "a@example.com").is_ok());
        assert!(verify_expected_email(Some("a@example.com"), "b@example.com").is_err());
    }

    #[test]
    fn classify_login_error_should_map_common_google_errors() {
        assert!(classify_login_error("oauth2: invalid_grant").contains("过期"));
        assert!(classify_login_error("not currently available in your location").contains("地区"));
        assert!(classify_login_error("validation_required").contains("验证"));
    }

    #[test]
    fn build_verified_oauth_blob_should_support_id_tokenless_payloads_and_enforce_checks() {
        let future = (Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        let past = (Utc::now() - chrono::Duration::hours(1)).to_rfc3339();

        let no_id_token = format!(
            r#"{{"token":{{"access_token":"ya29.ok","refresh_token":"1//ref","expiry":"{future}"}}}}"#
        );
        let blob =
            build_verified_oauth_blob(&no_id_token, true, "user@gmail.com", Some("user@gmail.com"))
                .unwrap();
        assert_eq!(blob.email, "user@gmail.com");
        assert!(blob.unified);
        // Must also round-trip through native `parse_antigravity_blob` for safe switch read-back.
        let roundtrip = crate::adapters::antigravity::credential::parse_antigravity_blob(
            &blob.raw_payload_json,
            true,
        )
        .unwrap();
        assert_eq!(roundtrip.email, "user@gmail.com");

        // Expired token must fail.
        let expired = format!(
            r#"{{"token":{{"access_token":"ya29.ok","refresh_token":"1//ref","expiry":"{past}"}}}}"#
        );
        assert!(build_verified_oauth_blob(&expired, true, "user@gmail.com", None).is_err());

        // Conflicting verified JWT email must fail.
        let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
        let body = URL_SAFE_NO_PAD.encode(r#"{"email":"other@gmail.com","email_verified":true}"#);
        let mismatched_jwt = format!(
            r#"{{"token":{{"access_token":"ya29.ok","refresh_token":"1//ref","expiry":"{future}"}},"id_token":"{header}.{body}.sig"}}"#
        );
        assert!(build_verified_oauth_blob(&mismatched_jwt, true, "user@gmail.com", None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn unix_no_browser_shim_should_intercept_open_while_preserving_path() {
        let dir = tempfile::tempdir().unwrap();
        let shim_dir = create_unix_no_browser_shim_dir(dir.path()).unwrap();
        assert!(shim_dir.join("open").is_file());
        assert!(shim_dir.join("xdg-open").is_file());
        let joined = prepend_path_env(&shim_dir).unwrap();
        let mut parts = std::env::split_paths(&joined);
        assert_eq!(parts.next().as_deref(), Some(shim_dir.as_path()));

        let status = std::process::Command::new(shim_dir.join("open"))
            .arg("https://accounts.google.com/o/oauth2/auth")
            .status()
            .unwrap();
        assert!(status.success());
    }
}
