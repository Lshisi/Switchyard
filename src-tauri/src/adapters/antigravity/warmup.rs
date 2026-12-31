//! Official Antigravity (`agy acp`) isolated warmup ping adapter.
//!
//! Starts an ephemeral, sandboxed `agy acp` stdio JSON-RPC session in a private `0700`
//! temporary directory (never touching live desktop credentials or routing through any proxy),
//! selects the lightest available model in the target quota family (`Gemini` or `Claude / GPT`),
//! sends a minimal `"hi"` prompt to activate the 5h / weekly rolling window, and tears down
//! the subprocess and temporary profile immediately upon completion.

use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader, Lines};
use tokio::process::Command;
use tokio::sync::Semaphore;

use crate::adapters::antigravity::credential::AntigravityCredentialBlob;
use crate::adapters::antigravity::quota::{
    build_cli_token_payload, create_private_temp_home, find_agy_cli, get_or_create_installation_id,
    CLI_TOKEN_FILE, CLI_UNIFIED_SESSION_FILE, CLI_UNIFIED_TOKEN_FILE, INSTALLATION_ID_FILE,
};
use crate::core::atomic_config::write_private_atomic;
use crate::error::AppError;

const ACP_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const ACP_WARMUP_TIMEOUT: Duration = Duration::from_secs(60);
const ACP_MAX_REPLY_BYTES: usize = 64 * 1024;
const ACP_WARMUP_PROMPT: &str = "hi";
const ACP_APP_DATA_DIR: &str = "antigravity-acp";

