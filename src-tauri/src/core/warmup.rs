use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use chrono::{DateTime, Local, NaiveTime, TimeZone, Utc};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use uuid::Uuid;

use crate::adapters::codex::auth_store::{write_codex_auth_at, CodexCredentialBlob};
use crate::adapters::codex::oauth::{codex_client_version, codex_user_agent, CODEX_ORIGINATOR};
use crate::adapters::codex::pelican::resolve_official_codex_cli;
use crate::adapters::codex::relay::fetch_official_codex_models;
use crate::error::{AppError, AppResult};
use crate::models::{AccountSummary, AppSettings, ModelCatalogEntry};

pub const WARM_MAX_TRIES: i64 = 3;
pub const WARM_RETRY_BASE_SECS: i64 = 15 * 60;
pub const WARM_RETRY_MAX_SECS: i64 = 4 * 3600;
const DAILY_SLACK_SECS: i64 = 30 * 60;
const WARM_IDLE_SLACK_SECS: i64 = 10 * 60;
const FIVE_HOURS_SECS: i64 = 5 * 3600;
const WARMUP_ENDPOINT: &str = "https://chatgpt.com/backend-api/codex/responses";
const WARMUP_CLI_TIMEOUT: Duration = Duration::from_secs(45);
const WARMUP_HTTP_TIMEOUT: Duration = Duration::from_secs(60);
const WARMUP_MAX_DRAIN_BYTES: usize = 1024 * 1024;
const WARMUP_PROMPT: &str = "hi";
const FALLBACK_CODEX_INSTRUCTIONS: &str =
    "You are Codex, an expert software engineering assistant.";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WarmupWindowRecord {
    pub account_id: String,
    pub window_name: String,
    pub last_resets_at: Option<String>,
    pub last_used: Option<f64>,
    pub warmed_at: Option<String>,
    pub last_daily_key: Option<String>,
    pub pending: bool,
    pub failed_count: i64,
    pub idle_retries: i64,
    pub next_retry_at: Option<String>,
    pub window_absent: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WarmupDecision {
    pub should_warmup: bool,
    pub reason: String,
    pub daily_key: Option<String>,
    pub windows: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WarmupRunOutcome {
    pub account_id: String,
    pub email: String,
    pub triggered: bool,
    pub reason: String,
    pub error: Option<String>,
    pub executed_at: String,
}

/// Evaluates whether a Codex account's 5h / weekly window is due for warmup at `now_utc`,
/// following Magpie's idempotent `codex_warmup.go` & `warmup_daily.go` rules:
/// - Skip exhausted accounts when `skip_paid_credits` is enabled (prevents paid overage charges).
/// - Honor `heldForDay`: if an on-reset warmup falls within 5h of the configured daily start time,
///   defer it until the daily start time so the window aligns with the user's workday.
/// - Enforce `WARM_MAX_TRIES` (3) and exponential idle retry backoff (15m -> 4h).
pub fn evaluate_codex_warmup(
    account: &AccountSummary,
    settings: &AppSettings,
    prev_5h: Option<&WarmupWindowRecord>,
    chain_unlocked: bool,
    now_utc: DateTime<Utc>,
) -> WarmupDecision {
    if !account.enabled || !account.has_oauth_credential || account.requires_reauth {
        return WarmupDecision {
            should_warmup: false,
            reason: "账号未启用或登录态失效".to_owned(),
            daily_key: None,
            windows: Vec::new(),
        };
    }

    let h5_rem = account.quota.as_ref().and_then(|q| q.hourly_remaining_percent);
    let wk_rem = account.quota.as_ref().and_then(|q| q.weekly_remaining_percent);

    // Protect against spending paid credits when quota is already exhausted.
    if settings.codex_warmup_skip_paid_credits
        && (h5_rem == Some(0) || wk_rem == Some(0))
    {
        return WarmupDecision {
            should_warmup: false,
            reason: "套餐额度已耗尽，已跳过防误扣按量 Credits".to_owned(),
            daily_key: None,
            windows: Vec::new(),
        };
    }

    if let Some(prev) = prev_5h {
        if prev.window_absent {
            return WarmupDecision {
                should_warmup: false,
                reason: "该账号不包含此额度窗口".to_owned(),
                daily_key: None,
                windows: Vec::new(),
            };
        }
        if prev.failed_count >= WARM_MAX_TRIES {
            return WarmupDecision {
                should_warmup: false,
                reason: "本周期失败已达上限（3 次），等待下一次重置".to_owned(),
                daily_key: None,
                windows: Vec::new(),
            };
        }
        if let Some(ref retry_iso) = prev.next_retry_at {
            if let Ok(retry_at) = DateTime::parse_from_rfc3339(retry_iso) {
                if now_utc < retry_at.with_timezone(&Utc) {
                    return WarmupDecision {
                        should_warmup: false,
                        reason: "处于退避等待期".to_owned(),
                        daily_key: None,
                        windows: Vec::new(),
                    };
                }
            }
        }
    }

    let h5_reset_at = account.quota.as_ref().and_then(|q| q.hourly_reset_at.as_deref());
    let window_idle = is_window_idle(h5_rem, h5_reset_at, now_utc);

    if !window_idle {
        return WarmupDecision {
            should_warmup: false,
            reason: "5h 窗口已激活运行中".to_owned(),
            daily_key: None,
            windows: Vec::new(),
        };
    }

    // 1. Check daily start schedule (`YYYY-MM-DD HH:MM`)
    let daily_key = compute_due_daily_key(&settings.codex_warmup_daily_time, now_utc);
    let already_ran_daily = daily_key
        .as_deref()
        .is_some_and(|dk| prev_5h.and_then(|p| p.last_daily_key.as_deref()) == Some(dk));

    if let Some(dk) = daily_key {
        if !already_ran_daily && chain_unlocked {
            return WarmupDecision {
                should_warmup: true,
                reason: format!("命中每日定时开窗 ({})", settings.codex_warmup_daily_time),
                daily_key: Some(dk),
                windows: vec!["5h".to_owned()],
            };
        }
    }

    // 2. Check on-reset warmup (with `heldForDay` deferral)
    if settings.codex_warmup_on_reset && chain_unlocked {
        if is_held_for_daily_start(&settings.codex_warmup_daily_time, now_utc) {
            return WarmupDecision {
                should_warmup: false,
                reason: format!(
                    "临近每日开窗时间（{}），已暂缓本次重置预热",
                    settings.codex_warmup_daily_time
                ),
                daily_key: None,
                windows: Vec::new(),
            };
        }

        let already_warmed_same_reset = prev_5h
            .and_then(|p| p.last_resets_at.as_deref())
            .is_some_and(|prev_r| h5_reset_at == Some(prev_r) && prev_5h.and_then(|p| p.warmed_at.as_ref()).is_some());

        if !already_warmed_same_reset {
            return WarmupDecision {
                should_warmup: true,
                reason: "检测到空闲/已重置窗口，执行开窗预热".to_owned(),
                daily_key: None,
                windows: vec!["5h".to_owned()],
            };
        }
    }

    WarmupDecision {
        should_warmup: false,
        reason: if !chain_unlocked {
            format!(
                "等待前置账号消耗达到 {}% 阈值后接力",
                settings.codex_warmup_chain_threshold
            )
        } else {
            "本周期已预热，无需重复发送".to_owned()
        },
        daily_key: None,
        windows: Vec::new(),
    }
}

/// Computes the next exponential backoff timestamp when a warmup completes but the window remains idle.
pub fn compute_next_idle_retry(idle_retries: i64, now_utc: DateTime<Utc>) -> String {
    let shift = u32::try_from(idle_retries.clamp(0, 8)).unwrap_or(0);
    let secs = (WARM_RETRY_BASE_SECS.saturating_mul(1_i64 << shift)).min(WARM_RETRY_MAX_SECS);
    (now_utc + chrono::Duration::seconds(secs)).to_rfc3339()
}

/// Checks whether the 5h window is still idle (unstarted or expired), matching Magpie's
/// `idle(w, now)` rule: `used == 0%` AND (`reset_at` unknown, already passed, or floating
/// within `warmSlack` of a full 5h span). A 0%-rounded window whose `reset_at` is actively
/// counting down (`0 < reset_at - now < 5h - 10m`) is treated as already started.
fn is_window_idle(remaining_pct: Option<i32>, reset_at_iso: Option<&str>, now_utc: DateTime<Utc>) -> bool {
    if let Some(rem) = remaining_pct {
        if rem < 100 {
            return false;
        }
    }
    let Some(iso) = reset_at_iso else {
        return true;
    };
    let Ok(reset_dt) = DateTime::parse_from_rfc3339(iso) else {
        return true;
    };
    let until_reset_secs = reset_dt
        .with_timezone(&Utc)
        .signed_duration_since(now_utc)
        .num_seconds();
    until_reset_secs <= 0 || until_reset_secs >= FIVE_HOURS_SECS - WARM_IDLE_SLACK_SECS
}

fn compute_due_daily_key(daily_hhmm: &str, now_utc: DateTime<Utc>) -> Option<String> {
    let target_time = NaiveTime::parse_from_str(daily_hhmm.trim(), "%H:%M").ok()?;
    let now_local = now_utc.with_timezone(&Local);
    let today_target_naive = now_local.date_naive().and_time(target_time);
    let target_local = Local.from_local_datetime(&today_target_naive).earliest()?;
    let diff = now_local.signed_duration_since(target_local).num_seconds();
    if (0..=DAILY_SLACK_SECS).contains(&diff) {
        Some(target_local.format("%Y-%m-%d %H:%M").to_string())
    } else {
        None
    }
}

fn is_held_for_daily_start(daily_hhmm: &str, now_utc: DateTime<Utc>) -> bool {
    let Ok(target_time) = NaiveTime::parse_from_str(daily_hhmm.trim(), "%H:%M") else {
        return false;
    };
    let now_local = now_utc.with_timezone(&Local);
    let today_naive = now_local.date_naive().and_time(target_time);
    let Some(mut next_local) = Local.from_local_datetime(&today_naive).earliest() else {
        return false;
    };
    if next_local <= now_local {
        let tomorrow = now_local.date_naive() + chrono::Days::new(1);
        let Some(t) = Local
            .from_local_datetime(&tomorrow.and_time(target_time))
            .earliest()
        else {
            return false;
        };
        next_local = t;
    }
    let until_secs = next_local.signed_duration_since(now_local).num_seconds();
    until_secs > 0 && until_secs < FIVE_HOURS_SECS
}

/// Ranks official Codex model slugs for minimal-cost warmup, preferring lightweight tiers
/// (`luna` / `mini` / `spark`) over mid-tier (`sol` / `terra`) and general flagship models.
pub fn pick_warmup_model_candidates(official_models: &[ModelCatalogEntry]) -> Vec<String> {
    let items: Vec<(&str, i64)> = official_models
        .iter()
        .filter(|m| m.source_type == "official" && m.available && m.visible)
        .map(|m| (m.model_id.as_str(), m.sort_order))
        .collect();
    rank_warmup_slugs(items)
}

fn rank_warmup_slugs(mut items: Vec<(&str, i64)>) -> Vec<String> {
    items.sort_by_key(|(_, order)| *order);

    let mut ranked: Vec<String> = Vec::new();
    let mut push_unique = |slug: &str| {
        let trimmed = slug.trim();
        if !trimmed.is_empty() && !ranked.iter().any(|s| s.eq_ignore_ascii_case(trimmed)) {
            ranked.push(trimmed.to_owned());
        }
    };

    for &(slug, _) in &items {
        let lower = slug.to_ascii_lowercase();
        if lower.contains("luna") || lower.contains("mini") || lower.contains("spark") {
            push_unique(slug);
        }
    }
    for &(slug, _) in &items {
        let lower = slug.to_ascii_lowercase();
        if lower.contains("sol") || lower.contains("terra") {
            push_unique(slug);
        }
    }
    for &(slug, _) in &items {
        push_unique(slug);
    }
    ranked
}

fn load_cached_official_model_slugs(cache_path: &Path) -> Vec<String> {
    let Ok(raw) = std::fs::read_to_string(cache_path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let Some(arr) = val.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };

    let items: Vec<(&str, i64)> = arr
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            let slug = item
                .get("slug")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?;
            let hidden = item
                .get("visibility")
                .and_then(Value::as_str)
                .is_some_and(|v| v.eq_ignore_ascii_case("hide"));
            if hidden {
                return None;
            }
            let priority = item
                .get("priority")
                .and_then(Value::as_i64)
                .unwrap_or(idx as i64);
            Some((slug, priority))
        })
        .collect();
    rank_warmup_slugs(items)
}

