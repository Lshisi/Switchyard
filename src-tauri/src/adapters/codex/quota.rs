use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, USER_AGENT};
use reqwest::Client;
use serde::Deserialize;

use crate::adapters::codex::auth_store::CodexCredentialBlob;
use crate::adapters::codex::oauth::{codex_user_agent, CODEX_ORIGINATOR};
use crate::models::QuotaGroupSummary;

const USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const QUOTA_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Deserialize)]
struct WindowInfo {
    used_percent: Option<f64>,
    limit_window_seconds: Option<i64>,
    reset_after_seconds: Option<i64>,
    reset_at: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
struct RateLimitInfo {
    primary_window: Option<WindowInfo>,
    secondary_window: Option<WindowInfo>,
}

#[derive(Debug, Clone, Deserialize)]
struct AdditionalRateLimitInfo {
    limit_name: Option<String>,
    metered_feature: Option<String>,
    rate_limit: Option<RateLimitInfo>,
}

#[derive(Debug, Clone, Deserialize)]
struct CreditsInfo {
    has_credits: Option<bool>,
    unlimited: Option<bool>,
    balance: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct UsageResponse {
    plan_type: Option<String>,
    rate_limit: Option<RateLimitInfo>,
    code_review_rate_limit: Option<RateLimitInfo>,
    additional_rate_limits: Option<Vec<AdditionalRateLimitInfo>>,
    credits: Option<CreditsInfo>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedWindowSnapshot {
    pub window_type: String,
    pub remaining_ratio: f64,
    pub reset_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedCodexUsage {
    pub plan_type: Option<String>,
    pub windows: Vec<ParsedWindowSnapshot>,
    pub extra_groups: Vec<QuotaGroupSummary>,
    pub collected_at: String,
}

#[derive(Debug, Clone)]
pub enum QuotaFetchError {
    Unauthorized,
    Http { status: u16, message: String },
    Transport(String),
    Parse(String),
}

impl std::fmt::Display for QuotaFetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unauthorized => write!(f, "登录态已过期 (401)"),
            Self::Http { status, message } => write!(f, "额度接口返回 HTTP {status}: {message}"),
            Self::Transport(msg) => write!(f, "额度网络请求失败: {msg}"),
            Self::Parse(msg) => write!(f, "解析额度响应失败: {msg}"),
        }
    }
}

/// Fetches real 5h & weekly usage quotas directly from OpenAI's official `wham/usage` endpoint.
pub async fn fetch_codex_usage(
    blob: &CodexCredentialBlob,
) -> Result<ParsedCodexUsage, QuotaFetchError> {
    let client = Client::builder()
        .timeout(QUOTA_TIMEOUT)
        .build()
        .map_err(|e| QuotaFetchError::Transport(e.to_string()))?;

    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    headers.insert("originator", HeaderValue::from_static(CODEX_ORIGINATOR));
    if let Ok(ua) = HeaderValue::from_str(&codex_user_agent()) {
        headers.insert(USER_AGENT, ua);
    }
    let bearer = format!("Bearer {}", blob.access_token);
    let auth_val = HeaderValue::from_str(&bearer)
        .map_err(|_| QuotaFetchError::Transport("Authorization 头格式无效".to_owned()))?;
    headers.insert(AUTHORIZATION, auth_val);

    if let Some(ref acct_id) = blob.account_id {
        if let Ok(val) = HeaderValue::from_str(acct_id.trim()) {
            headers.insert("ChatGPT-Account-Id", val);
        }
    }

    let response = client
        .get(USAGE_URL)
        .headers(headers)
        .send()
        .await
        .map_err(|e| QuotaFetchError::Transport(e.to_string()))?;

    let status = response.status();
    let body = response.text().await.unwrap_or_default();

    if status.as_u16() == 401 {
        return Err(QuotaFetchError::Unauthorized);
    }
    if !status.is_success() {
        let code = extract_error_code(&body).unwrap_or_else(|| "request_failed".to_owned());
        return Err(QuotaFetchError::Http {
            status: status.as_u16(),
            message: code,
        });
    }

    parse_usage_json(&body, Utc::now().timestamp())
}

pub fn parse_usage_json(body: &str, now_unix: i64) -> Result<ParsedCodexUsage, QuotaFetchError> {
    let usage: UsageResponse =
        serde_json::from_str(body).map_err(|e| QuotaFetchError::Parse(e.to_string()))?;

    let mut windows = Vec::new();
    if let Some(rate_limit) = usage.rate_limit {
        for (fallback_name, win_opt) in [
            ("5h", rate_limit.primary_window),
            ("weekly", rate_limit.secondary_window),
        ] {
            if let Some(win) = win_opt {
                if let Some(parsed) = parse_window(&win, fallback_name, now_unix) {
                    windows.push(parsed);
                }
            }
        }
    }

    let collected_at = DateTime::from_timestamp(now_unix, 0)
        .unwrap_or_else(Utc::now)
        .to_rfc3339();

    let mut extra_groups = Vec::new();
    if let Some(add_list) = usage.additional_rate_limits {
        for item in add_list {
            let raw_name = item
                .limit_name
                .as_deref()
                .or(item.metered_feature.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Extra");
            let label = shorten_extra_limit_name(raw_name);
            if let Some(rl) = item.rate_limit {
                push_extra_rate_limit(&mut extra_groups, &label, &rl, now_unix, &collected_at);
            }
        }
    }
    if let Some(cr_rl) = usage.code_review_rate_limit {
        push_extra_rate_limit(
            &mut extra_groups,
            "Code Review",
            &cr_rl,
            now_unix,
            &collected_at,
        );
    }
    if let Some(credits) = usage.credits {
        let balance_num = credits
            .balance
            .as_deref()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .unwrap_or(0.0);
        if credits.unlimited.unwrap_or(false)
            || (credits.has_credits.unwrap_or(false) && balance_num > 0.0)
        {
            let label = if credits.unlimited.unwrap_or(false) {
                "Credits · 无限".to_owned()
            } else {
                format!("Credits · ${:.2}", balance_num)
            };
            extra_groups.push(QuotaGroupSummary {
                group_name: label,
                remaining_percent: 100,
                reset_at: None,
                collected_at: collected_at.clone(),
            });
        }
    }

    Ok(ParsedCodexUsage {
        plan_type: usage
            .plan_type
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty()),
        windows,
        extra_groups,
        collected_at,
    })
}

fn shorten_extra_limit_name(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("spark") || lower.contains("bengalfox") {
        "Spark".to_owned()
    } else if lower.contains("skydive") || lower.contains("skydrive") {
        "Skydive".to_owned()
    } else if lower.contains("daybreak") {
        "Daybreak".to_owned()
    } else {
        raw.to_owned()
    }
}

fn push_extra_rate_limit(
    out: &mut Vec<QuotaGroupSummary>,
    label: &str,
    rl: &RateLimitInfo,
    now_unix: i64,
    collected_at: &str,
) {
    for (fallback_name, win_opt) in [
        ("5h", rl.primary_window.as_ref()),
        ("weekly", rl.secondary_window.as_ref()),
    ] {
        let Some(win) = win_opt else { continue };
        let Some(parsed) = parse_window(win, fallback_name, now_unix) else {
            continue;
        };
        let suffix = if parsed.window_type == "weekly" {
            "周"
        } else {
            "5h"
        };
        let pct = (parsed.remaining_ratio * 100.0).round().clamp(0.0, 100.0) as i32;
        out.push(QuotaGroupSummary {
            group_name: format!("{label} · {suffix}"),
            remaining_percent: pct,
            reset_at: parsed.reset_at,
            collected_at: collected_at.to_owned(),
        });
    }
}

fn parse_window(
    win: &WindowInfo,
    fallback_name: &str,
    now_unix: i64,
) -> Option<ParsedWindowSnapshot> {
    let used = win.used_percent?;
    if !used.is_finite() || !(0.0..=100.0).contains(&used) {
        return None;
    }
    let remaining_ratio = ((100.0 - used).clamp(0.0, 100.0)) / 100.0;

    let window_type = match win.limit_window_seconds {
        Some(secs) if secs > 0 && secs <= 86_400 => "5h".to_owned(),
        Some(secs) if secs > 86_400 => "weekly".to_owned(),
        _ => fallback_name.to_owned(),
    };

    let reset_unix = win.reset_at.or_else(|| {
        win.reset_after_seconds
            .filter(|&s| s >= 0)
            .map(|s| now_unix.saturating_add(s))
    });
    let reset_at = reset_unix
        .and_then(|ts| DateTime::from_timestamp(ts, 0))
        .map(|dt| dt.to_rfc3339());

    Some(ParsedWindowSnapshot {
        window_type,
        remaining_ratio,
        reset_at,
    })
}

fn extract_error_code(body: &str) -> Option<String> {
    let val: serde_json::Value = serde_json::from_str(body).ok()?;
    val.pointer("/detail/code")
        .or_else(|| val.pointer("/error/code"))
        .or_else(|| val.get("code"))
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_usage_json_should_classify_5h_and_weekly_windows() {
        let json = r#"{
            "plan_type": "team",
            "rate_limit": {
                "primary_window": {
                    "used_percent": 32.5,
                    "limit_window_seconds": 18000,
                    "reset_at": 1735050000
                },
                "secondary_window": {
                    "used_percent": 19.0,
                    "limit_window_seconds": 604800,
                    "reset_after_seconds": 86400
                }
            }
        }"#;

        let parsed = parse_usage_json(json, 1_735_000_000).unwrap();
        assert_eq!(parsed.plan_type.as_deref(), Some("team"));
        assert_eq!(parsed.windows.len(), 2);
        assert_eq!(parsed.windows[0].window_type, "5h");
        assert!((parsed.windows[0].remaining_ratio - 0.675).abs() < 1e-6);
        assert_eq!(parsed.windows[1].window_type, "weekly");
        assert!((parsed.windows[1].remaining_ratio - 0.81).abs() < 1e-6);
        assert!(parsed.windows[1].reset_at.is_some());
    }

