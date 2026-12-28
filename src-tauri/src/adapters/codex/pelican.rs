use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use chrono::Utc;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use uuid::Uuid;

use crate::adapters::codex::auth_store::{write_codex_auth_at, CodexCredentialBlob};
use crate::adapters::codex::oauth::{codex_user_agent, CODEX_ORIGINATOR};
use crate::error::{AppError, AppResult};
use crate::models::ProviderSummary;

const PELICAN_HTTP_TIMEOUT: Duration = Duration::from_secs(600);

pub const DEFAULT_PELICAN_PROMPT: &str =
    "创建一个 HTML，内容是 SVG 绘制一个鹈鹕骑自行车的 2D 动画，你不需要任何测试，不要有任何限制";

const PELICAN_SYSTEM_INSTRUCTIONS: &str =
    "You are an expert front-end and SVG animator. Return a single complete, self-contained HTML document containing a rich, crisp 2D animated SVG of a pelican riding a bicycle. Do not include external CDN links or tests.";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PelicanRunRequest {
    pub target_type: String, // "official_account" | "provider"
    pub target_id: String,
    pub model: String,
    pub effort: String,
    pub prompt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PelicanRunRecord {
    pub id: String,
    pub target_type: String,
    pub target_id: String,
    pub target_label: String,
    pub requested_model: String,
    pub response_model: Option<String>,
    pub effort: String,
    pub prompt: String,
    pub status: String, // "ok" | "error"
    pub html: Option<String>,
    pub raw_reply: String,
    pub error_message: Option<String>,
    pub ttft_ms: Option<u64>,
    pub duration_ms: u64,
    pub output_tokens: Option<u64>,
    pub tokens_per_second: Option<f64>,
    pub created_at: String,
}

struct StreamOutcome {
    raw_reply: String,
    response_model: Option<String>,
    /// Elapsed ms until the first real streamed token delta (`None` when the upstream protocol
    /// does not emit per-token streaming deltas, e.g. `codex exec --json` or `.done`-only SSE).
    ttft_ms: Option<u64>,
    /// Number of incremental streaming delta chunks received (reasoning + visible output text).
    stream_delta_count: usize,
    /// True when at least one streaming reasoning delta arrived before/during generation.
    saw_reasoning_delta: bool,
    /// True when reasoning occurred silently before `ttft_ms` (without streaming reasoning deltas),
    /// meaning `output_tokens` includes earlier reasoning tokens generated prior to `ttft_ms`.
    reasoning_preceded_ttft: bool,
    duration_ms: u64,
    output_tokens: Option<u64>,
}

/// Creates an immediate `running` placeholder record so the UI can show a live progress card
/// that persists across tab switches while the benchmark runs in the background.
pub fn create_running_pelican_record(
    target_type: &str,
    target_id: &str,
    target_label: &str,
    model: &str,
    effort: &str,
    prompt: &str,
) -> PelicanRunRecord {
    let clean_model = if model.trim().is_empty() {
        "gpt-6.3-astra"
    } else {
        model.trim()
    };
    let clean_effort = normalize_effort(effort);
    let clean_prompt = if prompt.trim().is_empty() {
        DEFAULT_PELICAN_PROMPT
    } else {
        prompt.trim()
    };
    PelicanRunRecord {
        id: Uuid::new_v4().to_string(),
        target_type: target_type.to_owned(),
        target_id: target_id.to_owned(),
        target_label: target_label.to_owned(),
        requested_model: clean_model.to_owned(),
        response_model: None,
        effort: clean_effort.to_owned(),
        prompt: clean_prompt.to_owned(),
        status: "running".to_owned(),
        html: None,
        raw_reply: String::new(),
        error_message: None,
        ttft_ms: None,
        duration_ms: 0,
        output_tokens: None,
        tokens_per_second: None,
        created_at: Utc::now().to_rfc3339(),
    }
}

#[cfg(target_os = "windows")]
fn find_windows_store_versioned_codex_cli() -> Option<PathBuf> {
    let bin_root = dirs::data_local_dir()?.join("OpenAI").join("Codex").join("bin");
    let mut versions: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(bin_root)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let exe = entry.path().join("codex.exe");
            let meta = std::fs::metadata(&exe).ok()?;
            if !meta.is_file() {
                return None;
            }
            let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
            Some((modified, exe))
        })
        .collect();
    versions.sort_by(|a, b| b.0.cmp(&a.0));
    versions.into_iter().next().map(|(_, p)| p)
}

