use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::Utc;
use rand::RngCore;
use reqwest::Client;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch, Mutex};
use url::Url;
use uuid::Uuid;

use crate::adapters::codex::auth_store::{parse_jwt_claims, CodexCredentialBlob};
use crate::error::{AppError, AppResult};

pub const CODEX_OAUTH_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const AUTH_ENDPOINT: &str = "https://auth.openai.com/oauth/authorize";
const TOKEN_ENDPOINT: &str = "https://auth.openai.com/oauth/token";
const SCOPES: &str = "openid profile email offline_access";
pub const CODEX_ORIGINATOR: &str = "Codex Desktop";
const CALLBACK_PORTS: [u16; 2] = [1455, 1457];
const OAUTH_LOGIN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const TOKEN_REFRESH_TIMEOUT: Duration = Duration::from_secs(25);

/// Per-account async lock gate preventing concurrent refreshes on rotating refresh tokens.
#[derive(Default)]
pub struct AccountRefreshGate {
    locks: std::sync::Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl AccountRefreshGate {
    pub fn lock_for(&self, account_id: &str) -> Arc<Mutex<()>> {
        let mut map = match self.locks.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        Arc::clone(
            map.entry(account_id.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }
}

struct ActiveCodexOAuthEntry {
    flow_id: String,
    expected_state: String,
    cancel_tx: watch::Sender<bool>,
    manual_tx: Option<oneshot::Sender<String>>,
}

/// Active OAuth cancellation + manual callback submission handle for Codex PKCE login.
#[derive(Default)]
pub struct PendingOAuthLogin {
    active: std::sync::Mutex<Option<ActiveCodexOAuthEntry>>,
}

impl PendingOAuthLogin {
    pub fn register(
        &self,
        flow_id: String,
        expected_state: String,
    ) -> (watch::Receiver<bool>, oneshot::Receiver<String>) {
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let (manual_tx, manual_rx) = oneshot::channel();
        let mut guard = match self.active.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(prev) = guard.take() {
            let _ = prev.cancel_tx.send(true);
        }
        *guard = Some(ActiveCodexOAuthEntry {
            flow_id,
            expected_state,
            cancel_tx,
            manual_tx: Some(manual_tx),
        });
        (cancel_rx, manual_rx)
    }

    pub fn submit_manual_callback(&self, flow_id: &str, raw_input: &str) -> AppResult<()> {
        let mut guard = match self.active.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let Some(entry) = guard.as_mut().filter(|e| e.flow_id == flow_id) else {
            return Err(AppError::InvalidInput(
                "当前 Codex 登录会话已过期或已取消，请重新发起登录".to_owned(),
            ));
        };
        let code = parse_codex_callback_code(raw_input, &entry.expected_state)?;
        let tx = entry.manual_tx.take().ok_or_else(|| {
            AppError::InvalidInput("回调授权码已提交，请稍候".to_owned())
        })?;
        tx.send(code)
            .map_err(|_| AppError::InvalidInput("登录监听已关闭，请重新发起登录".to_owned()))?;
        Ok(())
    }

    pub fn cancel(&self, flow_id: Option<&str>) {
        let mut guard = match self.active.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let should_remove = match (&*guard, flow_id) {
            (Some(entry), Some(id)) => entry.flow_id == id,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if should_remove {
            if let Some(entry) = guard.take() {
                let _ = entry.cancel_tx.send(true);
            }
        }
    }

    pub fn clear_if_matching(&self, flow_id: &str) {
        let mut guard = match self.active.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if guard.as_ref().is_some_and(|e| e.flow_id == flow_id) {
            *guard = None;
        }
    }
}

pub struct PreparedCodexPkceSession {
    pub flow_id: String,
    pub auth_url: String,
    pub state_token: String,
    pub code_verifier: String,
    pub redirect_uri: String,
    pub listener: TcpListener,
}

/// Parses a manually pasted Codex callback URL (`http://localhost:1455/auth/callback?code=...&state=...`)
/// or query string and strictly validates the PKCE `state` parameter.
pub fn parse_codex_callback_code(raw_input: &str, expected_state: &str) -> AppResult<String> {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(AppError::InvalidInput(
            "请粘贴完整的回调链接（http://localhost:1455/auth/callback?...）".to_owned(),
        ));
    }
    let parsed = Url::parse(trimmed)
        .or_else(|_| {
            if trimmed.starts_with("/auth/callback") {
                Url::parse(&format!("http://localhost{trimmed}"))
            } else if trimmed.contains("code=") {
                Url::parse(&format!(
                    "http://localhost/auth/callback?{}",
                    trimmed.trim_start_matches('?')
                ))
            } else {
                Err(url::ParseError::RelativeUrlWithoutBase)
            }
        })
        .map_err(|_| {
            AppError::InvalidInput(
                "无法识别回调链接，请完整复制浏览器地址栏中的 http://localhost:1455/auth/callback?... 地址".to_owned(),
            )
        })?;

    let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
    if let Some(err) = params.get("error") {
        return Err(AppError::InvalidInput(format!("官方授权被拒绝: {err}")));
    }
    let state_ok = params.get("state").is_some_and(|s| s == expected_state);
    if !state_ok {
        return Err(AppError::InvalidInput(
            "回调链接中的 state 校验不匹配，请确认复制的是本次登录产生的链接".to_owned(),
        ));
    }
    params
        .get("code")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::InvalidInput("回调链接中缺少授权码 code 参数".to_owned()))
}

const FALLBACK_CODEX_CLI_VERSION: &str = "0.180.0";

fn detected_codex_client_version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION.get_or_init(|| {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            let mut candidates: Vec<PathBuf> = Vec::new();
            #[cfg(target_os = "macos")]
            {
                let home = dirs::home_dir().unwrap_or_default();
                candidates.extend([
                    PathBuf::from("/Applications/ChatGPT.app/Contents/Resources/codex-cli/codex-package.json"),
                    PathBuf::from("/Applications/Codex.app/Contents/Resources/codex-cli/codex-package.json"),
                    home.join("Applications/ChatGPT.app/Contents/Resources/codex-cli/codex-package.json"),
                    home.join("Applications/Codex.app/Contents/Resources/codex-cli/codex-package.json"),
                ]);
            }
            #[cfg(target_os = "windows")]
            {
                if let Some(local) = dirs::data_local_dir() {
                    candidates.push(
                        local
                            .join("Programs")
                            .join("Codex")
                            .join("resources")
                            .join("codex-cli")
                            .join("codex-package.json"),
                    );
                }
                if let Some(pf) = std::env::var_os("ProgramFiles") {
                    candidates.push(
                        PathBuf::from(pf)
                            .join("Codex")
                            .join("resources")
                            .join("codex-cli")
                            .join("codex-package.json"),
                    );
                }
                if let Some(roaming) = dirs::config_dir() {
                    candidates.push(
                        roaming
                            .join("npm")
                            .join("node_modules")
                            .join("@openai")
                            .join("codex")
                            .join("package.json"),
                    );
                }
            }
            for path in candidates {
                if let Ok(raw) = std::fs::read_to_string(&path) {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                        if let Some(ver) = val
                            .get("version")
                            .and_then(serde_json::Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            return ver.to_owned();
                        }
                    }
                }
            }
        }
        FALLBACK_CODEX_CLI_VERSION.to_owned()
    })
}

