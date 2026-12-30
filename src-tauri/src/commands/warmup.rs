//! Codex automatic/manual warmup evaluation and execution commands.

use chrono::Utc;
use tauri::State;

use crate::core::warmup::{
    compute_next_idle_retry, evaluate_codex_warmup, is_prev_reset_expired,
    order_codex_accounts_for_warmup, send_codex_warmup_ping, WarmupChainTracker, WarmupDecision,
    WarmupRunOutcome, WarmupWindowRecord, FIVE_HOURS_SECS,
};
use crate::error::AppResult;
use crate::models::PlatformKind;

use super::state::{
    decorate_accounts_with_agy, ensure_fresh_codex_credential, lock_state,
    refresh_single_codex_quota, AppState,
};

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountWarmupStatus {
    pub account_id: String,
    pub email: String,
    pub is_active: bool,
    pub hourly_remaining_percent: Option<i32>,
    pub decision: WarmupDecision,
    pub last_warmed_at: Option<String>,
}

#[tauri::command]
pub fn evaluate_codex_warmup_status(
    state: State<'_, AppState>,
) -> AppResult<Vec<AccountWarmupStatus>> {
    let guard = lock_state(&state)?;
    let settings = guard.db.get_settings()?;
    let (accounts, _, _) = decorate_accounts_with_agy(
        guard.db.list_accounts()?,
        guard.active_antigravity_identity.as_deref(),
    );
    let codex_accounts = order_codex_accounts_for_warmup(
        accounts
            .into_iter()
            .filter(|a| a.platform == PlatformKind::Codex && a.enabled)
            .collect(),
    );

    let now = Utc::now();
    let mut results = Vec::new();
    let mut chain = WarmupChainTracker::new();

    for acc in &codex_accounts {
        let chain_ctx = chain.context_and_advance(acc);
        let prev_state = guard.db.get_warmup_window_state(&acc.id, "5h")?;
        let decision = evaluate_codex_warmup(acc, &settings, prev_state.as_ref(), chain_ctx, now);
        results.push(AccountWarmupStatus {
            account_id: acc.id.clone(),
            email: acc.email.clone(),
            is_active: acc.is_active,
            hourly_remaining_percent: acc.quota.as_ref().and_then(|q| q.hourly_remaining_percent),
            decision,
            last_warmed_at: prev_state.and_then(|s| s.warmed_at),
        });
    }

    Ok(results)
}

