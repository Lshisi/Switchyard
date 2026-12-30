//! Read-only live MCP connectivity & tool discovery checker (`stdio`, Streamable `http`, legacy `sse`).
//!
//! Spawns a temporary stdio child or sends temporary HTTP JSON-RPC requests (`initialize` ->
//! `notifications/initialized` -> `tools/list`), then immediately closes/reaps the session without
//! mutating any configuration file on disk.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::Semaphore;

use crate::core::library::mcp_config::ResolvedMcpServer;
use crate::core::library::{McpHealthResult, McpToolInfo};

const MCP_PROTOCOL_VERSION: &str = "2025-06-18";
const STDIO_TIMEOUT: Duration = Duration::from_secs(25);
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_CONCURRENT_CHECKS: usize = 4;
const MAX_TOOL_LIST: usize = 200;

/// Expands `${ENV_VAR}` references from the current process environment (leaving unknown refs intact).
fn expand_env_refs(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find('}') {
            let var_name = &after[..end];
            if !var_name.is_empty()
                && var_name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                if let Ok(val) = std::env::var(var_name) {
                    out.push_str(&val);
                } else {
                    out.push_str("${");
                    out.push_str(var_name);
                    out.push('}');
                }
                rest = &after[end + 1..];
                continue;
            }
        }
        out.push_str("${");
        rest = after;
    }
    out.push_str(rest);
    out
}

fn parse_tools_from_rpc(resp: &Value) -> (usize, Vec<McpToolInfo>) {
    let Some(arr) = resp
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(Value::as_array)
    else {
        return (0, Vec::new());
    };
    let total = arr.len();
    let tools = arr
        .iter()
        .take(MAX_TOOL_LIST)
        .filter_map(|item| {
            let name = item.get("name").and_then(Value::as_str)?.trim();
            if name.is_empty() {
                return None;
            }
            let description = item
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(180).collect());
            Some(McpToolInfo {
                name: name.to_owned(),
                description,
            })
        })
        .collect();
    (total, tools)
}

fn ok_result(
    server_id: &str,
    server_name: &str,
    tools_count: usize,
    tools: Vec<McpToolInfo>,
    started: Instant,
) -> McpHealthResult {
    McpHealthResult {
        server_id: server_id.to_owned(),
        server_name: server_name.to_owned(),
        state: "ok".to_owned(),
        tools_count,
        tools,
        why: None,
        detail: None,
        latency_ms: started.elapsed().as_millis() as u64,
        checked_at: Utc::now().to_rfc3339(),
    }
}

fn err_result(
    server_id: &str,
    server_name: &str,
    state: &str,
    why: &str,
    detail: String,
    started: Instant,
) -> McpHealthResult {
    McpHealthResult {
        server_id: server_id.to_owned(),
        server_name: server_name.to_owned(),
        state: state.to_owned(),
        tools_count: 0,
        tools: Vec::new(),
        why: Some(why.to_owned()),
        detail: Some(detail),
        latency_ms: started.elapsed().as_millis() as u64,
        checked_at: Utc::now().to_rfc3339(),
    }
}

fn init_rpc_payload() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": "switchyard",
                "version": env!("CARGO_PKG_VERSION")
            }
        }
    })
}

fn initialized_notification_payload() -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    })
}

fn tools_list_payload() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    })
}

/// Tests a single MCP server and returns its connection state and discovered tools.
pub async fn check_mcp_server(
    server_id: &str,
    server: &ResolvedMcpServer,
) -> McpHealthResult {
    let started = Instant::now();
    match server.transport.as_str() {
        "stdio" => check_stdio(server_id, server, started).await,
        "http" => check_streamable_http(server_id, server, started).await,
        "sse" => check_legacy_sse(server_id, server, started).await,
        other => err_result(
            server_id,
            &server.name,
            "error",
            "protocol",
            format!("不支持的传输类型: {other}"),
            started,
        ),
    }
}