pub fn codex_client_version() -> &'static str {
    detected_codex_client_version()
}

pub fn codex_user_agent() -> String {
    format!(
        "{}/{} ({}; {})",
        CODEX_ORIGINATOR,
        detected_codex_client_version(),
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}

#[derive(Debug, Clone)]
pub struct RefreshErrorInfo {
    pub message: String,
    pub requires_reauth: bool,
}

/// Refreshes a Codex OAuth session using `refresh_token`.
/// Returns an updated `CodexCredentialBlob` preserving fields omitted by the token response.
pub async fn refresh_codex_tokens(
    current: &CodexCredentialBlob,
) -> Result<CodexCredentialBlob, RefreshErrorInfo> {
    let refresh_token = current
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| RefreshErrorInfo {
            message: "该账号缺少 refresh_token，请重新登录授权".to_owned(),
            requires_reauth: true,
        })?;

    let client = Client::builder()
        .timeout(TOKEN_REFRESH_TIMEOUT)
        .build()
        .map_err(|e| RefreshErrorInfo {
            message: format!("创建 HTTP 客户端失败: {e}"),
            requires_reauth: false,
        })?;

    let response = client
        .post(TOKEN_ENDPOINT)
        .header("User-Agent", codex_user_agent())
        .header("originator", CODEX_ORIGINATOR)
        .json(&serde_json::json!({
            "client_id": CODEX_OAUTH_CLIENT_ID,
            "grant_type": "refresh_token",
            "refresh_token": refresh_token,
        }))
        .send()
        .await
        .map_err(|e| RefreshErrorInfo {
            message: format!("Token 续期网络请求失败: {e}"),
            requires_reauth: false,
        })?;

    let status = response.status();
    let body = response.text().await.unwrap_or_default();

    if !status.is_success() {
        let error_code = extract_oauth_error_code(&body);
        let requires_reauth = status.as_u16() == 400
            || status.as_u16() == 401
            || matches!(
                error_code.as_deref(),
                Some(
                    "invalid_grant"
                        | "refresh_token_reused"
                        | "refresh_token_expired"
                        | "token_revoked"
                        | "account_deactivated"
                )
            );
        let code_display = error_code.unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
        return Err(RefreshErrorInfo {
            message: format!("登录态续期失败 ({code_display})"),
            requires_reauth,
        });
    }

    let parsed: serde_json::Value = serde_json::from_str(&body).map_err(|_| RefreshErrorInfo {
        message: "解析续期响应失败".to_owned(),
        requires_reauth: false,
    })?;

    let access_token = parsed
        .get("access_token")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| RefreshErrorInfo {
            message: "续期响应缺少 access_token".to_owned(),
            requires_reauth: false,
        })?
        .to_owned();

    let id_token = parsed
        .get("id_token")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| current.id_token.clone());

    let new_refresh_token = parsed
        .get("refresh_token")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| current.refresh_token.clone());

    let claims = parse_jwt_claims(&access_token)
        .or_else(|| id_token.as_deref().and_then(parse_jwt_claims))
        .unwrap_or_default();

    Ok(CodexCredentialBlob {
        email: claims.email.unwrap_or_else(|| current.email.clone()),
        id_token,
        access_token,
        refresh_token: new_refresh_token,
        account_id: claims
            .chatgpt_account_id
            .or_else(|| current.account_id.clone()),
        plan_type: claims
            .chatgpt_plan_type
            .or_else(|| current.plan_type.clone()),
        last_refresh: Some(Utc::now().to_rfc3339()),
    })
}

