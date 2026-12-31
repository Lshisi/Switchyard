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

use crate::adapters::antigravity::warmup::AntigravityQuotaFamily;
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
const WEEKLY_IDLE_SLACK_SECS: i64 = 15 * 60;
const RESET_MATCH_TOLERANCE_SECS: i64 = 120;
pub const FIVE_HOURS_SECS: i64 = 5 * 3600;
pub const SEVEN_DAYS_SECS: i64 = 7 * 24 * 3600;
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WarmupChainContext {
    /// True for the first usable account in the ordered chain (the currently active Codex
    /// account if one is active, otherwise the first enabled usable account).
    pub is_primary: bool,
    /// Preceding usable account's 5h consumed percentage (`0..=100`), when `!is_primary`.
    pub prev_used_percent: Option<i32>,
    /// True when the preceding usable account's weekly quota is exhausted (`0%` remaining).
    pub prev_weekly_exhausted: bool,
}

impl WarmupChainContext {
    /// Standalone / primary (index 0) account context.
    pub const fn primary() -> Self {
        Self {
            is_primary: true,
            prev_used_percent: None,
            prev_weekly_exhausted: false,
        }
    }
}

/// Rotates Codex accounts so the currently active usable official account sits at index 0
/// while preserving circular order for the remaining accounts.
pub fn order_codex_accounts_for_warmup(mut accounts: Vec<AccountSummary>) -> Vec<AccountSummary> {
    if let Some(active_pos) = accounts.iter().position(|a| {
        a.is_active && a.enabled && a.has_oauth_credential && !a.requires_reauth
    }) {
        accounts.rotate_left(active_pos);
    }
    accounts
}

/// Stateful helper that tracks primary vs follower position and predecessor quota consumption
/// across ordered Codex accounts.
#[derive(Debug, Default)]
pub struct WarmupChainTracker {
    seen_usable: usize,
    prev_used_pct: Option<i32>,
    prev_weekly_exhausted: bool,
}

impl WarmupChainTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Computes the chain context for `account` and advances the tracker if `account` is usable.
    pub fn context_and_advance(&mut self, account: &AccountSummary) -> WarmupChainContext {
        let usable = account.enabled && account.has_oauth_credential && !account.requires_reauth;
        if !usable {
            return WarmupChainContext::primary();
        }

        let is_primary = self.seen_usable == 0;
        let ctx = WarmupChainContext {
            is_primary,
            prev_used_percent: if is_primary { None } else { self.prev_used_pct },
            prev_weekly_exhausted: !is_primary && self.prev_weekly_exhausted,
        };

        let h5_used = account
            .quota
            .as_ref()
            .and_then(|q| q.hourly_remaining_percent)
            .map(|rem| (100 - rem).clamp(0, 100))
            .unwrap_or(0);
        let weekly_exhausted = account
            .quota
            .as_ref()
            .and_then(|q| q.weekly_remaining_percent)
            .is_some_and(|rem| rem <= 0);

        self.seen_usable += 1;
        self.prev_used_pct = Some(h5_used);
        self.prev_weekly_exhausted = weekly_exhausted;

        ctx
    }
}

/// Returns true when a recorded reset timestamp has already passed at `now_utc`.
pub fn is_prev_reset_expired(prev_reset_iso: Option<&str>, now_utc: DateTime<Utc>) -> bool {
    prev_reset_iso
        .and_then(|iso| DateTime::parse_from_rfc3339(iso).ok())
        .is_some_and(|dt| dt.with_timezone(&Utc) <= now_utc)
}

