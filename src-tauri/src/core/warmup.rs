use std::time::Duration;

use chrono::{DateTime, Local, NaiveTime, TimeZone, Utc};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use reqwest::Client;
use serde::{Deserialize, Serialize};

use crate::adapters::codex::auth_store::CodexCredentialBlob;
use crate::adapters::codex::oauth::{codex_user_agent, CODEX_ORIGINATOR};
use crate::error::{AppError, AppResult};
use crate::models::{AccountSummary, AppSettings};

pub const WARM_MAX_TRIES: i64 = 3;
pub const WARM_RETRY_BASE_SECS: i64 = 15 * 60;
pub const WARM_RETRY_MAX_SECS: i64 = 4 * 3600;
const DAILY_SLACK_SECS: i64 = 30 * 60;
const FIVE_HOURS_SECS: i64 = 5 * 3600;
const WARMUP_ENDPOINT: &str = "https://chatgpt.com/backend-api/codex/responses";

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

fn is_window_idle(remaining_pct: Option<i32>, reset_at_iso: Option<&str>, now_utc: DateTime<Utc>) -> bool {
    if let Some(iso) = reset_at_iso {
        if let Ok(reset_dt) = DateTime::parse_from_rfc3339(iso) {
            if reset_dt.with_timezone(&Utc) <= now_utc {
                return true;
            }
        }
    }
    // 100% remaining (0% used) or not yet started
    remaining_pct.map_or(true, |p| p >= 100)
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

/// Sends a minimal single-token official request to start the account's rolling window timer.
pub async fn send_codex_warmup_ping(blob: &CodexCredentialBlob) -> AppResult<()> {
    let client = Client::builder()
        .timeout(Duration::from_secs(25))
        .build()
        .map_err(|e| AppError::InvalidInput(format!("创建预热 HTTP 客户端失败: {e}")))?;

    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert("originator", HeaderValue::from_static(CODEX_ORIGINATOR));
    if let Ok(ua) = HeaderValue::from_str(&codex_user_agent()) {
        headers.insert(USER_AGENT, ua);
    }
    let bearer = HeaderValue::from_str(&format!("Bearer {}", blob.access_token))
        .map_err(|_| AppError::InvalidInput("Authorization 头无效".to_owned()))?;
    headers.insert(AUTHORIZATION, bearer);
    if let Some(ref acct_id) = blob.account_id {
        if let Ok(v) = HeaderValue::from_str(acct_id.trim()) {
            headers.insert("ChatGPT-Account-Id", v);
        }
    }

    let payload = serde_json::json!({
        "model": "gpt-5.2-codex-mini",
        "instructions": "Reply with OK.",
        "input": [{"role": "user", "content": [{"type": "input_text", "text": "hi"}]}],
        "store": false,
        "stream": true,
        "max_output_tokens": 1
    });

    let resp = client
        .post(WARMUP_ENDPOINT)
        .headers(headers)
        .json(&payload)
        .send()
        .await
        .map_err(|e| AppError::InvalidInput(format!("预热请求失败: {e}")))?;

    if !resp.status().is_success() {
        return Err(AppError::InvalidInput(format!(
            "预热请求返回 HTTP {}",
            resp.status().as_u16()
        )));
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
}