/// Binds the local loopback listener and builds the PKCE OAuth authorization URL
/// WITHOUT automatically launching any browser.
pub async fn prepare_pkce_oauth_login() -> AppResult<PreparedCodexPkceSession> {
    let (listener, port) = bind_callback_listener().await?;
    let redirect_uri = format!("http://localhost:{port}/auth/callback");

    let code_verifier = generate_random_b64url(32);
    let code_challenge = pkce_s256(&code_verifier);
    let state_token = generate_random_b64url(24);

    let mut auth_url = Url::parse(AUTH_ENDPOINT)
        .map_err(|_| AppError::InvalidInput("OAuth 授权地址无效".to_owned()))?;
    auth_url
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", CODEX_OAUTH_CLIENT_ID)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("scope", SCOPES)
        .append_pair("code_challenge", &code_challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("id_token_add_organizations", "true")
        .append_pair("codex_cli_simplified_flow", "true")
        .append_pair("originator", CODEX_ORIGINATOR)
        .append_pair("state", &state_token);

    Ok(PreparedCodexPkceSession {
        flow_id: Uuid::new_v4().to_string(),
        auth_url: auth_url.to_string(),
        state_token,
        code_verifier,
        redirect_uri,
        listener,
    })
}

/// Awaits either an automatic localhost callback OR a manually pasted callback code,
/// then exchanges the PKCE authorization code for OpenAI Codex tokens.
pub async fn complete_pkce_oauth_login(
    session: PreparedCodexPkceSession,
    mut cancel_rx: watch::Receiver<bool>,
    mut manual_rx: oneshot::Receiver<String>,
) -> AppResult<CodexCredentialBlob> {
    let code = await_oauth_callback(
        &session.listener,
        &session.state_token,
        &mut cancel_rx,
        &mut manual_rx,
    )
    .await?;
    exchange_authorization_code(&code, &session.code_verifier, &session.redirect_uri).await
}

async fn bind_callback_listener() -> AppResult<(TcpListener, u16)> {
    for port in CALLBACK_PORTS {
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)).await {
            return Ok((listener, port));
        }
    }
    Err(AppError::InvalidInput(
        "本地回调端口 1455 与 1457 均被占用，请先关闭正在登录的其他 Codex 窗口后重试".to_owned(),
    ))
}