/// Evaluates whether a Codex account's 5h window is due for warmup at `now_utc` using two
/// independent mechanisms:
/// 1) **Scheduled / On-Reset Warmup** (`settings.codex_warmup_enabled`):
///    Applies according to `settings.codex_warmup_scope` (`"active_only"` or `"all"`),
///    honoring daily start time, on-reset trigger, and `heldForDay` deferral.
/// 2) **Multi-Account Relay Warmup** (`settings.codex_warmup_relay_enabled`):
///    Applies independently to non-primary idle accounts whenever the preceding usable account's
///    5h usage reaches `settings.codex_warmup_chain_threshold` (or its weekly quota is exhausted).
///
/// Both mechanisms share safety guards: paid-credit exhaustion guard, `WARM_MAX_TRIES` (3)
/// per reset cycle, same-reset deduplication (±120s jitter tolerance), and exponential backoff.
pub fn evaluate_codex_warmup(
    account: &AccountSummary,
    settings: &AppSettings,
    prev_5h: Option<&WarmupWindowRecord>,
    chain: WarmupChainContext,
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
        let prev_expired = is_prev_reset_expired(prev.last_resets_at.as_deref(), now_utc);
        if prev.failed_count >= WARM_MAX_TRIES && !prev_expired {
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

    let already_warmed_same_reset = prev_5h.is_some_and(|p| {
        p.warmed_at.is_some()
            && same_reset_window(p.last_resets_at.as_deref(), h5_reset_at)
    });

    // 1. Independent Scheduled / On-Reset Warmup
    let scope_all = settings.codex_warmup_scope.eq_ignore_ascii_case("all");
    let in_scheduled_scope = settings.codex_warmup_enabled && (scope_all || chain.is_primary);
    let scheduled_wait_reason: Option<String> = if in_scheduled_scope {
        let daily_time = settings.codex_warmup_daily_time.trim();
        let daily_key = compute_due_daily_key(daily_time, now_utc);
        let already_ran_daily = daily_key
            .as_deref()
            .is_some_and(|dk| prev_5h.and_then(|p| p.last_daily_key.as_deref()) == Some(dk));

        if let Some(dk) = daily_key {
            if !already_ran_daily && !already_warmed_same_reset {
                return WarmupDecision {
                    should_warmup: true,
                    reason: format!("命中每日定时开窗 ({daily_time})"),
                    daily_key: Some(dk),
                    windows: vec!["5h".to_owned()],
                };
            }
        }

        if settings.codex_warmup_on_reset {
            if is_held_for_daily_start(daily_time, now_utc) {
                Some(format!("临近每日开窗时间（{daily_time}），已暂缓本次重置预热"))
            } else if !already_warmed_same_reset {
                return WarmupDecision {
                    should_warmup: true,
                    reason: "检测到空闲/已重置窗口，执行开窗预热".to_owned(),
                    daily_key: None,
                    windows: vec!["5h".to_owned()],
                };
            } else {
                Some("本周期已预热，无需重复发送".to_owned())
            }
        } else if already_warmed_same_reset || already_ran_daily {
            Some("本周期已预热，无需重复发送".to_owned())
        } else if !daily_time.is_empty() {
            Some(describe_daily_wait_reason(daily_time, prev_5h, now_utc))
        } else {
            Some("未配置每日定时时间".to_owned())
        }
    } else {
        None
    };

    // 2. Independent Multi-Account Relay Warmup
    let in_relay_scope = settings.codex_warmup_relay_enabled && !chain.is_primary;
    let relay_wait_reason: Option<String> = if in_relay_scope {
        let threshold = settings.codex_warmup_chain_threshold.clamp(1, 100) as i32;
        let threshold_met = chain.prev_weekly_exhausted
            || chain.prev_used_percent.is_some_and(|used| used >= threshold);

        if threshold_met {
            if !already_warmed_same_reset {
                let reason = if chain.prev_weekly_exhausted {
                    "前置账号周额度已耗尽，执行接力预热".to_owned()
                } else if let Some(used) = chain.prev_used_percent {
                    format!("前置账号 5h 已用 {used}%（达 {threshold}% 阈值），执行接力预热")
                } else {
                    format!("前置账号消耗已达 {threshold}% 阈值，执行接力预热")
                };
                return WarmupDecision {
                    should_warmup: true,
                    reason,
                    daily_key: None,
                    windows: vec!["5h".to_owned()],
                };
            }
            Some("本周期已预热，无需重复发送".to_owned())
        } else {
            Some(match chain.prev_used_percent {
                Some(used) => format!(
                    "等待前置账号 5h 消耗达到 {threshold}%（当前已用 {used}%，剩 {}%）",
                    (100 - used).clamp(0, 100)
                ),
                None => format!("等待前置账号 5h 消耗达到 {threshold}% 阈值后接力"),
            })
        }
    } else {
        None
    };

    let reason = match (scheduled_wait_reason, relay_wait_reason) {
        (Some(sched), Some(relay)) if sched == relay => sched,
        (Some(sched), Some(relay)) => format!("{sched}；{relay}"),
        (Some(sched), None) => sched,
        (None, Some(relay)) => relay,
        (None, None) => {
            if !settings.codex_warmup_enabled && !settings.codex_warmup_relay_enabled {
                "定时预热与多号接力均未开启".to_owned()
            } else if settings.codex_warmup_enabled && !chain.is_primary {
                "定时预热仅对当前活跃号生效，多号接力未开启".to_owned()
            } else {
                "主号未开启定时预热（多号接力仅作用于后续备用号）".to_owned()
            }
        }
    };

    WarmupDecision {
        should_warmup: false,
        reason,
        daily_key: None,
        windows: Vec::new(),
    }
}

fn same_reset_window(prev_reset_iso: Option<&str>, current_reset_iso: Option<&str>) -> bool {
    let (Some(prev_iso), Some(cur_iso)) = (prev_reset_iso, current_reset_iso) else {
        return false;
    };
    match (
        DateTime::parse_from_rfc3339(prev_iso),
        DateTime::parse_from_rfc3339(cur_iso),
    ) {
        (Ok(prev_dt), Ok(cur_dt)) => {
            prev_dt
                .with_timezone(&Utc)
                .signed_duration_since(cur_dt.with_timezone(&Utc))
                .num_seconds()
                .abs()
                <= RESET_MATCH_TOLERANCE_SECS
        }
        _ => prev_iso == cur_iso,
    }
}

fn describe_daily_wait_reason(
    daily_hhmm: &str,
    prev_5h: Option<&WarmupWindowRecord>,
    now_utc: DateTime<Utc>,
) -> String {
    let Ok(target_time) = NaiveTime::parse_from_str(daily_hhmm.trim(), "%H:%M") else {
        return "每日定时时间格式无效".to_owned();
    };
    let now_local = now_utc.with_timezone(&Local);
    let today_target_naive = now_local.date_naive().and_time(target_time);
    let Some(target_local) = Local.from_local_datetime(&today_target_naive).earliest() else {
        return format!("等待每日定时开窗 ({daily_hhmm})");
    };
    let today_key = target_local.format("%Y-%m-%d %H:%M").to_string();
    if prev_5h.and_then(|p| p.last_daily_key.as_deref()) == Some(today_key.as_str()) {
        format!("今日 {daily_hhmm} 已定时预热，等待明日")
    } else if now_local < target_local {
        format!("等待每日定时开窗 ({daily_hhmm})")
    } else {
        format!("已过今日定时窗口 ({daily_hhmm})，等待明日或手动预热")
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

fn is_weekly_window_idle(
    remaining_pct: Option<i32>,
    reset_at_iso: Option<&str>,
    now_utc: DateTime<Utc>,
) -> bool {
    let Some(rem) = remaining_pct else {
        return false;
    };
    if rem < 100 {
        return false;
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
    until_reset_secs <= 0 || until_reset_secs >= SEVEN_DAYS_SECS - WEEKLY_IDLE_SLACK_SECS
}

/// Checks whether a previous warmup already covers the current reset window,
/// including Google Antigravity's case where full idle buckets omit `resetTime`.
fn already_warmed_in_cycle(
    prev: Option<&WarmupWindowRecord>,
    current_reset_iso: Option<&str>,
    cycle_secs: i64,
    now_utc: DateTime<Utc>,
) -> bool {
    let Some(record) = prev else {
        return false;
    };
    let Some(warmed_iso) = record.warmed_at.as_deref() else {
        return false;
    };
    match (record.last_resets_at.as_deref(), current_reset_iso) {
        (Some(prev_reset), Some(cur_reset)) => same_reset_window(Some(prev_reset), Some(cur_reset)),
        (Some(prev_reset), None) => !is_prev_reset_expired(Some(prev_reset), now_utc),
        (None, _) => DateTime::parse_from_rfc3339(warmed_iso).is_ok_and(|warmed_dt| {
            now_utc
                .signed_duration_since(warmed_dt.with_timezone(&Utc))
                .num_seconds()
                < cycle_secs + RESET_MATCH_TOLERANCE_SECS
        }),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AntigravityFamilyQuota {
    pub h5_remaining_percent: Option<i32>,
    pub h5_reset_at: Option<String>,
    pub weekly_remaining_percent: Option<i32>,
    pub weekly_reset_at: Option<String>,
}

impl AntigravityFamilyQuota {
    pub fn has_any_quota(&self) -> bool {
        self.h5_remaining_percent.is_some() || self.weekly_remaining_percent.is_some()
    }
}

/// Extracts 5h & weekly quota buckets for a specific Antigravity quota family (`Gemini` or `Claude / GPT`).
pub fn extract_antigravity_family_quota(
    account: &AccountSummary,
    family: AntigravityQuotaFamily,
) -> AntigravityFamilyQuota {
    let mut out = AntigravityFamilyQuota::default();
    for g in &account.quota_groups {
        let lower = g.group_name.to_ascii_lowercase();
        let group_family = if lower.contains("claude") || lower.contains("gpt") {
            AntigravityQuotaFamily::Claude
        } else {
            AntigravityQuotaFamily::Gemini
        };
        if group_family != family {
            continue;
        }
        if lower.contains("5h") {
            out.h5_remaining_percent = Some(g.remaining_percent);
            out.h5_reset_at = g.reset_at.clone();
        } else if lower.contains("周") || lower.contains("week") {
            out.weekly_remaining_percent = Some(g.remaining_percent);
            out.weekly_reset_at = g.reset_at.clone();
        } else if out.h5_remaining_percent.is_none() {
            out.h5_remaining_percent = Some(g.remaining_percent);
            out.h5_reset_at = g.reset_at.clone();
        }
    }
    out
}

pub fn antigravity_target_families(target_group: &str) -> Vec<AntigravityQuotaFamily> {
    match target_group.trim().to_ascii_lowercase().as_str() {
        "claude" => vec![AntigravityQuotaFamily::Claude],
        "both" => vec![AntigravityQuotaFamily::Gemini, AntigravityQuotaFamily::Claude],
        _ => vec![AntigravityQuotaFamily::Gemini],
    }
}

pub fn antigravity_window_state_key(family: AntigravityQuotaFamily, is_weekly: bool) -> String {
    let period = if is_weekly { "weekly" } else { "5h" };
    format!("agy:{}:{period}", family.key())
}

pub fn parse_antigravity_window_token(token: &str) -> Option<(AntigravityQuotaFamily, bool)> {
    let (fam_str, period_str) = token.split_once(':')?;
    let family = match fam_str {
        "gemini" => AntigravityQuotaFamily::Gemini,
        "claude" => AntigravityQuotaFamily::Claude,
        _ => return None,
    };
    let is_weekly = match period_str {
        "weekly" => true,
        "5h" => false,
        _ => return None,
    };
    Some((family, is_weekly))
}

/// Rotates Antigravity accounts so the currently active usable account sits at index 0.
pub fn order_antigravity_accounts_for_warmup(
    mut accounts: Vec<AccountSummary>,
) -> Vec<AccountSummary> {
    if let Some(active_pos) = accounts.iter().position(|a| {
        a.is_active && a.enabled && a.has_oauth_credential && !a.requires_reauth
    }) {
        accounts.rotate_left(active_pos);
    }
    accounts
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AntigravityWarmupChainContext {
    pub is_primary: bool,
    pub prev_gemini_used_percent: Option<i32>,
    pub prev_gemini_weekly_exhausted: bool,
    pub prev_claude_used_percent: Option<i32>,
    pub prev_claude_weekly_exhausted: bool,
}

impl AntigravityWarmupChainContext {
    pub const fn primary() -> Self {
        Self {
            is_primary: true,
            prev_gemini_used_percent: None,
            prev_gemini_weekly_exhausted: false,
            prev_claude_used_percent: None,
            prev_claude_weekly_exhausted: false,
        }
    }

    pub const fn for_family(self, family: AntigravityQuotaFamily) -> WarmupChainContext {
        if self.is_primary {
            return WarmupChainContext::primary();
        }
        match family {
            AntigravityQuotaFamily::Gemini => WarmupChainContext {
                is_primary: false,
                prev_used_percent: self.prev_gemini_used_percent,
                prev_weekly_exhausted: self.prev_gemini_weekly_exhausted,
            },
            AntigravityQuotaFamily::Claude => WarmupChainContext {
                is_primary: false,
                prev_used_percent: self.prev_claude_used_percent,
                prev_weekly_exhausted: self.prev_claude_weekly_exhausted,
            },
        }
    }
}

#[derive(Debug, Default)]
pub struct AntigravityWarmupChainTracker {
    seen_usable: usize,
    prev_gemini_used: Option<i32>,
    prev_gemini_weekly_exhausted: bool,
    prev_claude_used: Option<i32>,
    prev_claude_weekly_exhausted: bool,
}

impl AntigravityWarmupChainTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn context_and_advance(&mut self, account: &AccountSummary) -> AntigravityWarmupChainContext {
        let usable = account.enabled && account.has_oauth_credential && !account.requires_reauth;
        if !usable {
            return AntigravityWarmupChainContext::primary();
        }

        let is_primary = self.seen_usable == 0;
        let ctx = AntigravityWarmupChainContext {
            is_primary,
            prev_gemini_used_percent: if is_primary { None } else { self.prev_gemini_used },
            prev_gemini_weekly_exhausted: !is_primary && self.prev_gemini_weekly_exhausted,
            prev_claude_used_percent: if is_primary { None } else { self.prev_claude_used },
            prev_claude_weekly_exhausted: !is_primary && self.prev_claude_weekly_exhausted,
        };

        let gemini_q = extract_antigravity_family_quota(account, AntigravityQuotaFamily::Gemini);
        let claude_q = extract_antigravity_family_quota(account, AntigravityQuotaFamily::Claude);

        self.seen_usable += 1;
        self.prev_gemini_used = gemini_q
            .h5_remaining_percent
            .map(|rem| (100 - rem).clamp(0, 100));
        self.prev_gemini_weekly_exhausted = gemini_q
            .weekly_remaining_percent
            .is_some_and(|rem| rem <= 0);
        self.prev_claude_used = claude_q
            .h5_remaining_percent
            .map(|rem| (100 - rem).clamp(0, 100));
        self.prev_claude_weekly_exhausted = claude_q
            .weekly_remaining_percent
            .is_some_and(|rem| rem <= 0);

        ctx
    }
}

/// Evaluates whether a single Antigravity quota family (`Gemini` or `Claude / GPT`) for `account`
/// is due for warmup at `now_utc`, supporting:
/// 1) Scheduled / Reset Warmup (`settings.antigravity_warmup_enabled`):
///    - `"on_reset"`: 5h window idle/reset warmup
///    - `"weekly_reset"`: weekly window idle/reset-boundary warmup
///    - `"daily"`: daily scheduled HH:MM warmup
///
///    Scoped independently by `settings.antigravity_warmup_scope` (`"active_only"` or `"all"`).
/// 2) Independent Multi-Account Relay (`settings.antigravity_warmup_relay_enabled`):
///    Triggers non-primary idle accounts when the preceding usable account's 5h consumption for
///    the same family reaches `settings.antigravity_warmup_chain_threshold` (or its weekly quota
///    is exhausted).
pub fn evaluate_antigravity_family_warmup(
    account: &AccountSummary,
    settings: &AppSettings,
    family: AntigravityQuotaFamily,
    prev_5h: Option<&WarmupWindowRecord>,
    prev_weekly: Option<&WarmupWindowRecord>,
    chain: WarmupChainContext,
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

    let quota = extract_antigravity_family_quota(account, family);
    if !quota.has_any_quota() {
        return WarmupDecision {
            should_warmup: false,
            reason: "尚未读取额度，请先刷新额度".to_owned(),
            daily_key: None,
            windows: Vec::new(),
        };
    }

    let h5_rem = quota.h5_remaining_percent;
    let wk_rem = quota.weekly_remaining_percent;
    if h5_rem == Some(0) || wk_rem == Some(0) {
        return WarmupDecision {
            should_warmup: false,
            reason: "套餐额度已耗尽，已跳过防误扣 AI Credits".to_owned(),
            daily_key: None,
            windows: Vec::new(),
        };
    }

    let mode = settings.antigravity_warmup_mode.trim().to_ascii_lowercase();
    let is_weekly_mode = mode == "weekly_reset";
    let is_daily_mode = mode == "daily";
    let scope_all = settings.antigravity_warmup_scope.eq_ignore_ascii_case("all");
    let in_scheduled_scope = settings.antigravity_warmup_enabled && (scope_all || chain.is_primary);
    let in_relay_scope = settings.antigravity_warmup_relay_enabled && !chain.is_primary;

    let check_guard = |prev: Option<&WarmupWindowRecord>| -> Option<String> {
        let p = prev?;
        if p.window_absent {
            return Some("该账号不包含此额度窗口".to_owned());
        }
        let prev_expired = is_prev_reset_expired(p.last_resets_at.as_deref(), now_utc);
        if p.failed_count >= WARM_MAX_TRIES && !prev_expired {
            return Some("本周期失败已达上限（3 次），等待下一次重置".to_owned());
        }
        if let Some(ref retry_iso) = p.next_retry_at {
            if let Ok(retry_at) = DateTime::parse_from_rfc3339(retry_iso) {
                if now_utc < retry_at.with_timezone(&Utc) {
                    return Some("处于退避等待期".to_owned());
                }
            }
        }
        None
    };

    // 1. Independent Scheduled / Reset Warmup
    let scheduled_wait_reason: Option<String> = if in_scheduled_scope {
        if is_weekly_mode {
            if let Some(blocked) = check_guard(prev_weekly) {
                Some(blocked)
            } else if wk_rem.is_none() {
                Some("该组未返回周额度窗口".to_owned())
            } else {
                let wk_reset_at = quota.weekly_reset_at.as_deref();
                let weekly_idle = is_weekly_window_idle(wk_rem, wk_reset_at, now_utc);
                let boundary_crossed = prev_weekly.is_some_and(|p| {
                    p.last_resets_at.is_some()
                        && is_prev_reset_expired(p.last_resets_at.as_deref(), now_utc)
                        && wk_rem == Some(100)
                });
                let already_warmed_weekly = already_warmed_in_cycle(
                    prev_weekly,
                    wk_reset_at,
                    SEVEN_DAYS_SECS,
                    now_utc,
                );
                if !weekly_idle && !boundary_crossed {
                    Some("周窗口已激活运行中".to_owned())
                } else if already_warmed_weekly {
                    Some("本周周期已预热，无需重复发送".to_owned())
                } else {
                    return WarmupDecision {
                        should_warmup: true,
                        reason: "检测到周额度空闲/已重置，执行周限预热".to_owned(),
                        daily_key: None,
                        windows: vec![format!("{}:weekly", family.key())],
                    };
                }
            }
        } else if let Some(blocked) = check_guard(prev_5h) {
            Some(blocked)
        } else {
            let h5_reset_at = quota.h5_reset_at.as_deref();
            let window_idle = is_window_idle(h5_rem, h5_reset_at, now_utc);
            if !window_idle {
                Some("5h 窗口已激活运行中".to_owned())
            } else {
                let already_warmed_5h = already_warmed_in_cycle(
                    prev_5h,
                    h5_reset_at,
                    FIVE_HOURS_SECS,
                    now_utc,
                );
                if is_daily_mode {
                    let daily_time = settings.antigravity_warmup_daily_time.trim();
                    let daily_key = compute_due_daily_key(daily_time, now_utc);
                    let already_ran_daily = daily_key.as_deref().is_some_and(|dk| {
                        prev_5h.and_then(|p| p.last_daily_key.as_deref()) == Some(dk)
                    });
                    if let Some(dk) = daily_key {
                        if !already_ran_daily && !already_warmed_5h {
                            return WarmupDecision {
                                should_warmup: true,
                                reason: format!("命中每日定时开窗 ({daily_time})"),
                                daily_key: Some(dk),
                                windows: vec![format!("{}:5h", family.key())],
                            };
                        }
                    }
                    if already_warmed_5h || already_ran_daily {
                        Some("本周期已预热，无需重复发送".to_owned())
                    } else if !daily_time.is_empty() {
                        Some(describe_daily_wait_reason(daily_time, prev_5h, now_utc))
                    } else {
                        Some("未配置每日定时时间".to_owned())
                    }
                } else if !already_warmed_5h {
                    return WarmupDecision {
                        should_warmup: true,
                        reason: "检测到空闲/已重置窗口，执行开窗预热".to_owned(),
                        daily_key: None,
                        windows: vec![format!("{}:5h", family.key())],
                    };
                } else {
                    Some("本周期已预热，无需重复发送".to_owned())
                }
            }
        }
    } else {
        None
    };

    // 2. Independent Multi-Account Relay Warmup (always targets idle 5h window on standby)
    let relay_wait_reason: Option<String> = if in_relay_scope {
        if let Some(blocked) = check_guard(prev_5h) {
            Some(blocked)
        } else {
            let h5_reset_at = quota.h5_reset_at.as_deref();
            let window_idle = is_window_idle(h5_rem, h5_reset_at, now_utc);
            if !window_idle {
                Some("5h 窗口已激活运行中".to_owned())
            } else {
                let already_warmed_5h = already_warmed_in_cycle(
                    prev_5h,
                    h5_reset_at,
                    FIVE_HOURS_SECS,
                    now_utc,
                );
                let threshold = settings.antigravity_warmup_chain_threshold.clamp(1, 100) as i32;
                let threshold_met = chain.prev_weekly_exhausted
                    || chain.prev_used_percent.is_some_and(|used| used >= threshold);
                if threshold_met {
                    if !already_warmed_5h {
                        let reason = if chain.prev_weekly_exhausted {
                            "前置账号周额度已耗尽，执行接力预热".to_owned()
                        } else if let Some(used) = chain.prev_used_percent {
                            format!(
                                "前置账号 5h 已用 {used}%（达 {threshold}% 阈值），执行接力预热"
                            )
                        } else {
                            format!("前置账号消耗已达 {threshold}% 阈值，执行接力预热")
                        };
                        return WarmupDecision {
                            should_warmup: true,
                            reason,
                            daily_key: None,
                            windows: vec![format!("{}:5h", family.key())],
                        };
                    }
                    Some("本周期已预热，无需重复发送".to_owned())
                } else {
                    Some(match chain.prev_used_percent {
                        Some(used) => format!(
                            "等待前置账号 5h 消耗达到 {threshold}%（当前已用 {used}%，剩 {}%）",
                            (100 - used).clamp(0, 100)
                        ),
                        None => format!("等待前置账号 5h 消耗达到 {threshold}% 阈值后接力"),
                    })
                }
            }
        }
    } else {
        None
    };

    let reason = match (scheduled_wait_reason, relay_wait_reason) {
        (Some(sched), Some(relay)) if sched == relay => sched,
        (Some(sched), Some(relay)) => format!("{sched}；{relay}"),
        (Some(sched), None) => sched,
        (None, Some(relay)) => relay,
        (None, None) => {
            if !settings.antigravity_warmup_enabled && !settings.antigravity_warmup_relay_enabled {
                "定时预热与多号接力均未开启".to_owned()
            } else if settings.antigravity_warmup_enabled && !chain.is_primary {
                "定时预热仅对当前活跃号生效，多号接力未开启".to_owned()
            } else {
                "主号未开启定时预热（多号接力仅作用于后续备用号）".to_owned()
            }
        }
    };

    WarmupDecision {
        should_warmup: false,
        reason,
        daily_key: None,
        windows: Vec::new(),
    }
}

/// Evaluates all configured Antigravity target quota families (`gemini`, `claude`, or `both`)
/// and combines them into a single account-level `WarmupDecision`.
pub fn evaluate_antigravity_warmup<F>(
    account: &AccountSummary,
    settings: &AppSettings,
    chain: AntigravityWarmupChainContext,
    now_utc: DateTime<Utc>,
    mut get_window_state: F,
) -> WarmupDecision
where
    F: FnMut(AntigravityQuotaFamily, bool) -> Option<WarmupWindowRecord>,
{
    let families = antigravity_target_families(&settings.antigravity_warmup_target_group);
    let multi = families.len() > 1;
    let mut due_windows = Vec::new();
    let mut due_reasons = Vec::new();
    let mut wait_reasons = Vec::new();
    let mut daily_key: Option<String> = None;

    for family in families {
        let prev_5h = get_window_state(family, false);
        let prev_weekly = get_window_state(family, true);
        let dec = evaluate_antigravity_family_warmup(
            account,
            settings,
            family,
            prev_5h.as_ref(),
            prev_weekly.as_ref(),
            chain.for_family(family),
            now_utc,
        );
        if dec.should_warmup {
            due_windows.extend(dec.windows);
            if daily_key.is_none() {
                daily_key = dec.daily_key;
            }
            let labeled = if multi {
                format!("{}: {}", family.display_name(), dec.reason)
            } else {
                dec.reason
            };
            due_reasons.push(labeled);
        } else {
            wait_reasons.push((family.display_name(), dec.reason));
        }
    }

    if !due_windows.is_empty() {
        return WarmupDecision {
            should_warmup: true,
            reason: due_reasons.join("；"),
            daily_key,
            windows: due_windows,
        };
    }

    let combined_wait = if wait_reasons.is_empty() {
        "定时预热与多号接力均未开启".to_owned()
    } else if wait_reasons.len() == 1
        || wait_reasons.iter().all(|(_, r)| r == &wait_reasons[0].1)
    {
        wait_reasons[0].1.clone()
    } else {
        wait_reasons
            .into_iter()
            .map(|(label, r)| format!("{label}: {r}"))
            .collect::<Vec<_>>()
            .join("；")
    };

    WarmupDecision {
        should_warmup: false,
        reason: combined_wait,
        daily_key: None,
        windows: Vec::new(),
    }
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
        let decision = evaluate_codex_warmup(
            &acc,
            &settings,
            None,
            WarmupChainContext::primary(),
            Utc::now(),
        );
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
        let decision = evaluate_codex_warmup(
            &acc,
            &settings,
            Some(&prev),
            WarmupChainContext::primary(),
            Utc::now(),
        );
        assert!(!decision.should_warmup);
        assert!(decision.reason.contains("上限"));
    }

    #[test]
    fn warmup_should_recover_after_max_failed_tries_once_previous_reset_expires() {
        let now = Utc::now();
        let acc = sample_account(Some(100), Some(100));
        let settings = AppSettings {
            codex_warmup_enabled: true,
            codex_warmup_on_reset: true,
            codex_warmup_daily_time: "".to_owned(),
            ..AppSettings::default()
        };
        let prev = WarmupWindowRecord {
            failed_count: WARM_MAX_TRIES,
            last_resets_at: Some((now - chrono::Duration::minutes(5)).to_rfc3339()),
            ..WarmupWindowRecord::default()
        };
        let decision = evaluate_codex_warmup(
            &acc,
            &settings,
            Some(&prev),
            WarmupChainContext::primary(),
            now,
        );
        assert!(decision.should_warmup);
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
        let decision = evaluate_codex_warmup(
            &acc,
            &settings,
            None,
            WarmupChainContext::primary(),
            Utc::now(),
        );
        assert!(decision.should_warmup);
    }

    #[test]
    fn daily_mode_relay_should_trigger_next_account_once_predecessor_reaches_threshold() {
        let local_date = chrono::NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
        let local_1510 = Local
            .from_local_datetime(&local_date.and_hms_opt(15, 10, 0).unwrap())
            .earliest()
            .unwrap();
        let now_utc = local_1510.with_timezone(&Utc);

        let settings = AppSettings {
            codex_warmup_enabled: true,
            codex_warmup_on_reset: false,
            codex_warmup_daily_time: "06:30".to_owned(),
            codex_warmup_scope: "active_only".to_owned(),
            codex_warmup_relay_enabled: true,
            codex_warmup_chain_threshold: 70,
            codex_warmup_skip_paid_credits: true,
            ..AppSettings::default()
        };

        // Case 1: Predecessor at 57% remaining (43% used < 70%) -> standby must wait with clear reason
        let mut primary = sample_account(Some(57), Some(77));
        primary.id = "primary".to_owned();
        primary.is_active = true;
        let mut standby = sample_account(Some(100), Some(84));
        standby.id = "standby".to_owned();
        standby.quota.as_mut().unwrap().hourly_reset_at =
            Some((now_utc + chrono::Duration::minutes(299)).to_rfc3339());

        let mut tracker = WarmupChainTracker::new();
        let _ = tracker.context_and_advance(&primary);
        let standby_ctx = tracker.context_and_advance(&standby);
        let wait_decision = evaluate_codex_warmup(&standby, &settings, None, standby_ctx, now_utc);
        assert!(!wait_decision.should_warmup);
        assert!(wait_decision.reason.contains("70%"));
        assert!(wait_decision.reason.contains("43%"));

        // Case 2: Predecessor drops to 28% remaining (72% used >= 70%) at 15:10 (outside 06:30 daily window)
        // -> standby MUST immediately relay-warm!
        primary.quota.as_mut().unwrap().hourly_reset_at =
            Some((now_utc + chrono::Duration::minutes(200)).to_rfc3339());
        primary.quota.as_mut().unwrap().hourly_remaining_percent = Some(28);

        let mut tracker = WarmupChainTracker::new();
        let _ = tracker.context_and_advance(&primary);
        let standby_ctx = tracker.context_and_advance(&standby);
        let relay_decision = evaluate_codex_warmup(&standby, &settings, None, standby_ctx, now_utc);
        assert!(relay_decision.should_warmup);
        assert!(relay_decision.reason.contains("72%"));
        assert!(relay_decision.reason.contains("接力"));

        // Case 3: Immediately after warmup (within ±120s reset_at jitter), do NOT double-warm
        let prev = WarmupWindowRecord {
            account_id: standby.id.clone(),
            window_name: "5h".to_owned(),
            warmed_at: Some((now_utc - chrono::Duration::seconds(30)).to_rfc3339()),
            last_resets_at: Some(
                (now_utc + chrono::Duration::minutes(299) + chrono::Duration::seconds(2))
                    .to_rfc3339(),
            ),
            ..WarmupWindowRecord::default()
        };
        let dedup_decision =
            evaluate_codex_warmup(&standby, &settings, Some(&prev), standby_ctx, now_utc);
        assert!(!dedup_decision.should_warmup);
    }

    #[test]
    fn relay_should_work_independently_when_scheduled_warmup_is_disabled() {
        let now_utc = Utc::now();
        let settings = AppSettings {
            codex_warmup_enabled: false,
            codex_warmup_relay_enabled: true,
            codex_warmup_chain_threshold: 70,
            codex_warmup_skip_paid_credits: true,
            ..AppSettings::default()
        };

        let mut primary = sample_account(Some(25), Some(80));
        primary.id = "primary".to_owned();
        primary.is_active = true;
        primary.quota.as_mut().unwrap().hourly_reset_at =
            Some((now_utc + chrono::Duration::minutes(200)).to_rfc3339());

        let mut standby = sample_account(Some(100), Some(90));
        standby.id = "standby".to_owned();

        let mut tracker = WarmupChainTracker::new();
        let primary_ctx = tracker.context_and_advance(&primary);
        let standby_ctx = tracker.context_and_advance(&standby);

        // Even if primary were idle, primary must NOT auto-warm when scheduled warmup is disabled
        let idle_primary = sample_account(Some(100), Some(100));
        let primary_decision =
            evaluate_codex_warmup(&idle_primary, &settings, None, primary_ctx, now_utc);
        assert!(!primary_decision.should_warmup);

        // Standby MUST trigger via independent relay because predecessor used 75% >= 70%
        let standby_decision =
            evaluate_codex_warmup(&standby, &settings, None, standby_ctx, now_utc);
        assert!(standby_decision.should_warmup);
        assert!(standby_decision.reason.contains("75%"));
        assert!(standby_decision.reason.contains("接力"));
    }

    #[test]
    fn scheduled_scope_should_control_standby_independently_of_relay() {
        let local_date = chrono::NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
        let local_0635 = Local
            .from_local_datetime(&local_date.and_hms_opt(6, 35, 0).unwrap())
            .earliest()
            .unwrap()
            .with_timezone(&Utc);

        let mut primary = sample_account(Some(100), Some(100));
        primary.id = "primary".to_owned();
        primary.is_active = true;
        let mut standby = sample_account(Some(100), Some(100));
        standby.id = "standby".to_owned();

        let mut tracker = WarmupChainTracker::new();
        let primary_ctx = tracker.context_and_advance(&primary);
        let standby_ctx = tracker.context_and_advance(&standby);

        // Scope = active_only + relay enabled (primary 0% used): primary triggers at 06:35, standby waits
        let active_only = AppSettings {
            codex_warmup_enabled: true,
            codex_warmup_on_reset: false,
            codex_warmup_daily_time: "06:30".to_owned(),
            codex_warmup_scope: "active_only".to_owned(),
            codex_warmup_relay_enabled: true,
            codex_warmup_chain_threshold: 70,
            ..AppSettings::default()
        };
        assert!(evaluate_codex_warmup(&primary, &active_only, None, primary_ctx, local_0635).should_warmup);
        assert!(!evaluate_codex_warmup(&standby, &active_only, None, standby_ctx, local_0635).should_warmup);

        // Scope = all + relay enabled (primary 0% used): standby ALSO triggers at 06:35 because scope is decoupled
        let all_scope = AppSettings {
            codex_warmup_scope: "all".to_owned(),
            ..active_only
        };
        let standby_all =
            evaluate_codex_warmup(&standby, &all_scope, None, standby_ctx, local_0635);
        assert!(standby_all.should_warmup);
        assert!(standby_all.reason.contains("06:30"));
    }

    #[test]
    fn order_codex_accounts_for_warmup_should_rotate_active_account_to_front() {
        let mut a = sample_account(Some(100), Some(100));
        a.id = "a".to_owned();
        let mut b = sample_account(Some(25), Some(80));
        b.id = "b".to_owned();
        b.is_active = true;
        let mut c = sample_account(Some(100), Some(100));
        c.id = "c".to_owned();

        let ordered = order_codex_accounts_for_warmup(vec![a, b, c]);
        let ids: Vec<&str> = ordered.iter().map(|acc| acc.id.as_str()).collect();
        assert_eq!(ids, vec!["b", "c", "a"]);
    }

    #[test]
    fn chain_tracker_should_skip_unusable_accounts_and_unlock_on_weekly_exhaustion() {
        let mut primary = sample_account(Some(100), Some(0));
        primary.id = "primary".to_owned();
        let mut broken = sample_account(Some(100), Some(100));
        broken.id = "broken".to_owned();
        broken.requires_reauth = true;
        let mut standby = sample_account(Some(100), Some(90));
        standby.id = "standby".to_owned();

        let mut tracker = WarmupChainTracker::new();
        let _ = tracker.context_and_advance(&primary);
        let _ = tracker.context_and_advance(&broken);
        let standby_ctx = tracker.context_and_advance(&standby);
        assert!(!standby_ctx.is_primary);
        assert!(standby_ctx.prev_weekly_exhausted);
    }

    #[test]
    fn daily_mode_primary_outside_window_should_report_schedule_status_accurately() {
        let local_date = chrono::NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
        let local_0500 = Local
            .from_local_datetime(&local_date.and_hms_opt(5, 0, 0).unwrap())
            .earliest()
            .unwrap()
            .with_timezone(&Utc);
        let local_1000 = Local
            .from_local_datetime(&local_date.and_hms_opt(10, 0, 0).unwrap())
            .earliest()
            .unwrap()
            .with_timezone(&Utc);

        let acc = sample_account(Some(100), Some(100));
        let settings = AppSettings {
            codex_warmup_enabled: true,
            codex_warmup_on_reset: false,
            codex_warmup_daily_time: "06:30".to_owned(),
            ..AppSettings::default()
        };

        let before = evaluate_codex_warmup(
            &acc,
            &settings,
            None,
            WarmupChainContext::primary(),
            local_0500,
        );
        assert!(!before.should_warmup);
        assert!(before.reason.contains("等待每日定时开窗"));

        let after = evaluate_codex_warmup(
            &acc,
            &settings,
            None,
            WarmupChainContext::primary(),
            local_1000,
        );
        assert!(!after.should_warmup);
        assert!(after.reason.contains("已过今日定时窗口"));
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

    fn sample_antigravity_account(
        id: &str,
        g5: Option<(i32, Option<String>)>,
        gw: Option<(i32, Option<String>)>,
        c5: Option<(i32, Option<String>)>,
        cw: Option<(i32, Option<String>)>,
    ) -> AccountSummary {
        use crate::models::QuotaGroupSummary;
        let collected = Utc::now().to_rfc3339();
        let mut groups = Vec::new();
        if let Some((pct, reset)) = g5 {
            groups.push(QuotaGroupSummary {
                group_name: "Gemini · 5h".to_owned(),
                remaining_percent: pct,
                reset_at: reset,
                collected_at: collected.clone(),
            });
        }
        if let Some((pct, reset)) = gw {
            groups.push(QuotaGroupSummary {
                group_name: "Gemini · 周".to_owned(),
                remaining_percent: pct,
                reset_at: reset,
                collected_at: collected.clone(),
            });
        }
        if let Some((pct, reset)) = c5 {
            groups.push(QuotaGroupSummary {
                group_name: "Claude / GPT · 5h".to_owned(),
                remaining_percent: pct,
                reset_at: reset,
                collected_at: collected.clone(),
            });
        }
        if let Some((pct, reset)) = cw {
            groups.push(QuotaGroupSummary {
                group_name: "Claude / GPT · 周".to_owned(),
                remaining_percent: pct,
                reset_at: reset,
                collected_at: collected,
            });
        }
        AccountSummary {
            id: id.to_owned(),
            platform: PlatformKind::AntigravityDesktop,
            canonical_identity: format!("{id}@example.test"),
            display_name: format!("{id}@example.test"),
            email: format!("{id}@example.test"),
            note: None,
            has_password: false,
            has_2fa: false,
            has_sensitive_note: false,
            has_oauth_credential: true,
            is_active: false,
            plan_type: None,
            token_generation: 1,
            requires_reauth: false,
            reauth_reason: None,
            enabled: true,
            last_checked_at: None,
            created_at: "2026-12-24T00:00:00Z".to_owned(),
            quota: None,
            quota_groups: groups,
        }
    }

    #[test]
    fn antigravity_5h_on_reset_should_warm_and_deduplicate_empty_reset_time() {
        let now = Utc::now();
        let acc = sample_antigravity_account("ag1", Some((100, None)), Some((100, None)), None, None);
        let settings = AppSettings {
            antigravity_warmup_enabled: true,
            antigravity_warmup_mode: "on_reset".to_owned(),
            antigravity_warmup_target_group: "gemini".to_owned(),
            ..AppSettings::default()
        };

        let first = evaluate_antigravity_warmup(
            &acc,
            &settings,
            AntigravityWarmupChainContext::primary(),
            now,
            |_, _| None,
        );
        assert!(first.should_warmup);
        assert_eq!(first.windows, vec!["gemini:5h"]);

        // After warmup when upstream still omits resetTime: must NOT double-warm within 5h+2m.
        let prev_recent = WarmupWindowRecord {
            account_id: acc.id.clone(),
            window_name: "agy:gemini:5h".to_owned(),
            warmed_at: Some((now - chrono::Duration::minutes(30)).to_rfc3339()),
            last_resets_at: None,
            ..WarmupWindowRecord::default()
        };
        let dedup = evaluate_antigravity_warmup(
            &acc,
            &settings,
            AntigravityWarmupChainContext::primary(),
            now,
            |_, is_weekly| if is_weekly { None } else { Some(prev_recent.clone()) },
        );
        assert!(!dedup.should_warmup);
        assert!(dedup.reason.contains("无需重复"));

        // Even if upstream later populates a fresh resetTime within the same 5h window: still deduped.
        let acc_with_ts = sample_antigravity_account(
            "ag1",
            Some((100, Some((now + chrono::Duration::minutes(295)).to_rfc3339()))),
            Some((100, None)),
            None,
            None,
        );
        let dedup_new_ts = evaluate_antigravity_warmup(
            &acc_with_ts,
            &settings,
            AntigravityWarmupChainContext::primary(),
            now,
            |_, is_weekly| if is_weekly { None } else { Some(prev_recent.clone()) },
        );
        assert!(!dedup_new_ts.should_warmup);

        // Once 5h+2m passes, empty resetTime must NOT block the next cycle.
        let prev_old = WarmupWindowRecord {
            warmed_at: Some((now - chrono::Duration::minutes(305)).to_rfc3339()),
            ..prev_recent
        };
        let next_cycle = evaluate_antigravity_warmup(
            &acc,
            &settings,
            AntigravityWarmupChainContext::primary(),
            now,
            |_, is_weekly| if is_weekly { None } else { Some(prev_old.clone()) },
        );
        assert!(next_cycle.should_warmup);
    }

    #[test]
    fn antigravity_weekly_reset_mode_should_wait_while_active_and_trigger_on_boundary_or_idle() {
        let now = Utc::now();
        let settings = AppSettings {
            antigravity_warmup_enabled: true,
            antigravity_warmup_mode: "weekly_reset".to_owned(),
            antigravity_warmup_target_group: "gemini".to_owned(),
            ..AppSettings::default()
        };

        // 1. Fresh idle weekly bucket (100%, no resetTime yet) -> should warm weekly!
        let idle_weekly =
            sample_antigravity_account("ag1", Some((100, None)), Some((100, None)), None, None);
        let dec_idle = evaluate_antigravity_warmup(
            &idle_weekly,
            &settings,
            AntigravityWarmupChainContext::primary(),
            now,
            |_, _| None,
        );
        assert!(dec_idle.should_warmup);
        assert_eq!(dec_idle.windows, vec!["gemini:weekly"]);

        // 2. Actively ticking weekly bucket (85% remaining, 4 days left) -> must NOT warm
        let active_weekly = sample_antigravity_account(
            "ag1",
            Some((100, None)),
            Some((85, Some((now + chrono::Duration::days(4)).to_rfc3339()))),
            None,
            None,
        );
        let dec_active = evaluate_antigravity_warmup(
            &active_weekly,
            &settings,
            AntigravityWarmupChainContext::primary(),
            now,
            |_, _| None,
        );
        assert!(!dec_active.should_warmup);
        assert!(dec_active.reason.contains("周窗口已激活"));

        // 3. Previously observed weekly boundary has passed and quota recovered to 100% -> triggers!
        let passed_boundary = WarmupWindowRecord {
            account_id: "ag1".to_owned(),
            window_name: "agy:gemini:weekly".to_owned(),
            last_resets_at: Some((now - chrono::Duration::minutes(5)).to_rfc3339()),
            warmed_at: Some((now - chrono::Duration::days(7)).to_rfc3339()),
            ..WarmupWindowRecord::default()
        };
        let reset_recovered = sample_antigravity_account(
            "ag1",
            Some((100, None)),
            Some((100, Some((now + chrono::Duration::days(7)).to_rfc3339()))),
            None,
            None,
        );
        let dec_crossed = evaluate_antigravity_warmup(
            &reset_recovered,
            &settings,
            AntigravityWarmupChainContext::primary(),
            now,
            |_, is_weekly| if is_weekly { Some(passed_boundary.clone()) } else { None },
        );
        assert!(dec_crossed.should_warmup);
        assert_eq!(dec_crossed.windows, vec!["gemini:weekly"]);
    }

    #[test]
    fn antigravity_relay_should_trigger_per_family_independently_of_scheduled_warmup() {
        let now = Utc::now();
        let settings = AppSettings {
            antigravity_warmup_enabled: false,
            antigravity_warmup_target_group: "both".to_owned(),
            antigravity_warmup_relay_enabled: true,
            antigravity_warmup_chain_threshold: 60,
            ..AppSettings::default()
        };

        // Primary has used 70% of Gemini 5h (>= 60%), but only 10% of Claude 5h (< 60%).
        let mut primary = sample_antigravity_account(
            "primary",
            Some((30, Some((now + chrono::Duration::hours(3)).to_rfc3339()))),
            Some((80, Some((now + chrono::Duration::days(5)).to_rfc3339()))),
            Some((90, Some((now + chrono::Duration::hours(4)).to_rfc3339()))),
            Some((95, Some((now + chrono::Duration::days(6)).to_rfc3339()))),
        );
        primary.is_active = true;

        let standby = sample_antigravity_account(
            "standby",
            Some((100, None)),
            Some((100, None)),
            Some((100, None)),
            Some((100, None)),
        );

        let mut tracker = AntigravityWarmupChainTracker::new();
        let _ = tracker.context_and_advance(&primary);
        let standby_ctx = tracker.context_and_advance(&standby);

        let dec = evaluate_antigravity_warmup(&standby, &settings, standby_ctx, now, |_, _| None);
        assert!(dec.should_warmup);
        // Only Gemini should relay-warm; Claude predecessor is still below threshold.
        assert_eq!(dec.windows, vec!["gemini:5h"]);
        assert!(dec.reason.contains("Gemini"));
        assert!(dec.reason.contains("70%"));
    }

    #[test]
    fn antigravity_warmup_should_skip_when_quota_is_exhausted() {
        let now = Utc::now();
        let exhausted = sample_antigravity_account(
            "ag1",
            Some((100, None)),
            Some((0, Some((now + chrono::Duration::days(2)).to_rfc3339()))),
            None,
            None,
        );
        let settings = AppSettings {
            antigravity_warmup_enabled: true,
            antigravity_warmup_mode: "on_reset".to_owned(),
            antigravity_warmup_target_group: "gemini".to_owned(),
            ..AppSettings::default()
        };
        let dec = evaluate_antigravity_warmup(
            &exhausted,
            &settings,
            AntigravityWarmupChainContext::primary(),
            now,
            |_, _| None,
        );
        assert!(!dec.should_warmup);
        assert!(dec.reason.contains("AI Credits"));
    }
}