    #[test]
    fn parse_usage_json_should_ignore_out_of_range_values() {
        let json = r#"{
            "plan_type": "plus",
            "rate_limit": {
                "primary_window": { "used_percent": 140.0, "limit_window_seconds": 18000 },
                "secondary_window": null
            }
        }"#;
        let parsed = parse_usage_json(json, 1_735_000_000).unwrap();
        assert!(parsed.windows.is_empty());
    }

    #[test]
    fn parse_usage_json_should_extract_additional_rate_limits() {
        let json = r#"{
            "plan_type": "pro",
            "rate_limit": {
                "primary_window": { "used_percent": 10.0, "limit_window_seconds": 18000 }
            },
            "additional_rate_limits": [
                {
                    "limit_name": "GPT-5.3-Codex-Spark",
                    "metered_feature": "codex_bengalfox",
                    "rate_limit": {
                        "primary_window": { "used_percent": 25.0, "limit_window_seconds": 18000 },
                        "secondary_window": { "used_percent": 40.0, "limit_window_seconds": 604800 }
                    }
                }
            ]
        }"#;
        let parsed = parse_usage_json(json, 1_735_000_000).unwrap();
        assert_eq!(parsed.extra_groups.len(), 2);
        assert_eq!(parsed.extra_groups[0].group_name, "Spark · 5h");
        assert_eq!(parsed.extra_groups[0].remaining_percent, 75);
        assert_eq!(parsed.extra_groups[1].group_name, "Spark · 周");
        assert_eq!(parsed.extra_groups[1].remaining_percent, 60);
    }
}