/// Runs connectivity checks across multiple MCP servers with bounded concurrency.
pub async fn check_all_mcp_servers(
    targets: Vec<(String, ResolvedMcpServer)>,
) -> Vec<McpHealthResult> {
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_CHECKS));
    let mut handles = Vec::with_capacity(targets.len());
    for (id, srv) in targets {
        let permit_sem = Arc::clone(&sem);
        handles.push(tokio::spawn(async move {
            let _permit = permit_sem.acquire_owned().await;
            check_mcp_server(&id, &srv).await
        }));
    }
    let mut out = Vec::with_capacity(handles.len());
    for handle in handles {
        if let Ok(res) = handle.await {
            out.push(res);
        }
    }
    out
}

async fn read_rpc_response_with_id(
    reader: &mut BufReader<tokio::process::ChildStdout>,
    expected_id: i64,
) -> Result<Value, String> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|e| format!("读取进程输出失败: {e}"))?;
        if n == 0 {
            return Err("服务进程提前退出，未返回 JSON-RPC 响应".to_owned());
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            let id_matches = val
                .get("id")
                .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
                == Some(expected_id);
            if id_matches {
                return Ok(val);
            }
        }
    }
}

async fn check_stdio(
    server_id: &str,
    server: &ResolvedMcpServer,
    started: Instant,
) -> McpHealthResult {
    let Some(cmd_str) = server.command.as_deref().filter(|s| !s.trim().is_empty()) else {
        return err_result(
            server_id,
            &server.name,
            "error",
            "start",
            "缺少启动命令".to_owned(),
            started,
        );
    };

    let mut cmd = Command::new(cmd_str);
    cmd.args(&server.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    // Ensure common macOS user binary paths (Homebrew, nvm, cargo, .local/bin) are reachable in GUI bundles.
    #[cfg(target_os = "macos")]
    {
        let current_path = std::env::var("PATH").unwrap_or_default();
        let home = dirs::home_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let augmented = format!(
            "{current_path}:/opt/homebrew/bin:/usr/local/bin:{home}/.local/bin:{home}/.cargo/bin"
        );
        cmd.env("PATH", augmented);
    }

    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    for (k, v) in &server.env {
        cmd.env(k, expand_env_refs(v));
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            let (why, msg) = if err.kind() == std::io::ErrorKind::NotFound {
                ("not_found", format!("找不到命令「{cmd_str}」"))
            } else {
                ("start", format!("启动命令失败: {err}"))
            };
            return err_result(
                server_id,
                &server.name,
                "error",
                why,
                msg,
                started,
            );
        }
    };

    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill().await;
        return err_result(
            server_id,
            &server.name,
            "error",
            "start",
            "无法连接进程标准输入".to_owned(),
            started,
        );
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        return err_result(
            server_id,
            &server.name,
            "error",
            "start",
            "无法连接进程标准输出".to_owned(),
            started,
        );
    };
    let stderr = child.stderr.take();
    let stderr_task = tokio::spawn(async move {
        let mut last_line = String::new();
        if let Some(err_stream) = stderr {
            let mut lines = BufReader::new(err_stream).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                let t = l.trim();
                if !t.is_empty() {
                    last_line = t.chars().take(240).collect();
                }
            }
        }
        last_line
    });

    let mut reader = BufReader::new(stdout);
    let session_fut = async {
        let init_line = format!("{}\n", init_rpc_payload());
        stdin
            .write_all(init_line.as_bytes())
            .await
            .map_err(|e| format!("写入 initialize 失败: {e}"))?;
        stdin
            .flush()
            .await
            .map_err(|e| format!("刷新 initialize 失败: {e}"))?;

        let init_resp = read_rpc_response_with_id(&mut reader, 1).await?;
        if let Some(err) = init_resp.get("error") {
            return Err(format!("initialize 返回错误: {err}"));
        }

        let notif_line = format!("{}\n", initialized_notification_payload());
        let _ = stdin.write_all(notif_line.as_bytes()).await;
        let list_line = format!("{}\n", tools_list_payload());
        stdin
            .write_all(list_line.as_bytes())
            .await
            .map_err(|e| format!("写入 tools/list 失败: {e}"))?;
        stdin
            .flush()
            .await
            .map_err(|e| format!("刷新 tools/list 失败: {e}"))?;

        let list_resp = read_rpc_response_with_id(&mut reader, 2).await?;
        if let Some(err) = list_resp.get("error") {
            return Err(format!("tools/list 返回错误: {err}"));
        }
        Ok::<Value, String>(list_resp)
    };

    let outcome = tokio::time::timeout(STDIO_TIMEOUT, session_fut).await;
    drop(stdin);
    let _ = child.kill().await;
    let _ = child.wait().await;
    let stderr_tail = tokio::time::timeout(Duration::from_millis(300), stderr_task)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();

    match outcome {
        Ok(Ok(list_resp)) => {
            let (count, tools) = parse_tools_from_rpc(&list_resp);
            ok_result(server_id, &server.name, count, tools, started)
        }
        Ok(Err(err_msg)) => {
            let detail = if !stderr_tail.is_empty() {
                format!("{err_msg} · {stderr_tail}")
            } else {
                err_msg
            };
            err_result(server_id, &server.name, "error", "exited", detail, started)
        }
        Err(_) => {
            let detail = if !stderr_tail.is_empty() {
                format!("启动或握手超时 ({}s) · {stderr_tail}", STDIO_TIMEOUT.as_secs())
            } else {
                format!("启动或握手超时 ({}s)", STDIO_TIMEOUT.as_secs())
            };
            err_result(server_id, &server.name, "error", "timeout", detail, started)
        }
    }
}