struct WarmupCatalogContext {
    candidates: Vec<String>,
    instructions_by_slug: std::collections::HashMap<String, String>,
}

fn parse_official_instructions_map(bytes: &[u8]) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let Ok(val) = serde_json::from_slice::<Value>(bytes) else {
        return map;
    };
    let Some(arr) = val.get("models").and_then(Value::as_array) else {
        return map;
    };
    for item in arr {
        let Some(slug) = item
            .get("slug")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let prompt = item
            .pointer("/model_messages/instructions_template")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                item.get("base_instructions")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        if let Some(p) = prompt {
            map.insert(slug.to_ascii_lowercase(), p.to_owned());
        }
    }
    map
}

async fn resolve_warmup_catalog_context(
    blob: &CodexCredentialBlob,
    official_models: &[ModelCatalogEntry],
    official_cache_path: Option<&Path>,
) -> WarmupCatalogContext {
    let mut candidates = pick_warmup_model_candidates(official_models);
    let mut instructions_by_slug = official_cache_path
        .and_then(|p| std::fs::read(p).ok())
        .map(|bytes| parse_official_instructions_map(&bytes))
        .unwrap_or_default();

    if candidates.is_empty() {
        if let Some(cache_path) = official_cache_path {
            candidates = load_cached_official_model_slugs(cache_path);
        }
    }

    if candidates.is_empty() || instructions_by_slug.is_empty() {
        if let Ok((fetched, raw_bytes)) = fetch_official_codex_models(blob, None).await {
            if candidates.is_empty() {
                let items: Vec<(&str, i64)> = fetched
                    .iter()
                    .filter(|m| m.visible)
                    .map(|m| (m.slug.as_str(), m.priority))
                    .collect();
                candidates = rank_warmup_slugs(items);
            }
            if instructions_by_slug.is_empty() {
                instructions_by_slug = parse_official_instructions_map(&raw_bytes);
            }
        }
    }

    WarmupCatalogContext {
        candidates,
        instructions_by_slug,
    }
}