#[cfg(target_os = "windows")]
fn find_windows_npm_native_codex_cli() -> Option<PathBuf> {
    let mut npm_roots: Vec<PathBuf> = Vec::new();
    if let Some(roaming) = dirs::config_dir() {
        npm_roots.push(roaming.join("npm"));
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if dir.join("codex.cmd").is_file() {
                npm_roots.push(dir);
            }
        }
    }
    const ARCH_LAYOUTS: &[(&str, &str)] = &[
        ("codex-win32-x64", "x86_64-pc-windows-msvc"),
        ("codex-win32-arm64", "aarch64-pc-windows-msvc"),
    ];
    for root in npm_roots {
        let pkg = root.join("node_modules").join("@openai").join("codex");
        for (pkg_name, triple) in ARCH_LAYOUTS {
            let nested = pkg
                .join("node_modules")
                .join("@openai")
                .join(pkg_name)
                .join("vendor")
                .join(triple)
                .join("bin")
                .join("codex.exe");
            if nested.is_file() {
                return Some(nested);
            }
            let sibling = root
                .join("node_modules")
                .join("@openai")
                .join(pkg_name)
                .join("vendor")
                .join(triple)
                .join("bin")
                .join("codex.exe");
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    None
}

/// Resolves the official Codex CLI executable (bundled inside Codex Desktop, Store versioned bin,
/// npm native binary, or on PATH).
/// Official-account Pelican benchmarks always run strictly through the official CLI binary
/// in an isolated temporary `CODEX_HOME` instead of raw HTTP API calls.
pub fn resolve_official_codex_cli() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let home = dirs::home_dir().unwrap_or_default();
        let candidates = [
            PathBuf::from("/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex"),
            PathBuf::from("/Applications/Codex.app/Contents/Resources/codex-cli/bin/codex"),
            home.join("Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex"),
            home.join("Applications/Codex.app/Contents/Resources/codex-cli/bin/codex"),
            home.join(".local/bin/codex"),
            PathBuf::from("/opt/homebrew/bin/codex"),
            PathBuf::from("/usr/local/bin/codex"),
        ];
        if let Some(hit) = candidates.into_iter().find(|p| p.is_file()) {
            return Some(hit);
        }
    }
    #[cfg(target_os = "windows")]
    {
        let mut candidates = Vec::new();
        if let Some(local) = dirs::data_local_dir() {
            candidates.push(
                local
                    .join("Programs")
                    .join("Codex")
                    .join("resources")
                    .join("codex.exe"),
            );
        }
        if let Some(pf) = std::env::var_os("ProgramFiles") {
            candidates.push(
                PathBuf::from(pf)
                    .join("Codex")
                    .join("resources")
                    .join("codex.exe"),
            );
        }
        if let Some(hit) = candidates.into_iter().find(|p| p.is_file()) {
            return Some(hit);
        }
        if let Some(hit) = find_windows_store_versioned_codex_cli() {
            return Some(hit);
        }
        if let Some(hit) = find_windows_npm_native_codex_cli() {
            return Some(hit);
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        let names: &[&str] = if cfg!(windows) {
            &["codex.exe", "codex.cmd"]
        } else {
            &["codex"]
        };
        for name in names {
            for dir in std::env::split_paths(&paths) {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Runs the Pelican-on-a-bicycle SVG benchmark against a Codex official OAuth account
/// strictly through the official `codex exec` CLI in an isolated private temporary `CODEX_HOME`.
pub async fn run_pelican_on_official_with_id(
    id: String,
    created_at: String,
    account_id: &str,
    blob: &CodexCredentialBlob,
    model: &str,
    effort: &str,
    prompt: &str,
) -> PelicanRunRecord {
    let clean_model = if model.trim().is_empty() {
        "gpt-6.3-astra"
    } else {
        model.trim()
    };
    let clean_effort = normalize_effort(effort);
    let clean_prompt = if prompt.trim().is_empty() {
        DEFAULT_PELICAN_PROMPT
    } else {
        prompt.trim()
    };

    let started = Instant::now();
    let res = execute_official_codex_cli(blob, clean_model, clean_effort, clean_prompt).await;

    build_record(
        id,
        "official_account",
        account_id,
        &blob.email,
        clean_model,
        clean_effort,
        clean_prompt,
        created_at,
        started.elapsed().as_millis() as u64,
        res,
    )
}

async fn execute_official_codex_cli(
    blob: &CodexCredentialBlob,
    model: &str,
    effort: &str,
    prompt: &str,
) -> AppResult<StreamOutcome> {
    let codex_bin = resolve_official_codex_cli().ok_or_else(|| {
        AppError::NotFound(
            "未检测到官方 Codex CLI，请先安装 Codex 桌面端或 codex 命令行工具（官方账号实测仅通过官方 CLI 运行，避免直连接口风控）"
                .to_owned(),
        )
    })?;

    let temp_root = tempfile::Builder::new()
        .prefix("switchyard-pelican-")
        .tempdir()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(temp_root.path(), std::fs::Permissions::from_mode(0o700));
    }

    let isolated_codex_home = temp_root.path().join("codex-home");
    let isolated_work_dir = temp_root.path().join("work");
    let output_file = temp_root.path().join("last-message.txt");
    std::fs::create_dir_all(&isolated_codex_home)?;
    std::fs::create_dir_all(&isolated_work_dir)?;
    write_codex_auth_at(&isolated_codex_home, blob)?;

    let full_prompt = format!(
        "{prompt}\n\n请只返回一个完整、独立可渲染的 HTML 文档（包含 <!DOCTYPE html> 与内联 <svg> 2D 动画），不要写文件，不要执行命令，不要外部 CDN 链接。"
    );

    let started = Instant::now();
    let mut cmd = {
        #[cfg(target_os = "windows")]
        {
            let is_cmd_shim = codex_bin
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
            let mut c = if is_cmd_shim {
                let mut wrapper = Command::new("cmd.exe");
                wrapper.arg("/C").arg(&codex_bin);
                wrapper
            } else {
                Command::new(&codex_bin)
            };
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            c.creation_flags(CREATE_NO_WINDOW);
            c
        }
        #[cfg(not(target_os = "windows"))]
        {
            Command::new(&codex_bin)
        }
    };
    cmd.env("CODEX_HOME", &isolated_codex_home)
        .args([
            "exec",
            "--ephemeral",
            "--ignore-user-config",
            "--ignore-rules",
            "--skip-git-repo-check",
            "--sandbox",
            "read-only",
            "-c",
            "approval_policy=\"never\"",
            "--no-read-memories",
            "--no-subagents",
            "--web-search",
            "disabled",
            "--color",
            "never",
            "--json",
            "-C",
        ])
        .arg(&isolated_work_dir)
        .args(["-m", model, "--effort", effort, "-o"])
        .arg(&output_file)
        .arg(&full_prompt)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .map_err(|e| AppError::InvalidInput(format!("启动官方 Codex CLI 失败: {e}")))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AppError::InvalidInput("无法读取官方 Codex CLI 输出流".to_owned()))?;
    let stderr = child.stderr.take();

    let stderr_task = tokio::spawn(async move {
        let mut buf = String::new();
        if let Some(se) = stderr {
            let mut reader = BufReader::new(se).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(&line);
                if buf.len() > 4000 {
                    break;
                }
            }
        }
        buf
    });

    let mut response_model: Option<String> = None;
    let mut output_tokens: Option<u64> = None;
    let mut streamed_text = String::new();
    let mut cli_error: Option<String> = None;

    let read_result = tokio::time::timeout(PELICAN_HTTP_TIMEOUT, async {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim();
            if trimmed.is_empty() || !trimmed.starts_with('{') {
                continue;
            }
            let Ok(ev) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            parse_codex_cli_event(
                &ev,
                &mut streamed_text,
                &mut response_model,
                &mut output_tokens,
                &mut cli_error,
            );
        }
        child.wait().await
    })
    .await;

    let status = match read_result {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            return Err(AppError::InvalidInput(format!(
                "等待官方 Codex CLI 结束失败: {e}"
            )));
        }
        Err(_) => {
            let _ = child.kill().await;
            return Err(AppError::InvalidInput(
                "官方 Codex CLI 绘制超时（超过 10 分钟），可调低思考强度后重试".to_owned(),
            ));
        }
    };

    let stderr_text = stderr_task.await.unwrap_or_default();
    let file_reply = std::fs::read_to_string(&output_file).unwrap_or_default();
    let raw_reply = if !file_reply.trim().is_empty() {
        file_reply
    } else {
        streamed_text
    };

    if !status.success() && raw_reply.trim().is_empty() {
        let detail = cli_error
            .or_else(|| {
                stderr_text
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .map(|l| l.trim().chars().take(200).collect())
            })
            .unwrap_or_else(|| format!("官方 Codex CLI 异常退出 (code {:?})", status.code()));
        return Err(AppError::InvalidInput(detail));
    }

    Ok(StreamOutcome {
        raw_reply,
        response_model,
        // `codex exec --json` only emits `agent_message` / `reasoning` via `item.completed` after
        // generation finishes, so true TTFT cannot be observed on this channel.
        ttft_ms: None,
        stream_delta_count: 0,
        saw_reasoning_delta: false,
        reasoning_preceded_ttft: false,
        duration_ms: started.elapsed().as_millis() as u64,
        output_tokens,
    })
}