fn build_http_headers(custom: &BTreeMap<String, String>) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (k, v) in custom {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.trim().as_bytes()),
            HeaderValue::from_str(&expand_env_refs(v)),
        ) {
            map.insert(name, val);
        }
    }
    map
}

fn classify_reqwest_err(err: &reqwest::Error) -> (&'static str, String) {
    let text = err.to_string();
    let lower = text.to_ascii_lowercase();
    if err.is_timeout() {
        ("timeout", "连接超时".to_owned())
    } else if lower.contains("connection refused") || lower.contains("actively refused") {
        ("refused", "连接被拒绝".to_owned())
    } else if err.is_connect() {
        ("unreachable", "无法连接到服务器".to_owned())
    } else {
        ("http", format!("请求失败: {text}"))
    }
}

/// Parses a Streamable HTTP response body that may be either plain JSON or SSE (`data: {...}`).
fn parse_http_rpc_body(content_type: &str, body: &str, expected_id: i64) -> Option<Value> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !content_type.to_ascii_lowercase().contains("text/event-stream")
        && trimmed.starts_with('{')
    {
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            return Some(val);
        }
    }

    // Parse SSE data frames (possibly multi-line or multiple events).
    let mut fallback: Option<Value> = None;
    let mut data_buf = String::new();
    for raw_line in trimmed.lines().chain(std::iter::once("")) {
        let line = raw_line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("data:") {
            if !data_buf.is_empty() {
                data_buf.push('\n');
            }
            data_buf.push_str(rest.trim_start());
        } else if line.is_empty() && !data_buf.is_empty() {
            if let Ok(val) = serde_json::from_str::<Value>(data_buf.trim()) {
                let id_matches = val
                    .get("id")
                    .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
                    == Some(expected_id);
                if id_matches {
                    return Some(val);
                }
                if val.get("result").is_some() || val.get("error").is_some() {
                    fallback = Some(val);
                }
            }
            data_buf.clear();
        }
    }
    fallback
}