async fn await_oauth_callback(
    listener: &TcpListener,
    expected_state: &str,
    cancel_rx: &mut watch::Receiver<bool>,
    manual_rx: &mut oneshot::Receiver<String>,
) -> AppResult<String> {
    let deadline = tokio::time::sleep(OAUTH_LOGIN_TIMEOUT);
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            _ = &mut deadline => {
                return Err(AppError::InvalidInput("等待浏览器授权超时（5 分钟）".to_owned()));
            }
            changed = cancel_rx.changed() => {
                if changed.is_err() || *cancel_rx.borrow() {
                    return Err(AppError::InvalidInput("已取消登录授权".to_owned()));
                }
            }
            manual = &mut *manual_rx => {
                if let Ok(code) = manual {
                    return Ok(code);
                }
            }
            accepted = listener.accept() => {
                let (mut stream, _) = accepted?;
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await?;
                if n == 0 {
                    continue;
                }
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_str.lines().next().unwrap_or_default();
                let path = first_line.split_whitespace().nth(1).unwrap_or("/");
                if !path.starts_with("/auth/callback") {
                    let _ = send_http_html(&mut stream, 404, "Not Found").await;
                    continue;
                }

                let parsed = Url::parse(&format!("http://localhost{path}"))
                    .map_err(|_| AppError::InvalidInput("授权回调地址解析失败".to_owned()))?;
                let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();

                if let Some(err) = params.get("error") {
                    let _ = send_http_html(
                        &mut stream,
                        400,
                        "授权未完成，你可以关闭此标签页并返回 Switchyard。",
                    )
                    .await;
                    return Err(AppError::InvalidInput(format!("官方授权被拒绝: {err}")));
                }

                let state_ok = params
                    .get("state")
                    .is_some_and(|s| s == expected_state);
                if !state_ok {
                    let _ = send_http_html(&mut stream, 400, "无效的授权状态参数。").await;
                    continue;
                }

                if let Some(code) = params.get("code").filter(|c| !c.is_empty()) {
                    let _ = send_http_html(
                        &mut stream,
                        200,
                        "授权成功，请关闭此页面并返回 Switchyard。",
                    )
                    .await;
                    return Ok(code.clone());
                }
            }
        }
    }
}