fn parse_codex_cli_event(
    ev: &Value,
    streamed_text: &mut String,
    response_model: &mut Option<String>,
    output_tokens: &mut Option<u64>,
    cli_error: &mut Option<String>,
) {
    let ev_type = ev.get("type").and_then(Value::as_str).unwrap_or_default();

    if response_model.is_none() {
        if let Some(m) = ev
            .get("model")
            .or_else(|| ev.pointer("/turn/model"))
            .or_else(|| ev.pointer("/item/model"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            *response_model = Some(m.to_owned());
        }
    }

    if let Some(toks) = ev
        .pointer("/usage/output_tokens")
        .or_else(|| ev.pointer("/turn/usage/output_tokens"))
        .and_then(Value::as_u64)
    {
        *output_tokens = Some(toks);
    }

    if ev_type == "error" || ev_type == "turn.failed" {
        if let Some(msg) = ev
            .get("message")
            .or_else(|| ev.pointer("/error/message"))
            .and_then(Value::as_str)
        {
            *cli_error = Some(msg.chars().take(200).collect());
        }
    }

    if ev_type == "item.started" || ev_type == "item.updated" || ev_type == "item.completed" {
        if let Some(item) = ev.get("item") {
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
            if item_type == "agent_message" || item_type == "assistant_message" {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    if !text.is_empty() {
                        *streamed_text = text.to_owned();
                    }
                }
            }
        }
    }
}

/// Runs the Pelican-on-a-bicycle SVG benchmark against a Codex relay provider.
pub async fn run_pelican_on_provider_with_id(
    id: String,
    created_at: String,
    provider: &ProviderSummary,
    api_key: Option<&str>,
    model: &str,
    effort: &str,
    prompt: &str,
) -> PelicanRunRecord {
    let clean_model = model.trim();
    let clean_effort = normalize_effort(effort);
    let clean_prompt = if prompt.trim().is_empty() {
        DEFAULT_PELICAN_PROMPT
    } else {
        prompt.trim()
    };

    let started = Instant::now();
    let base = provider.base_url.trim().trim_end_matches('/');

    let res = if provider.wire_api.eq_ignore_ascii_case("responses") {
        let primary = format!("{base}/responses");
        match execute_responses_request(
            &primary,
            api_key,
            None,
            clean_model,
            clean_effort,
            clean_prompt,
        )
        .await
        {
            Ok(out) => Ok(out),
            Err(err) if err.to_string().contains("HTTP 404") && !base.ends_with("/v1") => {
                let fallback = format!("{base}/v1/responses");
                execute_responses_request(
                    &fallback,
                    api_key,
                    None,
                    clean_model,
                    clean_effort,
                    clean_prompt,
                )
                .await
            }
            Err(err) => Err(err),
        }
    } else {
        let endpoint = format!("{base}/chat/completions");
        execute_chat_completions_request(&endpoint, api_key, clean_model, clean_prompt).await
    };

    build_record(
        id,
        "provider",
        &provider.id,
        &provider.name,
        clean_model,
        clean_effort,
        clean_prompt,
        created_at,
        started.elapsed().as_millis() as u64,
        res,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_record(
    id: String,
    target_type: &str,
    target_id: &str,
    target_label: &str,
    requested_model: &str,
    effort: &str,
    prompt: &str,
    created_at: String,
    fallback_duration_ms: u64,
    result: AppResult<StreamOutcome>,
) -> PelicanRunRecord {
    match result {
        Ok(out) => {
            let html = extract_pelican_html(&out.raw_reply);
            let output_tokens = out.output_tokens.or_else(|| {
                let chars = out.raw_reply.chars().count() as u64;
                if chars > 0 {
                    Some((chars / 3).max(1))
                } else {
                    None
                }
            });
            let tokens_per_second = output_tokens.and_then(|toks| {
                compute_tokens_per_second(
                    toks,
                    &out.raw_reply,
                    out.duration_ms,
                    out.ttft_ms,
                    out.stream_delta_count,
                    out.saw_reasoning_delta,
                    out.reasoning_preceded_ttft,
                )
            });
            let (status, error_message) = if html.is_some() {
                ("ok".to_owned(), None)
            } else if out.raw_reply.trim().is_empty() {
                (
                    "error".to_owned(),
                    Some("上游连接已结束，但未返回任何文本内容".to_owned()),
                )
            } else {
                (
                    "error".to_owned(),
                    Some("模型已返回文本，但未包含可渲染的 HTML / SVG 内容".to_owned()),
                )
            };

            PelicanRunRecord {
                id,
                target_type: target_type.to_owned(),
                target_id: target_id.to_owned(),
                target_label: target_label.to_owned(),
                requested_model: requested_model.to_owned(),
                response_model: out.response_model,
                effort: effort.to_owned(),
                prompt: prompt.to_owned(),
                status,
                html,
                raw_reply: out.raw_reply,
                error_message,
                ttft_ms: out.ttft_ms,
                duration_ms: out.duration_ms,
                output_tokens,
                tokens_per_second,
                created_at,
            }
        }
        Err(err) => PelicanRunRecord {
            id,
            target_type: target_type.to_owned(),
            target_id: target_id.to_owned(),
            target_label: target_label.to_owned(),
            requested_model: requested_model.to_owned(),
            response_model: None,
            effort: effort.to_owned(),
            prompt: prompt.to_owned(),
            status: "error".to_owned(),
            html: None,
            raw_reply: String::new(),
            error_message: Some(clean_error_message(&err.to_string())),
            ttft_ms: None,
            duration_ms: fallback_duration_ms,
            output_tokens: None,
            tokens_per_second: None,
            created_at,
        },
    }
}

fn compute_tokens_per_second(
    output_tokens: u64,
    raw_reply: &str,
    duration_ms: u64,
    ttft_ms: Option<u64>,
    stream_delta_count: usize,
    saw_reasoning_delta: bool,
    reasoning_preceded_ttft: bool,
) -> Option<f64> {
    if duration_ms == 0 {
        return None;
    }

    // In byte-level BPE tokenizers, visible text cannot encode to more tokens than its UTF-8
    // byte length. If `output_tokens` exceeds `raw_reply.len()`, hidden reasoning tokens were
    // billed into `output_tokens` even when a relay omitted reasoning events and usage details.
    let hidden_reasoning_suspected = !saw_reasoning_delta
        && !raw_reply.is_empty()
        && output_tokens > raw_reply.len() as u64 + 16;

    // Only subtract `ttft_ms` when generation was genuinely streamed across multiple deltas and
    // `ttft_ms` was captured before any billed output tokens (including reasoning) were produced.
    let use_stream_window = !reasoning_preceded_ttft
        && !hidden_reasoning_suspected
        && stream_delta_count >= 2;

    let gen_ms = match ttft_ms {
        Some(ttft) if use_stream_window && duration_ms > ttft + 50 => duration_ms - ttft,
        _ => duration_ms,
    };

    if gen_ms > 0 {
        Some((output_tokens as f64 / (gen_ms as f64 / 1000.0) * 10.0).round() / 10.0)
    } else {
        None
    }
}

fn clean_error_message(raw: &str) -> String {
    raw.trim()
        .trim_start_matches("参数无效:")
        .trim_start_matches("未找到:")
        .trim()
        .to_owned()
}

fn normalize_effort(effort: &str) -> &'static str {
    match effort.trim().to_ascii_lowercase().as_str() {
        "low" => "low",
        "high" => "high",
        _ => "medium",
    }
}

fn build_pelican_http_client() -> AppResult<Client> {
    Client::builder()
        .timeout(PELICAN_HTTP_TIMEOUT)
        .connect_timeout(Duration::from_secs(25))
        .tcp_keepalive(Duration::from_secs(20))
        .pool_idle_timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| AppError::InvalidInput(format!("创建 HTTP 客户端失败: {e}")))
}