/// Evaluates Codex accounts sequentially and executes at most one due warmup ping (or a targeted account),
/// updating persistent `WarmupWindowRecord` state and redacted `OperationLog`.
#[tauri::command]
pub async fn run_codex_warmup_now(
    state: State<'_, AppState>,
    account_id: Option<String>,
) -> AppResult<Vec<WarmupRunOutcome>> {
    // When running a full check ("立即检查") while either scheduled warmup or relay is enabled,
    // refresh live quotas for enabled Codex accounts first so rules evaluate against live data.
    if account_id.is_none() {
        let refresh_ids: Vec<String> = {
            let guard = lock_state(&state)?;
            let current_settings = guard.db.get_settings()?;
            if current_settings.codex_warmup_enabled || current_settings.codex_warmup_relay_enabled
            {
                guard
                    .db
                    .list_accounts()?
                    .into_iter()
                    .filter(|a| {
                        a.platform == PlatformKind::Codex
                            && a.enabled
                            && a.has_oauth_credential
                            && !a.requires_reauth
                    })
                    .map(|a| a.id)
                    .collect()
            } else {
                Vec::new()
            }
        };
        for id in refresh_ids {
            let _ = refresh_single_codex_quota(&state, &id).await;
        }
    }

    let (settings, candidates, official_models, cache_path) = {
        let guard = lock_state(&state)?;
        let settings = guard.db.get_settings()?;
        let (accounts, _, _) = decorate_accounts_with_agy(
            guard.db.list_accounts()?,
            guard.active_antigravity_identity.as_deref(),
        );
        let codex = order_codex_accounts_for_warmup(
            accounts
                .into_iter()
                .filter(|a| {
                    a.platform == PlatformKind::Codex
                        && (account_id.is_some() || a.enabled)
                })
                .collect(),
        );
        let official_models = guard
            .db
            .list_models()
            .unwrap_or_default()
            .into_iter()
            .filter(|m| m.source_type == "official")
            .collect::<Vec<_>>();
        let cache_path = guard.app_data_dir.join("codex-official-models.cache.json");
        (settings, codex, official_models, cache_path)
    };

    let now = Utc::now();
    let mut outcomes = Vec::new();
    let mut chain = WarmupChainTracker::new();
    let mut executed_count = 0usize;

    for acc in &candidates {
        let chain_ctx = chain.context_and_advance(acc);
        if let Some(ref target_id) = account_id {
            if &acc.id != target_id {
                continue;
            }
        }
        // Never blast all accounts concurrently: execute at most one scheduled warmup per pass.
        if account_id.is_none() && executed_count >= 1 {
            break;
        }

        let prev_state = {
            let guard = lock_state(&state)?;
            guard.db.get_warmup_window_state(&acc.id, "5h")?
        };
        let mut decision =
            evaluate_codex_warmup(acc, &settings, prev_state.as_ref(), chain_ctx, now);

        // Allow manual single-account warmup as long as credentials are valid and paid-credit guard allows it.
        if account_id.is_some()
            && !decision.should_warmup
            && acc.enabled
            && acc.has_oauth_credential
            && !acc.requires_reauth
            && !decision.reason.contains("Credits")
        {
            decision.should_warmup = true;
            decision.reason = "手动触发单号预热".to_owned();
        }

        if !decision.should_warmup {
            outcomes.push(WarmupRunOutcome {
                account_id: acc.id.clone(),
                email: acc.email.clone(),
                triggered: false,
                reason: decision.reason,
                error: None,
                executed_at: now.to_rfc3339(),
            });
            continue;
        }

        executed_count += 1;
        let run_result: AppResult<()> = async {
            let blob = ensure_fresh_codex_credential(&state, &acc.id, false).await?;
            send_codex_warmup_ping(&blob, &official_models, Some(&cache_path)).await
        }
        .await;

        let mut next_state = prev_state.unwrap_or_else(|| WarmupWindowRecord {
            account_id: acc.id.clone(),
            window_name: "5h".to_owned(),
            ..WarmupWindowRecord::default()
        });

        match run_result {
            Ok(()) => {
                let prev_reset_at = acc
                    .quota
                    .as_ref()
                    .and_then(|q| q.hourly_reset_at.clone());
                let _ = refresh_single_codex_quota(&state, &acc.id).await;

                let (fresh_rem, fresh_reset_at) = {
                    let guard = lock_state(&state)?;
                    let refreshed = guard
                        .db
                        .list_accounts()
                        .ok()
                        .and_then(|list| list.into_iter().find(|a| a.id == acc.id));
                    (
                        refreshed
                            .as_ref()
                            .and_then(|a| a.quota.as_ref())
                            .and_then(|q| q.hourly_remaining_percent),
                        refreshed
                            .as_ref()
                            .and_then(|a| a.quota.as_ref())
                            .and_then(|q| q.hourly_reset_at.clone())
                            .or(prev_reset_at.clone()),
                    )
                };

                let window_activated = fresh_rem.is_some_and(|r| r < 100)
                    || fresh_reset_at.as_deref().is_some_and(|iso| {
                        chrono::DateTime::parse_from_rfc3339(iso)
                            .is_ok_and(|dt| dt.with_timezone(&Utc) > now)
                            && fresh_reset_at != prev_reset_at
                    });

                next_state.warmed_at = Some(now.to_rfc3339());
                next_state.last_resets_at = fresh_reset_at;
                if let Some(dk) = decision.daily_key {
                    next_state.last_daily_key = Some(dk);
                }
                next_state.pending = false;
                next_state.failed_count = 0;
                if window_activated {
                    next_state.idle_retries = 0;
                    next_state.next_retry_at = None;
                } else {
                    next_state.idle_retries += 1;
                    next_state.next_retry_at =
                        Some(compute_next_idle_retry(next_state.idle_retries, now));
                }

                {
                    let guard = lock_state(&state)?;
                    guard.db.save_warmup_window_state(&next_state)?;
                    let _ = guard.db.append_log(
                        "warmup",
                        &acc.email,
                        &decision.reason,
                        "ok",
                        None,
                    );
                }

                outcomes.push(WarmupRunOutcome {
                    account_id: acc.id.clone(),
                    email: acc.email.clone(),
                    triggered: true,
                    reason: decision.reason,
                    error: None,
                    executed_at: now.to_rfc3339(),
                });
            }
            Err(err) => {
                let err_str = err
                    .to_string()
                    .trim_start_matches("参数无效:")
                    .trim_start_matches("未找到:")
                    .trim()
                    .to_owned();
                next_state.pending = true;
                let prev_expired = is_prev_reset_expired(next_state.last_resets_at.as_deref(), now);
                next_state.failed_count = if prev_expired {
                    1
                } else {
                    next_state.failed_count + 1
                };
                next_state.last_resets_at = acc
                    .quota
                    .as_ref()
                    .and_then(|q| q.hourly_reset_at.clone())
                    .or_else(|| {
                        Some((now + chrono::Duration::seconds(FIVE_HOURS_SECS)).to_rfc3339())
                    });
                next_state.next_retry_at =
                    Some(compute_next_idle_retry(next_state.failed_count, now));
                {
                    let guard = lock_state(&state)?;
                    guard.db.save_warmup_window_state(&next_state)?;
                    let _ = guard.db.append_log(
                        "warmup",
                        &acc.email,
                        &decision.reason,
                        "error",
                        Some(&err_str),
                    );
                }
                outcomes.push(WarmupRunOutcome {
                    account_id: acc.id.clone(),
                    email: acc.email.clone(),
                    triggered: true,
                    reason: decision.reason,
                    error: Some(err_str),
                    executed_at: now.to_rfc3339(),
                });
            }
        }
    }

    Ok(outcomes)
}