fn build_warmup_http_payload(model: &str, instructions: &str, session_id: &str) -> Value {
    // Matches Magpie's `warmCodex` + `codexBodyOf` schema for `chatgpt.com/backend-api/codex/responses`:
    // omits `max_output_tokens` (rejected with HTTP 400), sends the model's official instructions,
    // `type: "message"` user input, low reasoning effort, `store: false`, `stream: true`.
    let clean_instructions = if instructions.trim().is_empty() {
        FALLBACK_CODEX_INSTRUCTIONS
    } else {
        instructions
    };
    serde_json::json!({
        "model": model,
        "instructions": clean_instructions,
        "input": [{
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": WARMUP_PROMPT}]
        }],
        "reasoning": { "effort": "low" },
        "store": false,
        "stream": true,
        "tool_choice": "auto",
        "parallel_tool_calls": true,
        "text": { "verbosity": "medium" },
        "prompt_cache_key": session_id
    })
}

fn extract_upstream_error_message(body: &str) -> Option<String> {
    if let Ok(val) = serde_json::from_str::<Value>(body) {
        if let Some(msg) = val
            .pointer("/error/message")
            .or_else(|| val.pointer("/detail/message"))
            .or_else(|| val.get("detail"))
            .or_else(|| val.get("message"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(msg.chars().take(180).collect());
        }
    }
    let trimmed = body.trim();
    if trimmed.is_empty() || trimmed.starts_with('<') {
        None
    } else {
        Some(trimmed.chars().take(180).collect())
    }
}

/// Sends a minimal official request to start the account's rolling 5h window timer.
/// Follows `yetone/magpie`'s `codex_warmup.go` (`warmCodex` + `codexSign` + `codexBody`):
/// 1) Direct official HTTPS `POST https://chatgpt.com/backend-api/codex/responses` with the
///    account's cheapest live official model (`mini` / `luna` / `spark`), official instructions,
///    matching Codex headers (`originator`, `User-Agent`, `version`, `session-id`, `thread-id`,
///    `X-Codex-Routing-Hint`), and drains the SSE stream to completion (~1–2s, no subprocess).
/// 2) Falls back to isolated official `codex exec` CLI if direct HTTPS hits a 403/client gate
///    and the official CLI binary is installed locally.
pub async fn send_codex_warmup_ping(
    blob: &CodexCredentialBlob,
    official_models: &[ModelCatalogEntry],
    official_cache_path: Option<&Path>,
) -> AppResult<()> {
    let ctx = resolve_warmup_catalog_context(blob, official_models, official_cache_path).await;
    let http_models: Vec<String> = if ctx.candidates.is_empty() {
        vec!["gpt-6-luna".to_owned(), "gpt-6.3-astra".to_owned()]
    } else {
        ctx.candidates.iter().take(2).cloned().collect()
    };

    let mut last_err: Option<AppError> = None;
    let mut should_try_cli_fallback = false;

    for model in &http_models {
        let instructions = ctx
            .instructions_by_slug
            .get(&model.to_ascii_lowercase())
            .map(String::as_str)
            .unwrap_or(FALLBACK_CODEX_INSTRUCTIONS);
        match send_codex_warmup_http(blob, model, instructions).await {
            Ok(()) => return Ok(()),
            Err((status_code, err)) => {
                let err_text = err.to_string();
                let retryable_model = is_model_rejection(&err_text);
                if status_code == Some(403) || status_code == Some(400) {
                    should_try_cli_fallback = true;
                }
                last_err = Some(err);
                if !retryable_model {
                    break;
                }
            }
        }
    }

    if should_try_cli_fallback {
        if let Some(codex_bin) = resolve_official_codex_cli() {
            let preferred_model = ctx.candidates.first().map(String::as_str);
            if run_codex_cli_warmup(&codex_bin, blob, preferred_model)
                .await
                .is_ok()
                || (preferred_model.is_some()
                    && run_codex_cli_warmup(&codex_bin, blob, None).await.is_ok())
            {
                return Ok(());
            }
        }
    }

    Err(last_err.unwrap_or_else(|| AppError::InvalidInput("预热请求失败".to_owned())))
}

fn is_model_rejection(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("model")
        && (lower.contains("not supported")
            || lower.contains("does not exist")
            || lower.contains("not found")
            || lower.contains("unknown")
            || lower.contains("unavailable"))
}

async fn run_codex_cli_warmup(
    codex_bin: &Path,
    blob: &CodexCredentialBlob,
    model: Option<&str>,
) -> AppResult<()> {
    let temp_root = tempfile::Builder::new()
        .prefix("switchyard-warmup-")
        .tempdir()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(temp_root.path(), std::fs::Permissions::from_mode(0o700));
    }

    let isolated_codex_home = temp_root.path().join("codex-home");
    let isolated_work_dir = temp_root.path().join("work");
    std::fs::create_dir_all(&isolated_codex_home)?;
    std::fs::create_dir_all(&isolated_work_dir)?;
    write_codex_auth_at(&isolated_codex_home, blob)?;

    let mut cmd = {
        #[cfg(target_os = "windows")]
        {
            let is_cmd_shim = codex_bin
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
            let mut c = if is_cmd_shim {
                let mut wrapper = Command::new("cmd.exe");
                wrapper.arg("/C").arg(codex_bin);
                wrapper
            } else {
                Command::new(codex_bin)
            };
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            c.creation_flags(CREATE_NO_WINDOW);
            c
        }
        #[cfg(not(target_os = "windows"))]
        {
            Command::new(codex_bin)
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
        .arg(&isolated_work_dir);

    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.args(["-m", m]);
    }

    cmd.args(["--effort", "low", WARMUP_PROMPT])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .map_err(|e| AppError::InvalidInput(format!("启动官方 Codex CLI 预热失败: {e}")))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AppError::InvalidInput("无法读取官方 Codex CLI 预热输出".to_owned()))?;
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
                if buf.len() > 2000 {
                    break;
                }
            }
        }
        buf
    });

    let mut cli_error: Option<String> = None;
    let mut saw_turn_complete = false;

    let wait_res = tokio::time::timeout(WARMUP_CLI_TIMEOUT, async {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim();
            if !trimmed.starts_with('{') {
                continue;
            }
            let Ok(ev) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let ev_type = ev.get("type").and_then(Value::as_str).unwrap_or_default();
            if ev_type == "turn.completed" {
                saw_turn_complete = true;
            } else if ev_type == "error" || ev_type == "turn.failed" {
                if let Some(msg) = ev
                    .get("message")
                    .or_else(|| ev.pointer("/error/message"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    cli_error = Some(msg.chars().take(180).collect());
                }
            }
        }
        child.wait().await
    })
    .await;

    let status = match wait_res {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            return Err(AppError::InvalidInput(format!("等待预热进程结束失败: {e}")));
        }
        Err(_) => {
            let _ = child.kill().await;
            return Err(AppError::InvalidInput("官方 Codex CLI 预热超时（超过 45 秒）".to_owned()));
        }
    };

    let stderr_text = stderr_task.await.unwrap_or_default();

    if status.success() && cli_error.is_none() {
        return Ok(());
    }
    if saw_turn_complete && cli_error.is_none() {
        return Ok(());
    }

    let detail = cli_error
        .or_else(|| {
            stderr_text
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .map(|l| l.trim().chars().take(180).collect())
        })
        .unwrap_or_else(|| format!("官方 Codex CLI 预热异常退出 (code {:?})", status.code()));
    Err(AppError::InvalidInput(detail))
}