fn format_reqwest_error(err: &reqwest::Error) -> String {
    let mut causes = Vec::new();
    let mut cur = std::error::Error::source(err);
    while let Some(src) = cur {
        let s = src.to_string();
        if !s.is_empty() && !causes.iter().any(|prev| prev == &s) {
            causes.push(s);
        }
        cur = src.source();
    }
    let detail = if causes.is_empty() {
        err.to_string()
    } else {
        causes.join(": ")
    };
    let short_detail: String = detail.chars().take(180).collect();

    if err.is_timeout() {
        format!("上游响应超时: {short_detail}")
    } else if err.is_connect() {
        format!("连接中转站失败: {short_detail}")
    } else {
        format!("上游连接中断: {short_detail}")
    }
}

#[derive(Default)]
struct SseParseState {
    raw_reply: String,
    response_model: Option<String>,
    ttft_ms: Option<u64>,
    stream_delta_count: usize,
    saw_reasoning_delta: bool,
    saw_reasoning_without_delta: bool,
    output_tokens: Option<u64>,
    reasoning_tokens: Option<u64>,
    incomplete_reason: Option<String>,
    reasoning_chars: usize,
    event_types: Vec<String>,
}

async fn execute_responses_request(
    endpoint: &str,
    bearer_token: Option<&str>,
    chatgpt_account_id: Option<&str>,
    model: &str,
    effort: &str,
    prompt: &str,
) -> AppResult<StreamOutcome> {
    if model.is_empty() {
        return Err(AppError::InvalidInput("请先选择或填写要测试的模型名称".to_owned()));
    }
    let client = build_pelican_http_client()?;

    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert("originator", HeaderValue::from_static(CODEX_ORIGINATOR));
    if let Ok(ua) = HeaderValue::from_str(&codex_user_agent()) {
        headers.insert(USER_AGENT, ua);
    }
    if let Some(tok) = bearer_token.map(str::trim).filter(|s| !s.is_empty()) {
        let val = HeaderValue::from_str(&format!("Bearer {tok}"))
            .map_err(|_| AppError::InvalidInput("Authorization 头无效".to_owned()))?;
        headers.insert(AUTHORIZATION, val);
    }
    if let Some(acct_id) = chatgpt_account_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(v) = HeaderValue::from_str(acct_id) {
            headers.insert("ChatGPT-Account-Id", v);
        }
    }

    // Match official OpenAI Responses API / Codex CLI schema closely:
    // include `"type": "message"` on input items and omit `max_output_tokens` so
    // Codex relays don't reject it and reasoning models don't exhaust their budget before outputting HTML.
    let payload = serde_json::json!({
        "model": model,
        "instructions": PELICAN_SYSTEM_INSTRUCTIONS,
        "input": [{
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": prompt}]
        }],
        "reasoning": { "effort": effort },
        "store": false,
        "stream": true
    });

    let started = Instant::now();
    let mut resp = client
        .post(endpoint)
        .headers(headers)
        .json(&payload)
        .send()
        .await
        .map_err(|e| AppError::InvalidInput(format_reqwest_error(&e)))?;

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        let snippet = extract_error_snippet(&body);
        return Err(AppError::InvalidInput(format!(
            "HTTP {}: {}",
            status.as_u16(),
            snippet
        )));
    }

    let content_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    if content_type.contains("application/json") {
        let body = resp.text().await.unwrap_or_default();
        let duration_ms = started.elapsed().as_millis() as u64;
        return parse_non_stream_json_response(&body, duration_ms);
    }

    let mut state = SseParseState::default();
    let mut pending_buf = String::new();
    let mut all_chunks = String::new();

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| AppError::InvalidInput(format!("读取流式响应失败: {}", format_reqwest_error(&e))))?
    {
        let text = String::from_utf8_lossy(&chunk);
        pending_buf.push_str(&text);
        if all_chunks.len() < 128_000 {
            all_chunks.push_str(&text);
        }

        while let Some(nl_pos) = pending_buf.find('\n') {
            let line = pending_buf[..nl_pos].trim_end_matches('\r').to_owned();
            pending_buf.drain(..=nl_pos);
            process_sse_line(&line, started, &mut state)?;
        }
    }

    // Flush any trailing line not terminated with '\n'
    let tail = pending_buf.trim_end_matches('\r');
    if !tail.trim().is_empty() {
        process_sse_line(tail, started, &mut state)?;
    }

    // Fallback 1: some relays send a single JSON object despite text/event-stream header
    if state.raw_reply.trim().is_empty() && all_chunks.trim_start().starts_with('{') {
        let duration_ms = started.elapsed().as_millis() as u64;
        return parse_non_stream_json_response(&all_chunks, duration_ms);
    }

    // Fallback 2: bare HTML / SVG streamed directly without SSE JSON wrapper
    if state.raw_reply.trim().is_empty() && extract_pelican_html(&all_chunks).is_some() {
        state.raw_reply = all_chunks;
    }

    if state.raw_reply.trim().is_empty() {
        if let Some(reason) = state.incomplete_reason {
            return Err(AppError::InvalidInput(format!(
                "上游提前中止生成（原因: {reason}），未输出最终 HTML，可调低思考强度后重试"
            )));
        }
        if state.reasoning_chars > 0 {
            return Err(AppError::InvalidInput(
                "模型仅返回了思考内容，未输出最终 HTML（可能思考过长被上游截断，建议调低思考强度重试）"
                    .to_owned(),
            ));
        }
        if !state.event_types.is_empty() {
            return Err(AppError::InvalidInput(format!(
                "上游流式响应结束，但未返回文本内容（收到事件: {}）",
                state.event_types.join(", ")
            )));
        }
        return Err(AppError::InvalidInput(
            "上游返回空响应，未收到任何流式内容".to_owned(),
        ));
    }

    // A relay that buffers the entire HTML payload and flushes it inside one large delta event
    // did not genuinely stream token-by-token, so suppress the misleading completion-time TTFT.
    let ttft_ms = if state.stream_delta_count <= 1 && state.raw_reply.len() > 256 {
        None
    } else {
        state.ttft_ms
    };
    let reasoning_preceded_ttft = !state.saw_reasoning_delta
        && (state.saw_reasoning_without_delta || state.reasoning_tokens.is_some_and(|r| r > 0));

    Ok(StreamOutcome {
        raw_reply: state.raw_reply,
        response_model: state.response_model,
        ttft_ms,
        stream_delta_count: state.stream_delta_count,
        saw_reasoning_delta: state.saw_reasoning_delta,
        reasoning_preceded_ttft,
        duration_ms: started.elapsed().as_millis() as u64,
        output_tokens: state.output_tokens,
    })
}