async fn send_http_html(stream: &mut tokio::net::TcpStream, status: u16, msg: &str) -> std::io::Result<()> {
    let body = format!(
        "<!doctype html><html lang=\"zh-CN\"><meta charset=\"utf-8\"><title>Switchyard</title>\
         <body style=\"font-family:-apple-system,sans-serif;display:grid;place-items:center;height:100vh;margin:0;background:#f4f4f6;color:#1c1c21;\">\
         <div style=\"background:#fff;padding:24px 32px;border-radius:12px;border:1px solid #e3e3e8;font-size:14px;\">{msg}</div></body></html>"
    );
    let reason = if status == 200 { "OK" } else { "Bad Request" };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await
}

async fn exchange_authorization_code(
    code: &str,
    code_verifier: &str,
    redirect_uri: &str,
) -> AppResult<CodexCredentialBlob> {
    let client = Client::builder()
        .timeout(TOKEN_REFRESH_TIMEOUT)
        .build()
        .map_err(|e| AppError::InvalidInput(format!("创建 HTTP 客户端失败: {e}")))?;

    let response = client
        .post(TOKEN_ENDPOINT)
        .header("User-Agent", codex_user_agent())
        .header("originator", CODEX_ORIGINATOR)
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", CODEX_OAUTH_CLIENT_ID),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", code_verifier),
        ])
        .send()
        .await
        .map_err(|e| AppError::InvalidInput(format!("换取授权令牌失败: {e}")))?;

    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        let code = extract_oauth_error_code(&body)
            .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
        return Err(AppError::InvalidInput(format!("换取授权令牌失败 ({code})")));
    }

    let parsed: serde_json::Value = serde_json::from_str(&body)?;
    let access_token = parsed
        .get("access_token")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| AppError::InvalidInput("授权响应缺少 access_token".to_owned()))?
        .to_owned();
    let id_token = parsed
        .get("id_token")
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned);
    let refresh_token = parsed
        .get("refresh_token")
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned);

    let id_claims = id_token
        .as_deref()
        .and_then(parse_jwt_claims)
        .unwrap_or_default();
    let access_claims = parse_jwt_claims(&access_token).unwrap_or_default();

    let email = id_claims
        .email
        .or(access_claims.email)
        .ok_or_else(|| AppError::InvalidInput("无法从授权令牌解析账号邮箱".to_owned()))?;

    Ok(CodexCredentialBlob {
        email,
        id_token,
        access_token,
        refresh_token,
        account_id: access_claims
            .chatgpt_account_id
            .or(id_claims.chatgpt_account_id),
        plan_type: access_claims
            .chatgpt_plan_type
            .or(id_claims.chatgpt_plan_type),
        last_refresh: Some(Utc::now().to_rfc3339()),
    })
}

fn generate_random_b64url(len: usize) -> String {
    let mut bytes = vec![0u8; len];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn pkce_s256(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

fn extract_oauth_error_code(body: &str) -> Option<String> {
    let val: serde_json::Value = serde_json::from_str(body).ok()?;
    val.get("error")
        .and_then(|e| {
            e.as_str()
                .or_else(|| e.get("code").and_then(serde_json::Value::as_str))
        })
        .or_else(|| val.get("code").and_then(serde_json::Value::as_str))
        .map(ToOwned::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_codex_callback_code_should_validate_state_and_extract_code() {
        let ok = parse_codex_callback_code(
            "http://localhost:1455/auth/callback?code=abc123&state=st_ok",
            "st_ok",
        )
        .unwrap();
        assert_eq!(ok, "abc123");

        assert!(parse_codex_callback_code(
            "http://localhost:1455/auth/callback?code=abc123&state=wrong",
            "st_ok",
        )
        .is_err());

        assert!(parse_codex_callback_code(
            "http://localhost:1455/auth/callback?error=access_denied&state=st_ok",
            "st_ok",
        )
        .is_err());
    }
}