async fn send_codex_warmup_http(
    blob: &CodexCredentialBlob,
    model: &str,
    instructions: &str,
) -> Result<(), (Option<u16>, AppError)> {
    let client = Client::builder()
        .timeout(WARMUP_HTTP_TIMEOUT)
        .build()
        .map_err(|e| (None, AppError::InvalidInput(format!("创建预热 HTTP 客户端失败: {e}"))))?;

    let session_id = Uuid::new_v4().to_string();
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert("originator", HeaderValue::from_static(CODEX_ORIGINATOR));
    if let Ok(ua) = HeaderValue::from_str(&codex_user_agent()) {
        headers.insert(USER_AGENT, ua);
    }
    if let Ok(ver) = HeaderValue::from_str(codex_client_version()) {
        headers.insert("version", ver);
    }
    if let Ok(sid) = HeaderValue::from_str(&session_id) {
        headers.insert("session-id", sid.clone());
        headers.insert("thread-id", sid);
    }
    if let Ok(hint) = HeaderValue::from_str(&format!("model={model}")) {
        headers.insert("x-codex-routing-hint", hint);
    }
    let bearer = HeaderValue::from_str(&format!("Bearer {}", blob.access_token))
        .map_err(|_| (None, AppError::InvalidInput("Authorization 头无效".to_owned())))?;
    headers.insert(AUTHORIZATION, bearer);
    if let Some(ref acct_id) = blob.account_id {
        let trimmed = acct_id.trim();
        if !trimmed.is_empty() {
            if let Ok(v) = HeaderValue::from_str(trimmed) {
                headers.insert("chatgpt-account-id", v);
            }
        }
    }

    let payload = build_warmup_http_payload(model, instructions, &session_id);

    let mut resp = client
        .post(WARMUP_ENDPOINT)
        .headers(headers)
        .json(&payload)
        .send()
        .await
        .map_err(|e| (None, AppError::InvalidInput(format!("预热请求失败: {e}"))))?;

    let status = resp.status();
    if !status.is_success() {
        let code = status.as_u16();
        let body = resp.text().await.unwrap_or_default();
        let detail = extract_upstream_error_message(&body);
        return Err((
            Some(code),
            AppError::InvalidInput(match detail {
                Some(msg) => format!("预热请求返回 HTTP {code}: {msg}"),
                None => format!("预热请求返回 HTTP {code}"),
            }),
        ));
    }

    // Drain the SSE stream to completion (capped at 1 MiB, matching Magpie's `warmCodex`)
    // so the backend finishes the turn and reliably starts the 5h window timer.
    let mut drained = 0usize;
    while let Ok(Some(chunk)) = resp.chunk().await {
        drained = drained.saturating_add(chunk.len());
        if drained >= WARMUP_MAX_DRAIN_BYTES {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{CodexQuotaSummary, PlatformKind};

    fn sample_account(h5: Option<i32>, wk: Option<i32>) -> AccountSummary {
        AccountSummary {
            id: "a1".to_owned(),
            platform: PlatformKind::Codex,
            canonical_identity: "dev@example.test".to_owned(),
            display_name: "dev@example.test".to_owned(),
            email: "dev@example.test".to_owned(),
            note: None,
            has_password: false,
            has_2fa: false,
            has_sensitive_note: false,
            has_oauth_credential: true,
            is_active: false,
            plan_type: Some("plus".to_owned()),
            token_generation: 1,
            requires_reauth: false,
            reauth_reason: None,
            enabled: true,
            last_checked_at: None,
            created_at: "2026-12-24T00:00:00Z".to_owned(),
            quota: Some(CodexQuotaSummary {
                hourly_remaining_percent: h5,
                hourly_reset_at: None,
                weekly_remaining_percent: wk,
                weekly_reset_at: None,
                collected_at: None,
            }),
            quota_groups: Vec::new(),
        }
    }

    #[test]
    fn warmup_should_skip_exhausted_account_when_paid_credit_guard_is_on() {
        let acc = sample_account(Some(0), Some(40));
        let settings = AppSettings {
            codex_warmup_enabled: true,
            codex_warmup_skip_paid_credits: true,
            ..AppSettings::default()
        };
        let decision = evaluate_codex_warmup(&acc, &settings, None, true, Utc::now());
        assert!(!decision.should_warmup);
        assert!(decision.reason.contains("Credits"));
    }

    #[test]
    fn warmup_should_stop_after_max_failed_tries() {
        let acc = sample_account(Some(100), Some(100));
        let settings = AppSettings {
            codex_warmup_enabled: true,
            codex_warmup_on_reset: true,
            codex_warmup_daily_time: "".to_owned(),
            ..AppSettings::default()
        };
        let prev = WarmupWindowRecord {
            failed_count: WARM_MAX_TRIES,
            ..WarmupWindowRecord::default()
        };
        let decision = evaluate_codex_warmup(&acc, &settings, Some(&prev), true, Utc::now());
        assert!(!decision.should_warmup);
        assert!(decision.reason.contains("上限"));
    }

    #[test]
    fn warmup_should_trigger_on_idle_account_when_chain_unlocked() {
        let acc = sample_account(Some(100), Some(100));
        let settings = AppSettings {
            codex_warmup_enabled: true,
            codex_warmup_on_reset: true,
            codex_warmup_daily_time: "".to_owned(),
            ..AppSettings::default()
        };
        let decision = evaluate_codex_warmup(&acc, &settings, None, true, Utc::now());
        assert!(decision.should_warmup);
    }

    #[test]
    fn idle_retry_backoff_should_double_and_cap_at_4_hours() {
        let now = Utc::now();
        let r0 = DateTime::parse_from_rfc3339(&compute_next_idle_retry(0, now)).unwrap();
        let r5 = DateTime::parse_from_rfc3339(&compute_next_idle_retry(5, now)).unwrap();
        assert_eq!(r0.signed_duration_since(now).num_seconds(), 15 * 60);
        assert_eq!(r5.signed_duration_since(now).num_seconds(), 4 * 3600);
    }

    #[test]
    fn pick_warmup_model_candidates_should_prefer_lightweight_visible_official_models() {
        let mk = |slug: &str, visible: bool, order: i64, source: &str| ModelCatalogEntry {
            id: slug.to_owned(),
            source_type: source.to_owned(),
            source_id: source.to_owned(),
            source_name: source.to_owned(),
            model_id: slug.to_owned(),
            display_name: slug.to_owned(),
            context_window: None,
            visible,
            is_default: false,
            sort_order: order,
            favorite: false,
            group_name: None,
            available: true,
        };
        let models = vec![
            mk("gpt-6.3-astra", true, 1, "official"),
            mk("gpt-6.2-sol", true, 3, "official"),
            mk("gpt-6-luna", true, 9, "official"),
            mk("gpt-5.6-luna", true, 12, "official"),
            mk("gpt-5.6-sol", false, 10, "official"),
            mk("deepseek-mini", true, 0, "provider"),
        ];
        let picked = pick_warmup_model_candidates(&models);
        assert_eq!(
            picked,
            vec!["gpt-6-luna", "gpt-5.6-luna", "gpt-6.2-sol", "gpt-6.3-astra"]
        );
    }

    #[test]
    fn build_warmup_http_payload_should_match_magpie_codex_body_schema() {
        let payload = build_warmup_http_payload("gpt-6-luna", "Official Codex prompt", "sess-1");
        assert_eq!(payload["model"], "gpt-6-luna");
        assert_eq!(payload["instructions"], "Official Codex prompt");
        assert!(payload.get("max_output_tokens").is_none());
        assert_eq!(payload["input"][0]["type"], "message");
        assert_eq!(payload["input"][0]["content"][0]["text"], "hi");
        assert_eq!(payload["reasoning"]["effort"], "low");
        assert_eq!(payload["tool_choice"], "auto");
        assert_eq!(payload["parallel_tool_calls"], true);
        assert_eq!(payload["text"]["verbosity"], "medium");
        assert_eq!(payload["prompt_cache_key"], "sess-1");
        assert_eq!(payload["stream"], true);
        assert_eq!(payload["store"], false);
    }

    #[test]
    fn is_window_idle_should_distinguish_floating_unstarted_window_from_active_ticking_window() {
        let now = Utc::now();
        // No reset timestamp + 100% remaining -> idle
        assert!(is_window_idle(Some(100), None, now));
        // Floating full 5h reset (4h58m away) + 100% remaining -> still idle
        let floating = (now + chrono::Duration::minutes(298)).to_rfc3339();
        assert!(is_window_idle(Some(100), Some(&floating), now));
        // Actively ticking 5h window (4h20m left) even when 0%-rounded -> NOT idle
        let ticking = (now + chrono::Duration::minutes(260)).to_rfc3339();
        assert!(!is_window_idle(Some(100), Some(&ticking), now));
        // Expired reset timestamp -> idle again
        let expired = (now - chrono::Duration::minutes(1)).to_rfc3339();
        assert!(is_window_idle(Some(100), Some(&expired), now));
        // Any usage (< 100% remaining) -> NOT idle
        assert!(!is_window_idle(Some(99), Some(&floating), now));
    }
}