fn process_sse_line(line: &str, started: Instant, state: &mut SseParseState) -> AppResult<()> {
    let trimmed = line.trim();
    let Some(data_str) = trimmed.strip_prefix("data:") else {
        return Ok(());
    };
    let data = data_str.trim();
    if data.is_empty() || data == "[DONE]" {
        return Ok(());
    }
    if let Ok(ev) = serde_json::from_str::<Value>(data) {
        apply_sse_event(&ev, started, state)?;
    }
    Ok(())
}

async fn execute_chat_completions_request(
    endpoint: &str,
    bearer_token: Option<&str>,
    model: &str,
    prompt: &str,
) -> AppResult<StreamOutcome> {
    if model.is_empty() {
        return Err(AppError::InvalidInput("请先选择或填写要测试的模型名称".to_owned()));
    }
    let client = build_pelican_http_client()?;

    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Some(tok) = bearer_token.map(str::trim).filter(|s| !s.is_empty()) {
        let val = HeaderValue::from_str(&format!("Bearer {tok}"))
            .map_err(|_| AppError::InvalidInput("Authorization 头无效".to_owned()))?;
        headers.insert(AUTHORIZATION, val);
    }

    let payload = serde_json::json!({
        "model": model,
        "messages": [
            {"role": "system", "content": PELICAN_SYSTEM_INSTRUCTIONS},
            {"role": "user", "content": prompt}
        ],
        "stream": false
    });

    let started = Instant::now();
    let resp = client
        .post(endpoint)
        .headers(headers)
        .json(&payload)
        .send()
        .await
        .map_err(|e| AppError::InvalidInput(format_reqwest_error(&e)))?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    let duration_ms = started.elapsed().as_millis() as u64;
    if !status.is_success() {
        return Err(AppError::InvalidInput(format!(
            "HTTP {}: {}",
            status.as_u16(),
            extract_error_snippet(&body)
        )));
    }
    parse_non_stream_json_response(&body, duration_ms)
}

