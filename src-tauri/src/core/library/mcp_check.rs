//! Read-only live MCP connectivity & tool discovery checker (`stdio`, Streamable `http`, legacy `sse`).
//!
//! Spawns a temporary stdio child or sends temporary HTTP JSON-RPC requests (`initialize` ->
//! `notifications/initialized` -> `tools/list`), then immediately closes/reaps the session without
//! mutating any configuration file on disk.

use std::collections::{BTreeMap, HashMap};
#[cfg(target_os = "macos")]
use std::collections::HashSet;
#[cfg(target_os = "macos")]
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{watch, Semaphore};

use crate::core::library::mcp_config::ResolvedMcpServer;
use crate::core::library::{McpHealthResult, McpToolInfo};

pub const MCP_HEALTH_UPDATED_EVENT: &str = "switchyard://mcp-health-updated";
pub const MAX_CONCURRENT_CHECKS: usize = 4;

const MCP_PROTOCOL_VERSION: &str = "2025-06-18";
const STDIO_TIMEOUT: Duration = Duration::from_secs(25);
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_TOOL_LIST: usize = 200;

/// Freshness TTLs used for automatic background checks within the same app session.
const AUTO_RECHECK_OK_TTL: Duration = Duration::from_secs(5 * 60);
const AUTO_RECHECK_ERR_TTL: Duration = Duration::from_secs(30);

struct CheckedStamp {
    checked_at: Instant,
    was_ok: bool,
    config_hash: String,
}

#[derive(Default)]
struct McpHealthRuntimeInner {
    in_flight: HashMap<String, watch::Receiver<Option<McpHealthResult>>>,
    session_checked: HashMap<String, CheckedStamp>,
}

/// Coordinates per-server in-flight deduplication and session freshness for MCP health probes.
#[derive(Default)]
pub struct McpHealthRuntime {
    inner: Mutex<McpHealthRuntimeInner>,
}

/// RAII flight handle guaranteeing `in_flight` cleanup even if a probe is cancelled or panics.
pub struct McpCheckFlight {
    runtime: Arc<McpHealthRuntime>,
    server_id: String,
    tx: Option<watch::Sender<Option<McpHealthResult>>>,
    finished: bool,
}

impl McpCheckFlight {
    /// Marks the probe complete, publishes the result to any coalesced waiters, and records freshness.
    pub fn complete(mut self, config_hash: &str, result: McpHealthResult) {
        let was_ok = result.state == "ok";
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Some(result));
        }
        self.runtime
            .finish_flight(&self.server_id, Some((config_hash, was_ok)));
        self.finished = true;
    }

    /// Aborts the flight without updating session freshness (e.g., server deleted or edited mid-flight).
    pub fn discard(mut self) {
        self.tx.take();
        self.runtime.finish_flight(&self.server_id, None);
        self.finished = true;
    }
}

impl Drop for McpCheckFlight {
    fn drop(&mut self) {
        if !self.finished {
            self.tx.take();
            self.runtime.finish_flight(&self.server_id, None);
        }
    }
}

impl McpHealthRuntime {
    fn lock_inner(&self) -> std::sync::MutexGuard<'_, McpHealthRuntimeInner> {
        match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    pub fn in_flight_ids(&self) -> Vec<String> {
        let guard = self.lock_inner();
        let mut ids: Vec<String> = guard.in_flight.keys().cloned().collect();
        ids.sort();
        ids
    }

    pub fn should_auto_check(&self, server_id: &str, config_hash: &str) -> bool {
        self.should_auto_check_with_ttl(
            server_id,
            config_hash,
            AUTO_RECHECK_OK_TTL,
            AUTO_RECHECK_ERR_TTL,
        )
    }

    fn should_auto_check_with_ttl(
        &self,
        server_id: &str,
        config_hash: &str,
        ok_ttl: Duration,
        err_ttl: Duration,
    ) -> bool {
        let guard = self.lock_inner();
        if guard.in_flight.contains_key(server_id) {
            return false;
        }
        let Some(stamp) = guard.session_checked.get(server_id) else {
            return true;
        };
        if stamp.config_hash != config_hash {
            return true;
        }
        let ttl = if stamp.was_ok { ok_ttl } else { err_ttl };
        stamp.checked_at.elapsed() >= ttl
    }

    pub fn try_begin(
        self: &Arc<Self>,
        server_id: &str,
    ) -> Result<McpCheckFlight, watch::Receiver<Option<McpHealthResult>>> {
        let mut guard = self.lock_inner();
        if let Some(existing_rx) = guard.in_flight.get(server_id) {
            return Err(existing_rx.clone());
        }
        let (tx, rx) = watch::channel(None);
        guard.in_flight.insert(server_id.to_owned(), rx);
        Ok(McpCheckFlight {
            runtime: Arc::clone(self),
            server_id: server_id.to_owned(),
            tx: Some(tx),
            finished: false,
        })
    }