async fn check_streamable_http(
    server_id: &str,
    server: &ResolvedMcpServer,
    started: Instant,
) -> McpHealthResult {
    let Some(url) = server.url.as_deref() else {
        return err_result(
            server_id,
            &server.name,
            "error",
            "protocol",
            "缺少服务器 URL".to_owned(),
            started,
        );
    };

    let client = match reqwest::Client::builder().timeout(HTTP_TIMEOUT).build() {
        Ok(c) => c,
        Err(e) => {
            return err_result(
                server_id,
                &server.name,
                "error",
                "http",
                format!("初始化 HTTP 客户端失败: {e}"),
                started,
            )
        }
    };

    let base_headers = build_http_headers(&server.headers);

    let init_resp = match client
        .post(url)
        .headers(base_headers.clone())
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .json(&init_rpc_payload())
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => {
            let (why, msg) = classify_reqwest_err(&err);
            return err_result(server_id, &server.name, "error", why, msg, started);
        }
    };

    let status = init_resp.status();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return err_result(
            server_id,
            &server.name,
            "auth",
            "auth",
            format!("需要认证或登录 (HTTP {})", status.as_u16()),
            started,
        );
    }
    if !status.is_success() {
        return err_result(
            server_id,
            &server.name,
            "error",
            "http",
            format!("HTTP {}", status.as_u16()),
            started,
        );
    }

    let session_id = init_resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let init_ct = init_resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let init_body = init_resp.text().await.unwrap_or_default();
    if let Some(parsed) = parse_http_rpc_body(&init_ct, &init_body, 1) {
        if let Some(err) = parsed.get("error") {
            return err_result(
                server_id,
                &server.name,
                "error",
                "protocol",
                format!("initialize 错误: {err}"),
                started,
            );
        }
    }

    // Best-effort notifications/initialized
    let mut notif_req = client
        .post(url)
        .headers(base_headers.clone())
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .json(&initialized_notification_payload());
    if let Some(ref sid) = session_id {
        notif_req = notif_req.header("Mcp-Session-Id", sid);
    }
    let _ = notif_req.send().await;

    // Request tools/list
    let mut list_req = client
        .post(url)
        .headers(base_headers)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .json(&tools_list_payload());
    if let Some(ref sid) = session_id {
        list_req = list_req.header("Mcp-Session-Id", sid);
    }

    let list_resp = match list_req.send().await {
        Ok(r) => r,
        Err(err) => {
            let (why, msg) = classify_reqwest_err(&err);
            return err_result(server_id, &server.name, "error", why, msg, started);
        }
    };

    let list_status = list_resp.status();
    if list_status.as_u16() == 401 || list_status.as_u16() == 403 {
        return err_result(
            server_id,
            &server.name,
            "auth",
            "auth",
            format!("需要认证或登录 (HTTP {})", list_status.as_u16()),
            started,
        );
    }
    if !list_status.is_success() {
        return err_result(
            server_id,
            &server.name,
            "error",
            "http",
            format!("tools/list 返回 HTTP {}", list_status.as_u16()),
            started,
        );
    }

    let list_ct = list_resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let list_body = list_resp.text().await.unwrap_or_default();
    let Some(parsed) = parse_http_rpc_body(&list_ct, &list_body, 2) else {
        return err_result(
            server_id,
            &server.name,
            "error",
            "protocol",
            "未能从响应中解析 MCP JSON-RPC 工具列表".to_owned(),
            started,
        );
    };
    if let Some(err) = parsed.get("error") {
        return err_result(
            server_id,
            &server.name,
            "error",
            "protocol",
            format!("tools/list 错误: {err}"),
            started,
        );
    }

    let (count, tools) = parse_tools_from_rpc(&parsed);
    ok_result(server_id, &server.name, count, tools, started)
}