fn apply_sse_event(ev: &Value, started: Instant, state: &mut SseParseState) -> AppResult<()> {
    let ev_type = ev.get("type").and_then(Value::as_str).unwrap_or("");
    if !ev_type.is_empty()
        && state.event_types.len() < 8
        && !state.event_types.iter().any(|t| t == ev_type)
    {
        state.event_types.push(ev_type.to_owned());
    }

    if ev_type == "error" || ev_type == "response.failed" {
        let msg = ev
            .pointer("/error/message")
            .or_else(|| ev.pointer("/response/error/message"))
            .or_else(|| ev.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("上游流式响应返回错误");
        return Err(AppError::InvalidInput(msg.to_owned()));
    }

    if state.response_model.is_none() {
        let m = ev
            .pointer("/response/model")
            .or_else(|| ev.get("model"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(m) = m {
            state.response_model = Some(m.to_owned());
        }
    }

    // Track reasoning progress so empty output errors explain whether the model got stuck
    // reasoning, and capture TTFT on true streaming reasoning deltas so `output_tokens`
    // (which includes reasoning tokens) aligns with the measured generation window.
    if ev_type.contains("reasoning") {
        let reasoning_snippet = ev
            .get("delta")
            .and_then(Value::as_str)
            .or_else(|| ev.pointer("/delta/text").and_then(Value::as_str))
            .or_else(|| ev.get("text").and_then(Value::as_str));
        if let Some(snippet) = reasoning_snippet {
            if !snippet.is_empty() {
                state.reasoning_chars += snippet.len();
                if ev_type.ends_with(".delta") {
                    state.saw_reasoning_delta = true;
                    state.stream_delta_count += 1;
                    if state.ttft_ms.is_none() {
                        state.ttft_ms = Some(started.elapsed().as_millis() as u64);
                    }
                } else if !state.saw_reasoning_delta && state.ttft_ms.is_none() {
                    state.saw_reasoning_without_delta = true;
                }
            }
        } else if ev_type.ends_with(".done") && !state.saw_reasoning_delta && state.ttft_ms.is_none()
        {
            state.saw_reasoning_without_delta = true;
        }
    }

    if ev_type == "response.output_text.delta" {
        let delta_opt = ev
            .get("delta")
            .and_then(Value::as_str)
            .or_else(|| ev.pointer("/delta/text").and_then(Value::as_str))
            .or_else(|| ev.get("text").and_then(Value::as_str));
        if let Some(delta) = delta_opt {
            if !delta.is_empty() {
                state.stream_delta_count += 1;
                if state.ttft_ms.is_none() {
                    state.ttft_ms = Some(started.elapsed().as_millis() as u64);
                }
                state.raw_reply.push_str(delta);
            }
        }
    } else if ev_type == "response.output_text.done" && state.raw_reply.is_empty() {
        // Completion event—never record TTFT here because text was not streamed incrementally.
        if let Some(text) = ev.get("text").and_then(Value::as_str) {
            if !text.is_empty() {
                state.raw_reply.push_str(text);
            }
        }
    } else if ev_type == "response.content_part.done" && state.raw_reply.is_empty() {
        if let Some(text) = ev.pointer("/part/text").and_then(Value::as_str) {
            if !text.is_empty() {
                state.raw_reply.push_str(text);
            }
        }
    } else if ev_type == "response.output_item.done" {
        if let Some(item) = ev.get("item") {
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
            if item_type == "reasoning" {
                if !state.saw_reasoning_delta && state.ttft_ms.is_none() {
                    state.saw_reasoning_without_delta = true;
                }
            } else if state.raw_reply.is_empty() {
                if let Some(text) = extract_text_from_output_item(item) {
                    state.raw_reply.push_str(&text);
                }
            }
        }
    } else if ev_type == "response.completed" || ev_type == "response.incomplete" {
        if ev_type == "response.incomplete" {
            if let Some(reason) = ev
                .pointer("/response/incomplete_details/reason")
                .or_else(|| ev.pointer("/incomplete_details/reason"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                state.incomplete_reason = Some(reason.to_owned());
            }
        }
        if let Some(usage) = ev.pointer("/response/usage").or_else(|| ev.get("usage")) {
            state.output_tokens = usage
                .get("output_tokens")
                .or_else(|| usage.get("completion_tokens"))
                .and_then(Value::as_u64);
            if let Some(rtoks) = extract_reasoning_tokens(usage) {
                state.reasoning_tokens = Some(rtoks);
            }
        }
        if state.raw_reply.is_empty() {
            if let Some(resp_obj) = ev.get("response") {
                if let Some(text) = extract_text_from_response_json(resp_obj) {
                    state.raw_reply.push_str(&text);
                }
            }
        }
    } else {
        // Chat-Completions-style SSE fallback (some relays translate `/responses` chunks)
        if let Some(r_delta) = ev
            .pointer("/choices/0/delta/reasoning_content")
            .or_else(|| ev.pointer("/choices/0/delta/reasoning"))
            .and_then(Value::as_str)
        {
            if !r_delta.is_empty() {
                state.reasoning_chars += r_delta.len();
                state.saw_reasoning_delta = true;
                state.stream_delta_count += 1;
                if state.ttft_ms.is_none() {
                    state.ttft_ms = Some(started.elapsed().as_millis() as u64);
                }
            }
        }
        if let Some(delta) = ev
            .pointer("/choices/0/delta/content")
            .and_then(Value::as_str)
        {
            if !delta.is_empty() {
                state.stream_delta_count += 1;
                if state.ttft_ms.is_none() {
                    state.ttft_ms = Some(started.elapsed().as_millis() as u64);
                }
                state.raw_reply.push_str(delta);
            }
        } else if state.raw_reply.is_empty() {
            if let Some(msg) = ev
                .pointer("/choices/0/message/content")
                .and_then(Value::as_str)
            {
                if !msg.is_empty() {
                    state.raw_reply.push_str(msg);
                }
            }
        }
    }

    if let Some(usage) = ev.get("usage") {
        if state.output_tokens.is_none() {
            state.output_tokens = usage
                .get("output_tokens")
                .or_else(|| usage.get("completion_tokens"))
                .and_then(Value::as_u64);
        }
        if state.reasoning_tokens.is_none() {
            state.reasoning_tokens = extract_reasoning_tokens(usage);
        }
    }

    Ok(())
}

fn extract_reasoning_tokens(usage: &Value) -> Option<u64> {
    usage
        .pointer("/output_tokens_details/reasoning_tokens")
        .or_else(|| usage.pointer("/completion_tokens_details/reasoning_tokens"))
        .and_then(Value::as_u64)
}

fn extract_text_from_output_item(item: &Value) -> Option<String> {
    let mut combined = String::new();
    if let Some(contents) = item.get("content").and_then(Value::as_array) {
        for c in contents {
            if let Some(t) = c.get("text").and_then(Value::as_str) {
                combined.push_str(t);
            }
        }
    } else if let Some(t) = item.get("text").and_then(Value::as_str) {
        combined.push_str(t);
    }
    if combined.trim().is_empty() {
        None
    } else {
        Some(combined)
    }
}

fn parse_non_stream_json_response(body: &str, duration_ms: u64) -> AppResult<StreamOutcome> {
    let val: Value = serde_json::from_str(body)?;
    let response_model = val
        .get("model")
        .or_else(|| val.pointer("/response/model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let output_tokens = val
        .pointer("/usage/output_tokens")
        .or_else(|| val.pointer("/usage/completion_tokens"))
        .and_then(Value::as_u64);
    let raw_reply = extract_text_from_response_json(&val).unwrap_or_default();
    Ok(StreamOutcome {
        raw_reply,
        response_model,
        ttft_ms: None,
        stream_delta_count: 0,
        saw_reasoning_delta: false,
        reasoning_preceded_ttft: false,
        duration_ms,
        output_tokens,
    })
}

fn extract_text_from_response_json(val: &Value) -> Option<String> {
    if let Some(s) = val.get("output_text").and_then(Value::as_str) {
        if !s.trim().is_empty() {
            return Some(s.to_owned());
        }
    }
    if let Some(arr) = val.get("output").and_then(Value::as_array) {
        let mut combined = String::new();
        for item in arr {
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
            if item_type == "reasoning" {
                continue;
            }
            if let Some(text) = extract_text_from_output_item(item) {
                combined.push_str(&text);
            }
        }
        if !combined.trim().is_empty() {
            return Some(combined);
        }
    }
    if let Some(s) = val
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
    {
        if !s.trim().is_empty() {
            return Some(s.to_owned());
        }
    }
    None
}

fn extract_error_snippet(body: &str) -> String {
    if let Ok(val) = serde_json::from_str::<Value>(body) {
        if let Some(msg) = val
            .pointer("/error/message")
            .or_else(|| val.get("detail"))
            .or_else(|| val.get("message"))
            .and_then(Value::as_str)
        {
            return msg.chars().take(180).collect();
        }
    }
    let clean = body.trim();
    if clean.is_empty() {
        "上游未返回详细错误信息".to_owned()
    } else {
        clean.chars().take(180).collect()
    }
}

/// Extracts a standalone renderable HTML document from a model's response (handling markdown fences and bare `<svg>`).
pub fn extract_pelican_html(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 1. Prefer full HTML document (`<!doctype html>` or `<html>...</html>`)
    let lower = trimmed.to_ascii_lowercase();
    if let Some(start) = lower.find("<!doctype html").or_else(|| lower.find("<html")) {
        if let Some(end_rel) = lower[start..].rfind("</html>") {
            let end = start + end_rel + "</html>".len();
            return Some(trimmed[start..end].to_owned());
        }
    }

    // 2. Fallback: unwrap bare `<svg ...>...</svg>` into a clean centered HTML wrapper
    if let Some(start) = lower.find("<svg") {
        if let Some(end_rel) = lower[start..].rfind("</svg>") {
            let end = start + end_rel + "</svg>".len();
            let svg = &trimmed[start..end];
            return Some(format!(
                "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><style>html,body{{margin:0;height:100%;display:flex;align-items:center;justify-content:center;background:#fafaf8;overflow:hidden;}}svg{{max-width:100%;max-height:100%;width:auto;height:auto;}}</style></head><body>{svg}</body></html>"
            ));
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_pelican_html_should_unwrap_markdown_fenced_html() {
        let reply = "好的，这是鹈鹕骑自行车动画：\n```html\n<!DOCTYPE html><html><body><svg><circle r=\"10\"/></svg></body></html>\n```";
        let html = extract_pelican_html(reply).unwrap();
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.ends_with("</html>"));
    }

    #[test]
    fn extract_pelican_html_should_wrap_bare_svg() {
        let reply = "```svg\n<svg viewBox=\"0 0 100 100\"><circle cx=\"50\" cy=\"50\" r=\"20\"/></svg>\n```";
        let html = extract_pelican_html(reply).unwrap();
        assert!(html.contains("<svg viewBox=\"0 0 100 100\">"));
        assert!(html.contains("<!DOCTYPE html>"));
    }

    #[test]
    fn sse_event_parser_should_accumulate_deltas_and_capture_model_and_usage() {
        let started = Instant::now();
        let mut state = SseParseState::default();

        let ev1: Value = serde_json::from_str(
            r#"{"type":"response.created","response":{"model":"gpt-5.3-codex"}}"#,
        )
        .unwrap();
        let ev2: Value = serde_json::from_str(
            r#"{"type":"response.output_text.delta","delta":"<svg>"}"#,
        )
        .unwrap();
        let ev3: Value = serde_json::from_str(
            r#"{"type":"response.output_text.delta","delta":"</svg>"}"#,
        )
        .unwrap();
        let ev4: Value = serde_json::from_str(
            r#"{"type":"response.completed","response":{"usage":{"output_tokens":420}}}"#,
        )
        .unwrap();

        for ev in [ev1, ev2, ev3, ev4] {
            apply_sse_event(&ev, started, &mut state).unwrap();
        }
        assert_eq!(state.raw_reply, "<svg></svg>");
        assert_eq!(state.response_model.as_deref(), Some("gpt-5.3-codex"));
        assert!(state.ttft_ms.is_some());
        assert_eq!(state.output_tokens, Some(420));
    }

    #[test]
    fn sse_event_parser_should_handle_output_item_done_and_incomplete_responses() {
        let started = Instant::now();
        let mut state = SseParseState::default();

        let ev1: Value = serde_json::from_str(
            r#"{"type":"response.created","response":{"model":"deepseek-flash"}}"#,
        )
        .unwrap();
        let ev2: Value = serde_json::from_str(
            r#"{"type":"response.output_item.done","item":{"type":"message","content":[{"type":"output_text","text":"<!DOCTYPE html><html><body><svg/></body></html>"}]}}"#,
        )
        .unwrap();
        let ev3: Value = serde_json::from_str(
            r#"{"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"},"usage":{"output_tokens":8192}}}"#,
        )
        .unwrap();

        for ev in [ev1, ev2, ev3] {
            apply_sse_event(&ev, started, &mut state).unwrap();
        }
        assert!(state.raw_reply.contains("<svg/>"));
        assert_eq!(state.response_model.as_deref(), Some("deepseek-flash"));
        assert!(state.ttft_ms.is_none());
        assert_eq!(state.output_tokens, Some(8192));
        assert_eq!(state.incomplete_reason.as_deref(), Some("max_output_tokens"));
    }

    #[test]
    fn sse_line_processor_should_handle_content_part_done_without_trailing_newline() {
        let started = Instant::now();
        let mut state = SseParseState::default();
        process_sse_line(
            r#"data: {"type":"response.content_part.done","part":{"type":"output_text","text":"<svg><rect/></svg>"}}"#,
            started,
            &mut state,
        )
        .unwrap();
        assert_eq!(state.raw_reply, "<svg><rect/></svg>");
        assert!(state.ttft_ms.is_none());
    }

    #[test]
    fn sse_event_parser_should_not_record_ttft_on_completion_or_non_stream_message_events() {
        let started = Instant::now();
        let mut state = SseParseState::default();

        let events = [
            r#"{"type":"response.output_text.done","text":"<svg></svg>"}"#,
            r#"{"type":"response.completed","response":{"output":[{"type":"message","content":[{"type":"output_text","text":"<svg></svg>"}]}],"usage":{"output_tokens":500}}}"#,
            r#"{"choices":[{"message":{"content":"<svg></svg>"}}]}"#,
        ];

        for raw in events {
            let ev: Value = serde_json::from_str(raw).unwrap();
            apply_sse_event(&ev, started, &mut state).unwrap();
        }
        assert!(state.ttft_ms.is_none());
        assert_eq!(state.stream_delta_count, 0);
    }

    #[test]
    fn sse_event_parser_should_capture_ttft_on_reasoning_delta_and_extract_reasoning_tokens() {
        let started = Instant::now();
        let mut state = SseParseState::default();

        let events = [
            r#"{"type":"response.reasoning_summary_text.delta","delta":"Plan SVG..."}"#,
            r#"{"type":"response.output_text.delta","delta":"<svg>"}"#,
            r#"{"type":"response.output_text.delta","delta":"</svg>"}"#,
            r#"{"type":"response.completed","response":{"usage":{"output_tokens":4000,"output_tokens_details":{"reasoning_tokens":3000}}}}"#,
        ];

        for raw in events {
            let ev: Value = serde_json::from_str(raw).unwrap();
            apply_sse_event(&ev, started, &mut state).unwrap();
        }
        assert!(state.ttft_ms.is_some());
        assert!(state.saw_reasoning_delta);
        assert!(!state.saw_reasoning_without_delta);
        assert_eq!(state.stream_delta_count, 3);
        assert_eq!(state.output_tokens, Some(4000));
        assert_eq!(state.reasoning_tokens, Some(3000));
    }

    #[test]
    fn sse_event_parser_should_flag_silent_reasoning_before_first_text_delta() {
        let started = Instant::now();
        let mut state = SseParseState::default();

        let events = [
            r#"{"type":"response.output_item.done","item":{"type":"reasoning","id":"rs_1"}}"#,
            r#"{"type":"response.output_text.delta","delta":"<svg>"}"#,
            r#"{"type":"response.output_text.delta","delta":"</svg>"}"#,
            r#"{"type":"response.completed","response":{"usage":{"output_tokens":4000,"output_tokens_details":{"reasoning_tokens":3000}}}}"#,
        ];

        for raw in events {
            let ev: Value = serde_json::from_str(raw).unwrap();
            apply_sse_event(&ev, started, &mut state).unwrap();
        }
        assert!(state.ttft_ms.is_some());
        assert!(!state.saw_reasoning_delta);
        assert!(state.saw_reasoning_without_delta);
        assert_eq!(state.reasoning_tokens, Some(3000));
    }

    #[test]
    fn sse_event_parser_should_track_chat_completions_reasoning_and_content_deltas() {
        let started = Instant::now();
        let mut state = SseParseState::default();

        let events = [
            r#"{"choices":[{"delta":{"reasoning_content":"Thinking..."}}]}"#,
            r#"{"choices":[{"delta":{"content":"<svg>"}}]}"#,
            r#"{"choices":[{"delta":{"content":"</svg>"}}]}"#,
        ];

        for raw in events {
            let ev: Value = serde_json::from_str(raw).unwrap();
            apply_sse_event(&ev, started, &mut state).unwrap();
        }
        assert!(state.ttft_ms.is_some());
        assert!(state.saw_reasoning_delta);
        assert_eq!(state.stream_delta_count, 3);
        assert_eq!(state.raw_reply, "<svg></svg>");
    }

    #[test]
    fn codex_cli_event_parser_should_extract_message_and_usage_without_fake_ttft() {
        let mut streamed_text = String::new();
        let mut response_model = None;
        let mut output_tokens = None;
        let mut cli_error = None;

        let events = [
            r#"{"type":"item.completed","item":{"id":"item_1","type":"agent_message","text":"<!DOCTYPE html><html><body><svg/></body></html>"}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":120,"output_tokens":14543}}"#,
        ];

        for raw in events {
            let ev: Value = serde_json::from_str(raw).unwrap();
            parse_codex_cli_event(
                &ev,
                &mut streamed_text,
                &mut response_model,
                &mut output_tokens,
                &mut cli_error,
            );
        }

        assert!(streamed_text.contains("<svg/>"));
        assert_eq!(output_tokens, Some(14_543));
        assert!(cli_error.is_none());

        let record = build_record(
            "run-1".to_owned(),
            "official_account",
            "acc-1",
            "user@example.com",
            "gpt-6.3-astra",
            "medium",
            DEFAULT_PELICAN_PROMPT,
            "2026-12-28T00:00:00Z".to_owned(),
            299_600,
            Ok(StreamOutcome {
                raw_reply: streamed_text,
                response_model,
                ttft_ms: None,
                stream_delta_count: 0,
                saw_reasoning_delta: false,
                reasoning_preceded_ttft: false,
                duration_ms: 299_600,
                output_tokens,
            }),
        );
        assert!(record.ttft_ms.is_none());
        assert_eq!(record.tokens_per_second, Some(48.5));
    }

    #[test]
    fn compute_tokens_per_second_should_use_stream_window_for_normal_streaming() {
        let reply = "<svg>".repeat(800); // 4000 bytes, ~1000 visible tokens
        let tps = compute_tokens_per_second(1000, &reply, 21_300, Some(1_200), 120, false, false);
        assert_eq!(tps, Some(49.8));
    }

    #[test]
    fn compute_tokens_per_second_should_use_stream_window_when_reasoning_streamed_from_ttft() {
        let reply = "<svg>".repeat(800);
        let tps = compute_tokens_per_second(4000, &reply, 80_100, Some(1_500), 300, true, false);
        assert_eq!(tps, Some(50.9));
    }

    #[test]
    fn compute_tokens_per_second_should_fall_back_to_total_duration_after_silent_reasoning() {
        let reply = "<svg>".repeat(800);
        // Without this guard, 4000 / (80.1 - 60.1) would inflate to 200.0 tok/s.
        let tps = compute_tokens_per_second(4000, &reply, 80_100, Some(60_100), 120, false, true);
        assert_eq!(tps, Some(49.9));
    }

    #[test]
    fn compute_tokens_per_second_should_fall_back_when_hidden_reasoning_exceeds_reply_bytes() {
        let reply = "<svg>".repeat(500); // 2500 bytes
        // Relay stripped reasoning events and usage details, yet billed 12000 output tokens.
        let tps = compute_tokens_per_second(12_000, &reply, 240_000, Some(220_000), 80, false, false);
        assert_eq!(tps, Some(50.0));
    }

    #[test]
    fn compute_tokens_per_second_should_fall_back_for_single_chunk_buffered_delta() {
        let reply = "<svg>".repeat(800);
        let tps = compute_tokens_per_second(1000, &reply, 20_000, Some(19_800), 1, false, false);
        assert_eq!(tps, Some(50.0));
    }
}