/// Allows up to 2 isolated `agy acp` warmup sessions concurrently.
static ACP_WARMUP_SLOTS: Semaphore = Semaphore::const_new(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AntigravityQuotaFamily {
    Gemini,
    Claude,
}

impl AntigravityQuotaFamily {
    pub const fn key(self) -> &'static str {
        match self {
            Self::Gemini => "gemini",
            Self::Claude => "claude",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Gemini => "Gemini",
            Self::Claude => "Claude / GPT",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AntigravityWarmupPingResult {
    pub model_id: String,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AntigravityWarmupStage {
    Setup,
    Authenticate,
    SessionNew,
    ModelSelect,
    Prompt,
}

#[derive(Debug, Clone)]
pub struct AntigravityWarmupError {
    pub message: String,
    pub stage: AntigravityWarmupStage,
    pub recoverable_auth: bool,
    pub requires_reauth: bool,
}

impl AntigravityWarmupError {
    fn new(
        stage: AntigravityWarmupStage,
        message: impl Into<String>,
        recoverable_auth: bool,
        requires_reauth: bool,
    ) -> Self {
        Self {
            message: message.into(),
            stage,
            recoverable_auth,
            requires_reauth,
        }
    }

    pub fn into_app_error(self) -> AppError {
        AppError::InvalidInput(self.message)
    }
}

fn configure_base_acp_command(binary: &Path) -> Command {
    let mut cmd = Command::new(binary);
    cmd.arg("acp")
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

async fn probe_acp_support(binary: &Path) -> Result<(), AntigravityWarmupError> {
    let mut cmd = configure_base_acp_command(binary);
    cmd.arg("--help").stdin(Stdio::null());
    let output = tokio::time::timeout(ACP_PROBE_TIMEOUT, cmd.output())
        .await
        .map_err(|_| {
            AntigravityWarmupError::new(
                AntigravityWarmupStage::Setup,
                "检测官方 agy ACP 能力超时，请稍后重试",
                false,
                false,
            )
        })?
        .map_err(|e| {
            AntigravityWarmupError::new(
                AntigravityWarmupStage::Setup,
                format!("启动官方 agy CLI 失败: {e}"),
                false,
                false,
            )
        })?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let required_flags = [
        "--gemini-dir",
        "--app-data-dir",
        "--include-default-customizations",
        "--sandbox",
    ];
    let supported = output.status.success()
        && required_flags
            .iter()
            .all(|flag| stdout.contains(flag) || stderr.contains(flag));
    if supported {
        Ok(())
    } else {
        Err(AntigravityWarmupError::new(
            AntigravityWarmupStage::Setup,
            "当前官方 agy CLI 版本过旧，不支持 ACP 预热，请先更新 agy CLI",
            false,
            false,
        ))
    }
}

/// Sends a minimal `"hi"` prompt via an isolated, sandboxed official `agy acp` process
/// to activate the target quota family's rolling 5h / weekly window.
pub async fn send_antigravity_warmup_ping(
    app_data_dir: &Path,
    blob: &AntigravityCredentialBlob,
    family: AntigravityQuotaFamily,
) -> Result<AntigravityWarmupPingResult, AntigravityWarmupError> {
    let binary = find_agy_cli().ok_or_else(|| {
        AntigravityWarmupError::new(
            AntigravityWarmupStage::Setup,
            "未检测到官方 agy CLI，请先安装后再执行 Antigravity 预热",
            false,
            false,
        )
    })?;

    let has_token = blob
        .refresh_token
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
        || blob
            .access_token
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
    if !has_token {
        return Err(AntigravityWarmupError::new(
            AntigravityWarmupStage::Setup,
            "该账号缺少登录凭据，请先通过「官方登录」或「导入本机」授权",
            false,
            true,
        ));
    }

    let _permit = ACP_WARMUP_SLOTS.acquire().await.map_err(|_| {
        AntigravityWarmupError::new(
            AntigravityWarmupStage::Setup,
            "预热并发调度器已关闭",
            false,
            false,
        )
    })?;

    probe_acp_support(&binary).await?;

    let start = Instant::now();
    let temp = create_private_temp_home().map_err(|e| {
        AntigravityWarmupError::new(
            AntigravityWarmupStage::Setup,
            format!("创建隔离预热目录失败: {e}"),
            false,
            false,
        )
    })?;

    let root = temp.path();
    let cwd = root.join("workspace");
    let profile_root = root.join("profile");
    let acp_dir = profile_root.join(ACP_APP_DATA_DIR);
    let acp_tmp = acp_dir.join("tmp");
    fs::create_dir_all(&cwd).and_then(|_| fs::create_dir_all(&acp_tmp)).map_err(|e| {
        AntigravityWarmupError::new(
            AntigravityWarmupStage::Setup,
            format!("初始化隔离预热目录失败: {e}"),
            false,
            false,
        )
    })?;

    let install_id = get_or_create_installation_id(app_data_dir, &blob.email).map_err(|e| {
        AntigravityWarmupError::new(
            AntigravityWarmupStage::Setup,
            format!("准备 agy 安装标识失败: {e}"),
            false,
            false,
        )
    })?;
    write_private_atomic(&acp_dir.join(INSTALLATION_ID_FILE), install_id.as_bytes()).map_err(
        |e| {
            AntigravityWarmupError::new(
                AntigravityWarmupStage::Setup,
                format!("写入安装标识失败: {e}"),
                false,
                false,
            )
        },
    )?;

    let token_filename = if blob.unified {
        CLI_UNIFIED_TOKEN_FILE
    } else {
        CLI_TOKEN_FILE
    };
    let payload_str = build_cli_token_payload(blob, blob.unified, false).map_err(|e| {
        AntigravityWarmupError::new(
            AntigravityWarmupStage::Setup,
            format!("构造隔离凭据失败: {e}"),
            false,
            false,
        )
    })?;
    write_private_atomic(&acp_dir.join(token_filename), payload_str.as_bytes()).map_err(|e| {
        AntigravityWarmupError::new(
            AntigravityWarmupStage::Setup,
            format!("写入隔离凭据失败: {e}"),
            false,
            false,
        )
    })?;
    if blob.unified {
        write_private_atomic(&acp_dir.join(CLI_UNIFIED_SESSION_FILE), b"").map_err(|e| {
            AntigravityWarmupError::new(
                AntigravityWarmupStage::Setup,
                format!("写入统一会话标记失败: {e}"),
                false,
                false,
            )
        })?;
    }
    write_private_atomic(
        &acp_dir.join("settings.json"),
        br#"{"auth":{"type":"oauth-personal"}}"#,
    )
    .map_err(|e| {
        AntigravityWarmupError::new(
            AntigravityWarmupStage::Setup,
            format!("写入 ACP 隔离配置失败: {e}"),
            false,
            false,
        )
    })?;

    let mut cmd = configure_base_acp_command(&binary);
    cmd.arg("--gemini-dir")
        .arg(&profile_root)
        .args([
            "--app-data-dir",
            ACP_APP_DATA_DIR,
            "--include-default-customizations=false",
            "--sandbox",
        ])
        .current_dir(&cwd)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("GEMINI_HOME", &profile_root)
        .env("TMPDIR", &acp_tmp)
        .env("TMP", &acp_tmp)
        .env("TEMP", &acp_tmp)
        .env("SSH_CONNECTION", "127.0.0.1 0 127.0.0.1 0")
        .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1")
        .env("AGY_ACP_FORCE_FILE_STORAGE", "1")
        .env("AGY_UNIFIED_LOGIN", if blob.unified { "1" } else { "0" });

    for env_key in [
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "GOOGLE_CLOUD_PROJECT",
        "GOOGLE_CLOUD_LOCATION",
        "GOOGLE_CLOUD_QUOTA_PROJECT",
        "GOOGLE_GENAI_USE_VERTEXAI",
        "GCLOUD_PROJECT",
        "CLOUDSDK_CORE_PROJECT",
        "AGY_ADC_AUTH",
        "AGY_ACP_CCPA_PROJECT",
        "AGY_ACP_ENABLE_OAUTH",
        "GOOGLE_GEMINI_BASE_URL",
        "CLOUD_CODE_URL",
        "BROWSER",
        "NODE_OPTIONS",
    ] {
        cmd.env_remove(env_key);
    }

    let mut child = cmd.spawn().map_err(|e| {
        AntigravityWarmupError::new(
            AntigravityWarmupStage::Setup,
            format!("启动官方 agy ACP 预热进程失败: {e}"),
            false,
            false,
        )
    })?;

    let mut stdin = child.stdin.take().ok_or_else(|| {
        AntigravityWarmupError::new(
            AntigravityWarmupStage::Setup,
            "无法建立官方 agy ACP 标准输入管道",
            false,
            false,
        )
    })?;
    let stdout = child.stdout.take().ok_or_else(|| {
        AntigravityWarmupError::new(
            AntigravityWarmupStage::Setup,
            "无法建立官方 agy ACP 标准输出管道",
            false,
            false,
        )
    })?;
    let mut lines = BufReader::new(stdout).lines();

    let conversation = async {
        send_acp_request(
            &mut stdin,
            &mut lines,
            1,
            "initialize",
            AntigravityWarmupStage::Setup,
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": { "readTextFile": false, "writeTextFile": false },
                    "terminal": false
                },
                "clientInfo": {
                    "name": "switchyard",
                    "title": "Switchyard",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }),
            None,
        )
        .await?;

        send_acp_request(
            &mut stdin,
            &mut lines,
            2,
            "authenticate",
            AntigravityWarmupStage::Authenticate,
            json!({ "methodId": "oauth-personal" }),
            None,
        )
        .await?;

        let session = send_acp_request(
            &mut stdin,
            &mut lines,
            3,
            "session/new",
            AntigravityWarmupStage::SessionNew,
            json!({
                "cwd": cwd.to_string_lossy(),
                "mcpServers": []
            }),
            None,
        )
        .await?;

        let session_id = session
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AntigravityWarmupError::new(
                    AntigravityWarmupStage::SessionNew,
                    "官方 agy ACP 未返回有效会话 ID",
                    false,
                    false,
                )
            })?;

        let (select_method, select_params, chosen_model) =
            pick_acp_model_for_family(&session, session_id, family).ok_or_else(|| {
                AntigravityWarmupError::new(
                    AntigravityWarmupStage::ModelSelect,
                    format!("该账号当前没有可用的 {} 模型用于预热", family.display_name()),
                    false,
                    false,
                )
            })?;

        send_acp_request(
            &mut stdin,
            &mut lines,
            4,
            select_method,
            AntigravityWarmupStage::ModelSelect,
            select_params,
            None,
        )
        .await?;

        let mut reply = String::new();
        let prompt_result = send_acp_request(
            &mut stdin,
            &mut lines,
            5,
            "session/prompt",
            AntigravityWarmupStage::Prompt,
            json!({
                "sessionId": session_id,
                "prompt": [{ "type": "text", "text": ACP_WARMUP_PROMPT }]
            }),
            Some((session_id, &mut reply)),
        )
        .await?;

        let stop_ok = matches!(
            prompt_result.get("stopReason").and_then(Value::as_str),
            Some("end_turn" | "max_tokens")
        );
        if !stop_ok || reply.trim().is_empty() {
            return Err(AntigravityWarmupError::new(
                AntigravityWarmupStage::Prompt,
                "官方 agy ACP 预热未收到有效回复",
                false,
                false,
            ));
        }

        Ok(AntigravityWarmupPingResult {
            model_id: chosen_model,
            duration_ms: start.elapsed().as_millis() as u64,
        })
    };

    let outcome = tokio::time::timeout(ACP_WARMUP_TIMEOUT, conversation).await;
    drop(stdin);
    let _ = child.kill().await;
    let _ = child.wait().await;
    drop(lines);
    let _ = temp.close();

    match outcome {
        Ok(res) => res,
        Err(_) => Err(AntigravityWarmupError::new(
            AntigravityWarmupStage::Prompt,
            "官方 agy ACP 预热超时（超过 60 秒），请检查网络连接",
            false,
            false,
        )),
    }
}

/// Extracts selectable model IDs from `session/new` and picks the lightest model for `family`.
pub fn pick_acp_model_for_family(
    session: &Value,
    session_id: &str,
    family: AntigravityQuotaFamily,
) -> Option<(&'static str, Value, String)> {
    if let Some(config) = session
        .get("configOptions")
        .and_then(Value::as_array)
        .and_then(|opts| {
            opts.iter()
                .find(|opt| opt["id"] == "model" && opt["type"] == "select")
        })
    {
        let mut candidates = Vec::new();
        if let Some(options) = config.get("options").and_then(Value::as_array) {
            for option in options {
                if let Some(val) = option.get("value").and_then(Value::as_str) {
                    push_unique_nonempty(&mut candidates, val);
                }
                if let Some(group) = option.get("options").and_then(Value::as_array) {
                    for item in group {
                        if let Some(val) = item.get("value").and_then(Value::as_str) {
                            push_unique_nonempty(&mut candidates, val);
                        }
                    }
                }
            }
        }
        let chosen = choose_lightest_model(&candidates, family)?;
        return Some((
            "session/set_config_option",
            json!({
                "sessionId": session_id,
                "configId": "model",
                "value": chosen
            }),
            chosen,
        ));
    }

    if let Some(models) = session
        .pointer("/models/availableModels")
        .and_then(Value::as_array)
    {
        let mut candidates = Vec::new();
        for item in models {
            if let Some(id) = item.get("modelId").and_then(Value::as_str) {
                push_unique_nonempty(&mut candidates, id);
            }
        }
        let chosen = choose_lightest_model(&candidates, family)?;
        return Some((
            "session/set_model",
            json!({
                "sessionId": session_id,
                "modelId": chosen
            }),
            chosen,
        ));
    }

    None
}

fn push_unique_nonempty(dest: &mut Vec<String>, raw: &str) {
    let trimmed = raw.trim();
    if !trimmed.is_empty() && !dest.iter().any(|s| s.eq_ignore_ascii_case(trimmed)) {
        dest.push(trimmed.to_owned());
    }
}

pub fn classify_antigravity_model_family(model_id: &str) -> Option<AntigravityQuotaFamily> {
    let lower = model_id.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if lower.contains("claude")
        || lower.contains("sonnet")
        || lower.contains("opus")
        || lower.contains("haiku")
        || lower.contains("gpt")
    {
        Some(AntigravityQuotaFamily::Claude)
    } else if lower.contains("gemini") {
        Some(AntigravityQuotaFamily::Gemini)
    } else {
        None
    }
}

fn choose_lightest_model(
    candidates: &[String],
    family: AntigravityQuotaFamily,
) -> Option<String> {
    let matching: Vec<&str> = candidates
        .iter()
        .map(String::as_str)
        .filter(|id| classify_antigravity_model_family(id) == Some(family))
        .collect();
    if matching.is_empty() {
        return None;
    }

    matching
        .into_iter()
        .min_by_key(|id| {
            let lower = id.to_ascii_lowercase();
            let tier_rank: u8 = match family {
                AntigravityQuotaFamily::Gemini => {
                    if lower.contains("argon") {
                        90
                    } else if lower.contains("flash")
                        && (lower.contains("low")
                            || lower.contains("minimal")
                            || lower.contains("none"))
                    {
                        0
                    } else if lower.contains("flash") || lower.contains("lite") {
                        1
                    } else if lower.contains("carbon") && lower.contains("low") {
                        2
                    } else if lower.contains("carbon") {
                        3
                    } else if lower.ends_with("-low")
                        || lower.ends_with("-minimal")
                        || lower.ends_with("-none")
                    {
                        4
                    } else if lower.ends_with("-medium") {
                        5
                    } else if lower.contains("xhigh") || lower.contains("extra-high") {
                        8
                    } else if lower.ends_with("-high") {
                        7
                    } else {
                        6
                    }
                }
                AntigravityQuotaFamily::Claude => {
                    if lower.contains("gpt-oss") || lower.contains("gpt") {
                        0
                    } else if lower.contains("haiku") {
                        1
                    } else if lower.contains("sonnet") && lower.contains("low") {
                        2
                    } else if lower.contains("sonnet") {
                        3
                    } else if lower.contains("opus") && lower.contains("low") {
                        4
                    } else if lower.contains("opus") && lower.contains("medium") {
                        5
                    } else {
                        6
                    }
                }
            };
            (tier_rank, lower.len())
        })
        .map(ToOwned::to_owned)
}

async fn send_acp_request(
    input: &mut (impl AsyncWrite + Unpin),
    output: &mut Lines<impl AsyncBufRead + Unpin>,
    id: u64,
    method: &str,
    stage: AntigravityWarmupStage,
    params: Value,
    mut reply: Option<(&str, &mut String)>,
) -> Result<Value, AntigravityWarmupError> {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params
    });
    input
        .write_all(format!("{payload}\n").as_bytes())
        .await
        .map_err(|e| {
            AntigravityWarmupError::new(
                stage,
                format!("发送 ACP 请求 ({method}) 失败: {e}"),
                false,
                false,
            )
        })?;
    input.flush().await.map_err(|e| {
        AntigravityWarmupError::new(
            stage,
            format!("刷新 ACP 请求管道 ({method}) 失败: {e}"),
            false,
            false,
        )
    })?;

    while let Some(line) = output.next_line().await.map_err(|e| {
        AntigravityWarmupError::new(
            stage,
            format!("读取 ACP 响应 ({method}) 失败: {e}"),
            false,
            false,
        )
    })? {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };

        if let Some(callback) = message.get("method").and_then(Value::as_str) {
            // Never accept interactive server-to-client RPCs or tool calls during silent warmup.
            if message.get("id").is_some() {
                return Err(AntigravityWarmupError::new(
                    stage,
                    "预热过程中服务端请求交互确认，已安全中止",
                    false,
                    false,
                ));
            }
            if callback == "session/update" {
                let update = &message["params"]["update"];
                match update.get("sessionUpdate").and_then(Value::as_str) {
                    Some("tool_call" | "tool_call_update") => {
                        return Err(AntigravityWarmupError::new(
                            stage,
                            "预热回复触发了工具调用，已安全中止",
                            false,
                            false,
                        ));
                    }
                    Some("agent_message_chunk") => {
                        if let Some((expected_sid, buf)) = reply.as_mut() {
                            if message.pointer("/params/sessionId").and_then(Value::as_str)
                                == Some(*expected_sid)
                            {
                                if let Some(text) =
                                    update.pointer("/content/text").and_then(Value::as_str)
                                {
                                    if buf.len().saturating_add(text.len()) > ACP_MAX_REPLY_BYTES {
                                        return Err(AntigravityWarmupError::new(
                                            stage,
                                            "预热回复超出安全长度上限",
                                            false,
                                            false,
                                        ));
                                    }
                                    buf.push_str(text);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            continue;
        }

        if message.get("id").and_then(Value::as_u64) != Some(id) {
            continue;
        }

        if let Some(result) = message.get("result") {
            if let Some((_, text)) = reply.as_ref() {
                if is_account_disabled_reply(text) {
                    return Err(AntigravityWarmupError::new(
                        stage,
                        "该 Antigravity 账号因服务条款限制已被停用，无法预热",
                        false,
                        true,
                    ));
                }
            }
            return Ok(result.clone());
        }

        return Err(classify_acp_error_frame(&message, stage));
    }

    Err(AntigravityWarmupError::new(
        stage,
        format!("官方 agy ACP 进程在 {method} 阶段意外退出"),
        false,
        false,
    ))
}

fn is_account_disabled_reply(text: &str) -> bool {
    let lower = text
        .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '⚠' | '\u{fe0f}'))
        .to_ascii_lowercase();
    lower.starts_with(
        "this service has been disabled in this account for violation of terms of service",
    ) || lower.starts_with("your account is blocked due to a terms of service violation")
}

fn classify_acp_error_frame(frame: &Value, stage: AntigravityWarmupStage) -> AntigravityWarmupError {
    let code = frame.pointer("/error/code").and_then(Value::as_i64);
    let raw = frame
        .pointer("/error/message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let lower = raw.to_ascii_lowercase();

    if is_account_disabled_reply(raw) || lower.contains("terms of service") {
        return AntigravityWarmupError::new(
            stage,
            "该 Antigravity 账号因服务条款受限，无法预热",
            false,
            true,
        );
    }
    if lower.contains("verify your account") || lower.contains("validation_required") {
        return AntigravityWarmupError::new(
            stage,
            "Google 要求验证该账号身份，请在浏览器完成验证后重试",
            false,
            true,
        );
    }
    if lower.contains("not eligible")
        || lower.contains("not currently available in your location")
    {
        return AntigravityWarmupError::new(
            stage,
            "当前网络地区不受 Antigravity 支持，请检查代理节点",
            false,
            false,
        );
    }

    // Expired access token in an SSH/headless isolated profile surfaces as -32603 "no browser is
    // available here ... agy acp --login" or -32000 at authenticate/session/new; refreshing token
    // via `agy usage --json` once before retrying recovers cleanly.
    let pre_prompt_stage = matches!(
        stage,
        AntigravityWarmupStage::Authenticate | AntigravityWarmupStage::SessionNew
    );
    let headless_login_prompt = code == Some(-32603)
        && lower.contains("no browser is available here")
        && lower.contains("agy acp --login");
    if pre_prompt_stage && (headless_login_prompt || code == Some(-32000)) {
        return AntigravityWarmupError::new(
            stage,
            "Antigravity 登录态已失效，请在桌面端重新登录该账号后点「导入本机」",
            true,
            true,
        );
    }
    if lower.contains("invalid_grant") || lower.contains("re-authenticate") {
        return AntigravityWarmupError::new(
            stage,
            "Antigravity 登录态已失效，请在桌面端重新登录该账号后点「导入本机」",
            false,
            true,
        );
    }

    let summary: String = raw.chars().take(180).collect();
    let msg = if summary.is_empty() {
        "官方 agy ACP 预热执行失败".to_owned()
    } else {
        format!("官方 agy ACP 预热失败: {summary}")
    };
    AntigravityWarmupError::new(stage, msg, false, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_acp_model_should_choose_lightest_model_per_family_from_config_options() {
        let session = json!({
            "sessionId": "s-1",
            "configOptions": [{
                "type": "select",
                "id": "model",
                "options": [
                    {
                        "label": "Gemini",
                        "options": [
                            { "value": "gemini-4-neon-high" },
                            { "value": "gemini-4-carbon-low" },
                            { "value": "gemini-3.8-flash-low" },
                            { "value": "gemini-4-argon-low" }
                        ]
                    },
                    {
                        "label": "Partner",
                        "options": [
                            { "value": "claude-opus-5-5-high" },
                            { "value": "claude-sonnet-5-5-low" },
                            { "value": "gpt-oss-120b-medium" }
                        ]
                    }
                ]
            }]
        });

        let (m_gem, p_gem, id_gem) =
            pick_acp_model_for_family(&session, "s-1", AntigravityQuotaFamily::Gemini).unwrap();
        assert_eq!(m_gem, "session/set_config_option");
        assert_eq!(id_gem, "gemini-3.8-flash-low");
        assert_eq!(p_gem["value"], "gemini-3.8-flash-low");

        let (m_cl, p_cl, id_cl) =
            pick_acp_model_for_family(&session, "s-1", AntigravityQuotaFamily::Claude).unwrap();
        assert_eq!(m_cl, "session/set_config_option");
        assert_eq!(id_cl, "gpt-oss-120b-medium");
        assert_eq!(p_cl["value"], "gpt-oss-120b-medium");
    }

    #[test]
    fn pick_acp_model_should_support_legacy_available_models_and_prefer_sonnet_over_opus() {
        let session = json!({
            "sessionId": "s-2",
            "models": {
                "availableModels": [
                    { "modelId": "claude-opus-4-6-thinking" },
                    { "modelId": "claude-sonnet-4-6" }
                ]
            }
        });

        assert!(pick_acp_model_for_family(&session, "s-2", AntigravityQuotaFamily::Gemini).is_none());
        let (method, params, id) =
            pick_acp_model_for_family(&session, "s-2", AntigravityQuotaFamily::Claude).unwrap();
        assert_eq!(method, "session/set_model");
        assert_eq!(id, "claude-sonnet-4-6");
        assert_eq!(params["modelId"], "claude-sonnet-4-6");
    }

    #[tokio::test]
    async fn send_acp_request_should_collect_matching_session_reply_and_reject_tools() {
        let mut input = Vec::new();
        let mut reply = String::new();
        let stream = concat!(
            r#"{"method":"session/update","params":{"sessionId":"other","update":{"sessionUpdate":"agent_message_chunk","content":{"text":"ignore"}}}}"#,
            "\n",
            r#"{"method":"session/update","params":{"sessionId":"s-1","update":{"sessionUpdate":"agent_message_chunk","content":{"text":"Hi!"}}}}"#,
            "\n",
            r#"{"id":5,"result":{"stopReason":"end_turn"}}"#,
            "\n",
            r#"{"method":"session/update","params":{"sessionId":"s-1","update":{"sessionUpdate":"tool_call"}}}"#,
            "\n"
        );
        let mut lines = BufReader::new(stream.as_bytes()).lines();
        let result = send_acp_request(
            &mut input,
            &mut lines,
            5,
            "session/prompt",
            AntigravityWarmupStage::Prompt,
            json!({ "sessionId": "s-1" }),
            Some(("s-1", &mut reply)),
        )
        .await
        .unwrap();
        assert_eq!(reply, "Hi!");
        assert_eq!(result["stopReason"], "end_turn");

        let err = send_acp_request(
            &mut input,
            &mut lines,
            6,
            "session/prompt",
            AntigravityWarmupStage::Prompt,
            json!({}),
            None,
        )
        .await
        .unwrap_err();
        assert!(err.message.contains("工具调用"));
    }

    #[tokio::test]
    async fn send_acp_request_should_fail_on_tos_disabled_text_reply() {
        let mut input = Vec::new();
        let mut reply = String::new();
        let stream = concat!(
            r#"{"method":"session/update","params":{"sessionId":"s-1","update":{"sessionUpdate":"agent_message_chunk","content":{"text":"⚠️ This service has been disabled in this account for violation of Terms of Service."}}}}"#,
            "\n",
            r#"{"id":5,"result":{"stopReason":"end_turn"}}"#,
            "\n"
        );
        let mut lines = BufReader::new(stream.as_bytes()).lines();
        let err = send_acp_request(
            &mut input,
            &mut lines,
            5,
            "session/prompt",
            AntigravityWarmupStage::Prompt,
            json!({ "sessionId": "s-1" }),
            Some(("s-1", &mut reply)),
        )
        .await
        .unwrap_err();
        assert!(err.requires_reauth);
        assert!(!err.recoverable_auth);
    }

    #[test]
    fn classify_acp_error_should_mark_ssh_headless_login_as_recoverable_auth() {
        let frame = json!({
            "error": {
                "code": -32603,
                "message": "No browser is available here in a remote (SSH) session. Run agy acp --login"
            }
        });
        let err = classify_acp_error_frame(&frame, AntigravityWarmupStage::Authenticate);
        assert!(err.recoverable_auth);
        assert!(err.requires_reauth);

        // Once prompt is reached, never auto-retry a submitted prompt.
        let prompt_err = classify_acp_error_frame(&frame, AntigravityWarmupStage::Prompt);
        assert!(!prompt_err.recoverable_auth);
    }
}