async fn check_legacy_sse(
    server_id: &str,
    server: &ResolvedMcpServer,
    started: Instant,
) -> McpHealthResult {
    let Some(sse_url) = server.url.as_deref() else {
        return err_result(
            server_id,
            &server.name,
            "error",
            "protocol",
            "缺少 SSE 地址".to_owned(),
            started,
        );
    };

    let client = match reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return err_result(
                server_id,
                &server.name,
                "error",
                "http",
                format!("初始化 HTTP 客户端失败: {e}"),
                started,
            )
        }
    };
    let base_headers = build_http_headers(&server.headers);

    let sse_resp = match client
        .get(sse_url)
        .headers(base_headers.clone())
        .header("Accept", "text/event-stream")
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => {
            let (why, msg) = classify_reqwest_err(&err);
            return err_result(server_id, &server.name, "error", why, msg, started);
        }
    };

    let status = sse_resp.status();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return err_result(
            server_id,
            &server.name,
            "auth",
            "auth",
            format!("需要认证或登录 (HTTP {})", status.as_u16()),
            started,
        );
    }
    if !status.is_success() {
        return err_result(
            server_id,
            &server.name,
            "error",
            "http",
            format!("SSE 连接失败 (HTTP {})", status.as_u16()),
            started,
        );
    }

    let base_parsed = url::Url::parse(sse_url).ok();
    let mut stream = sse_resp.bytes_stream();

    let sse_fut = async {
        let mut buf = String::new();
        let mut event_name = String::new();
        let mut data_buf = String::new();
        let mut post_url: Option<String> = None;
        let mut init_sent = false;
        let mut list_sent = false;

        while let Some(chunk) = stream.next().await {
            let bytes = chunk.map_err(|e| format!("SSE 流中断: {e}"))?;
            buf.push_str(&String::from_utf8_lossy(&bytes));

            while let Some(pos) = buf.find('\n') {
                let raw_line = buf[..pos].trim_end_matches('\r').to_owned();
                buf.drain(..=pos);

                if let Some(ev) = raw_line.strip_prefix("event:") {
                    event_name = ev.trim().to_owned();
                } else if let Some(d) = raw_line.strip_prefix("data:") {
                    if !data_buf.is_empty() {
                        data_buf.push('\n');
                    }
                    data_buf.push_str(d.trim_start());
                } else if raw_line.is_empty() && !data_buf.is_empty() {
                    let payload = data_buf.trim().to_owned();
                    let ev = std::mem::take(&mut event_name);
                    data_buf.clear();

                    if ev == "endpoint" && post_url.is_none() {
                        let resolved = base_parsed
                            .as_ref()
                            .and_then(|b| b.join(&payload).ok())
                            .map(|u| u.to_string())
                            .unwrap_or(payload);
                        post_url = Some(resolved.clone());
                        if !init_sent {
                            init_sent = true;
                            let _ = client
                                .post(&resolved)
                                .headers(base_headers.clone())
                                .header("Content-Type", "application/json")
                                .json(&init_rpc_payload())
                                .send()
                                .await;
                        }
                    } else if let Ok(val) = serde_json::from_str::<Value>(&payload) {
                        let id = val
                            .get("id")
                            .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()));
                        if id == Some(1) && !list_sent {
                            if let Some(err) = val.get("error") {
                                return Err(format!("initialize 错误: {err}"));
                            }
                            list_sent = true;
                            if let Some(ref endpoint) = post_url {
                                let _ = client
                                    .post(endpoint)
                                    .headers(base_headers.clone())
                                    .header("Content-Type", "application/json")
                                    .json(&initialized_notification_payload())
                                    .send()
                                    .await;
                                let _ = client
                                    .post(endpoint)
                                    .headers(base_headers.clone())
                                    .header("Content-Type", "application/json")
                                    .json(&tools_list_payload())
                                    .send()
                                    .await;
                            }
                        } else if id == Some(2) {
                            if let Some(err) = val.get("error") {
                                return Err(format!("tools/list 错误: {err}"));
                            }
                            return Ok(val);
                        }
                    }
                }
            }
        }
        Err("SSE 连接已关闭，未收到 tools/list 响应".to_owned())
    };

    match tokio::time::timeout(HTTP_TIMEOUT, sse_fut).await {
        Ok(Ok(list_resp)) => {
            let (count, tools) = parse_tools_from_rpc(&list_resp);
            ok_result(server_id, &server.name, count, tools, started)
        }
        Ok(Err(err_msg)) => {
            err_result(server_id, &server.name, "error", "protocol", err_msg, started)
        }
        Err(_) => err_result(
            server_id,
            &server.name,
            "error",
            "timeout",
            format!("SSE 握手超时 ({}s)", HTTP_TIMEOUT.as_secs()),
            started,
        ),
    }
}