    pub fn invalidate(&self, server_id: &str) {
        let mut guard = self.lock_inner();
        guard.session_checked.remove(server_id);
    }

    fn finish_flight(&self, server_id: &str, stamp: Option<(&str, bool)>) {
        let mut guard = self.lock_inner();
        guard.in_flight.remove(server_id);
        if let Some((config_hash, was_ok)) = stamp {
            guard.session_checked.insert(
                server_id.to_owned(),
                CheckedStamp {
                    checked_at: Instant::now(),
                    was_ok,
                    config_hash: config_hash.to_owned(),
                },
            );
        }
    }

    pub async fn wait_for_flight(
        rx: &mut watch::Receiver<Option<McpHealthResult>>,
    ) -> Option<McpHealthResult> {
        loop {
            if let Some(res) = rx.borrow().clone() {
                return Some(res);
            }
            if rx.changed().await.is_err() {
                return rx.borrow().clone();
            }
        }
    }
}

fn is_loopback_url(raw_url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw_url) else {
        return false;
    };
    match parsed.host() {
        Some(url::Host::Domain(domain)) => {
            domain.eq_ignore_ascii_case("localhost") || domain.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

fn build_http_client(
    raw_url: &str,
    total_timeout: Option<Duration>,
) -> Result<reqwest::Client, reqwest::Error> {
    let mut builder = reqwest::Client::builder();
    if let Some(timeout) = total_timeout {
        builder = builder.timeout(timeout);
    } else {
        builder = builder.connect_timeout(Duration::from_secs(10));
    }
    if is_loopback_url(raw_url) {
        builder = builder.no_proxy();
    }
    builder.build()
}

#[cfg(any(target_os = "macos", test))]
fn parse_node_version_tuple(name: &str) -> (u64, u64, u64) {
    let trimmed = name.trim().trim_start_matches('v');
    let mut parts = trimmed.split('.');
    let major = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let patch = parts
        .next()
        .and_then(|s| s.split('-').next())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (major, minor, patch)
}

#[cfg(any(target_os = "macos", test))]
fn resolve_nvm_node_bins(home: &std::path::Path) -> Vec<String> {
    let versions_dir = home.join(".nvm/versions/node");
    let Ok(entries) = std::fs::read_dir(&versions_dir) else {
        return Vec::new();
    };
    let mut candidates: Vec<(String, std::path::PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let bin = entry.path().join("bin");
            bin.is_dir().then_some((name, bin))
        })
        .collect();
    if candidates.is_empty() {
        return Vec::new();
    }
    candidates.sort_by(|a, b| {
        parse_node_version_tuple(&b.0)
            .cmp(&parse_node_version_tuple(&a.0))
            .then_with(|| b.0.cmp(&a.0))
    });

    let mut ordered = Vec::new();
    if let Ok(default_raw) = std::fs::read_to_string(home.join(".nvm/alias/default")) {
        let alias = default_raw.trim();
        if !alias.is_empty() && !alias.starts_with("lts/") {
            let normalized = alias.trim_start_matches('v');
            if let Some((_, bin)) = candidates.iter().find(|(name, _)| {
                let ver = name.trim_start_matches('v');
                ver == normalized
                    || ver
                        .strip_prefix(normalized)
                        .is_some_and(|rest| rest.starts_with('.'))
            }) {
                ordered.push(bin.display().to_string());
            }
        }
    }
    if let Some((_, highest_bin)) = candidates.first() {
        let s = highest_bin.display().to_string();
        if !ordered.contains(&s) {
            ordered.push(s);
        }
    }
    ordered
}

#[cfg(target_os = "macos")]
fn build_macos_augmented_path() -> String {
    let mut dirs_list: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push_dir = |p: String| {
        if !p.is_empty() && seen.insert(p.clone()) {
            dirs_list.push(p);
        }
    };

    if let Ok(current) = std::env::var("PATH") {
        for seg in current.split(':') {
            let trimmed = seg.trim();
            if !trimmed.is_empty() {
                push_dir(trimmed.to_owned());
            }
        }
    }

    if let Some(home) = dirs::home_dir() {
        for nvm_bin in resolve_nvm_node_bins(&home) {
            push_dir(nvm_bin);
        }
        let home_candidates = [
            home.join(".volta/bin"),
            home.join(".fnm/current/bin"),
            home.join(".nodenv/shims"),
            home.join(".asdf/shims"),
            home.join(".local/share/mise/shims"),
            home.join(".bun/bin"),
            home.join(".local/bin"),
            home.join(".cargo/bin"),
            home.join(".pyenv/shims"),
        ];
        for cand in home_candidates {
            if cand.is_dir() {
                push_dir(cand.display().to_string());
            }
        }
    }

    for sys in ["/opt/homebrew/bin", "/opt/homebrew/sbin", "/usr/local/bin"] {
        if Path::new(sys).is_dir() {
            push_dir(sys.to_owned());
        }
    }

    dirs_list.join(":")
}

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

    // Ensure common macOS user binary paths (Homebrew, nvm, volta, fnm, mise, cargo, .local/bin)
    // are reachable when Switchyard is launched as a packaged GUI `.app` bundle.
    #[cfg(target_os = "macos")]
    {
        cmd.env("PATH", build_macos_augmented_path());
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

    let stdio_timeout = server
        .startup_timeout_sec
        .map(|s| Duration::from_secs(s.clamp(5, 60) as u64))
        .unwrap_or(STDIO_TIMEOUT);
    let outcome = tokio::time::timeout(stdio_timeout, session_fut).await;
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
                format!("启动或握手超时 ({}s) · {stderr_tail}", stdio_timeout.as_secs())
            } else {
                format!("启动或握手超时 ({}s)", stdio_timeout.as_secs())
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

    let client = match build_http_client(url, Some(HTTP_TIMEOUT)) {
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
    let mut negotiated_version = MCP_PROTOCOL_VERSION.to_owned();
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
        if let Some(ver) = parsed
            .get("result")
            .and_then(|r| r.get("protocolVersion"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            negotiated_version = ver.to_owned();
        }
    }

    // Best-effort notifications/initialized
    let mut notif_req = client
        .post(url)
        .headers(base_headers.clone())
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .header("MCP-Protocol-Version", &negotiated_version)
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
        .header("MCP-Protocol-Version", &negotiated_version)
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

    let client = match build_http_client(sse_url, None) {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_ok(server_id: &str) -> McpHealthResult {
        McpHealthResult {
            server_id: server_id.to_owned(),
            server_name: "demo".to_owned(),
            state: "ok".to_owned(),
            tools_count: 3,
            tools: vec![McpToolInfo {
                name: "ping".to_owned(),
                description: Some("Ping tool".to_owned()),
            }],
            why: None,
            detail: None,
            latency_ms: 42,
            checked_at: Utc::now().to_rfc3339(),
        }
    }

    #[tokio::test]
    async fn runtime_should_deduplicate_in_flight_and_respect_freshness() {
        let rt = Arc::new(McpHealthRuntime::default());
        assert!(rt.should_auto_check("s1", "hash_a"));

        let flight = rt.try_begin("s1").expect("first flight should acquire");
        assert_eq!(rt.in_flight_ids(), vec!["s1".to_owned()]);
        assert!(!rt.should_auto_check("s1", "hash_a"));

        let mut waiter = rt
            .try_begin("s1")
            .err()
            .expect("second caller should coalesce on in-flight flight");

        let waiter_task = tokio::spawn(async move { McpHealthRuntime::wait_for_flight(&mut waiter).await });
        flight.complete("hash_a", sample_ok("s1"));

        let received = waiter_task.await.unwrap().expect("waiter should receive result");
        assert_eq!(received.tools_count, 3);
        assert!(rt.in_flight_ids().is_empty());
        assert!(!rt.should_auto_check("s1", "hash_a"));
        // Changing config hash immediately invalidates freshness.
        assert!(rt.should_auto_check("s1", "hash_b"));
        // Explicitly invalidating also re-enables auto-check.
        rt.invalidate("s1");
        assert!(rt.should_auto_check("s1", "hash_a"));
    }

    #[tokio::test]
    async fn runtime_should_release_in_flight_on_drop() {
        let rt = Arc::new(McpHealthRuntime::default());
        let flight = rt.try_begin("s2").expect("acquire");
        let mut waiter = rt.try_begin("s2").err().expect("coalesce");
        drop(flight);

        assert!(rt.in_flight_ids().is_empty());
        assert!(McpHealthRuntime::wait_for_flight(&mut waiter).await.is_none());
        assert!(rt.should_auto_check("s2", "hash_a"));
    }

    #[test]
    fn is_loopback_url_should_detect_local_hosts() {
        assert!(is_loopback_url("http://127.0.0.1:3001/mcp"));
        assert!(is_loopback_url("http://localhost:8080/mcp"));
        assert!(is_loopback_url("http://[::1]:3001/mcp"));
        assert!(!is_loopback_url("https://java.agentscope.io/mcp"));
    }

    #[test]
    fn resolve_nvm_node_bins_should_prefer_default_alias_then_highest_version() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        std::fs::create_dir_all(home.join(".nvm/versions/node/v18.20.1/bin")).unwrap();
        std::fs::create_dir_all(home.join(".nvm/versions/node/v20.19.0/bin")).unwrap();
        std::fs::create_dir_all(home.join(".nvm/versions/node/v22.23.4/bin")).unwrap();
        std::fs::create_dir_all(home.join(".nvm/alias")).unwrap();
        std::fs::write(home.join(".nvm/alias/default"), "20\n").unwrap();

        let bins = resolve_nvm_node_bins(home);
        assert_eq!(bins.len(), 2);
        assert!(bins[0].contains("v20.19.0"));
        assert!(bins[1].contains("v22.23.4"));
    }
}
