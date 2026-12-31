//! Codex & Antigravity automatic/manual warmup evaluation and execution commands.

use chrono::{DateTime, Utc};
use tauri::{AppHandle, State};

use crate::adapters::antigravity::credential::{
    AntigravityCredentialBlob, ANTIGRAVITY_VAULT_CREDENTIAL_KIND,
};
use crate::adapters::antigravity::quota::fetch_antigravity_quota_via_cli_with_refresh;
use crate::adapters::antigravity::warmup::{
    send_antigravity_warmup_ping, AntigravityQuotaFamily,
};
use crate::core::db::Database;
use crate::core::warmup::{
    antigravity_target_families, antigravity_window_state_key, compute_next_idle_retry,
    evaluate_antigravity_warmup, evaluate_codex_warmup, extract_antigravity_family_quota,
    is_prev_reset_expired, order_antigravity_accounts_for_warmup, order_codex_accounts_for_warmup,
    parse_antigravity_window_token, send_codex_warmup_ping, AntigravityWarmupChainTracker,
    WarmupChainTracker, WarmupDecision, WarmupRunOutcome, WarmupWindowRecord, FIVE_HOURS_SECS,
    SEVEN_DAYS_SECS,
};
use crate::error::AppResult;
use crate::models::{AccountSummary, PlatformKind};

use super::quota_scheduler::refresh_single_antigravity_quota_inner;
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

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityAccountWarmupStatus {
    pub account_id: String,
    pub email: String,
    pub is_active: bool,
    pub gemini_h5_remaining_percent: Option<i32>,
    pub gemini_weekly_remaining_percent: Option<i32>,
    pub claude_h5_remaining_percent: Option<i32>,
    pub claude_weekly_remaining_percent: Option<i32>,
    pub decision: WarmupDecision,
    pub last_warmed_at: Option<String>,
}

/// Passively records observed active future weekly reset boundaries so `weekly_reset` mode
/// detects the moment a 7-day cycle completes even if the account was never warmed previously.
pub(crate) fn observe_antigravity_weekly_boundaries(
    db: &Database,
    account: &AccountSummary,
    now: DateTime<Utc>,
) {
    for family in [AntigravityQuotaFamily::Gemini, AntigravityQuotaFamily::Claude] {
        let q = extract_antigravity_family_quota(account, family);
        let Some(ref reset_iso) = q.weekly_reset_at else {
            continue;
        };
        let Ok(reset_dt) = DateTime::parse_from_rfc3339(reset_iso) else {
            continue;
        };
        let until_secs = reset_dt.with_timezone(&Utc).signed_duration_since(now).num_seconds();
        // Only record actively ticking weekly windows (< 7d - 15m or usage already < 100%).
        let ticking = until_secs > 0
            && (q.weekly_remaining_percent.is_some_and(|r| r < 100)
                || until_secs < SEVEN_DAYS_SECS - 15 * 60);
        if !ticking {
            continue;
        }
        let key = antigravity_window_state_key(family, true);
        let existing = db.get_warmup_window_state(&account.id, &key).ok().flatten();
        // Never overwrite an already-expired boundary that is waiting to trigger a weekly warmup.
        let has_expired_boundary = existing.as_ref().is_some_and(|rec| {
            rec.last_resets_at.is_some()
                && is_prev_reset_expired(rec.last_resets_at.as_deref(), now)
        });
        if has_expired_boundary {
            continue;
        }
        if existing.as_ref().and_then(|r| r.last_resets_at.as_deref()) == Some(reset_iso.as_str()) {
            continue;
        }
        let mut next = existing.unwrap_or_else(|| WarmupWindowRecord {
            account_id: account.id.clone(),
            window_name: key,
            ..WarmupWindowRecord::default()
        });
        next.last_resets_at = Some(reset_iso.clone());
        let _ = db.save_warmup_window_state(&next);
    }
}

#[tauri::command]
pub fn evaluate_antigravity_warmup_status(
    state: State<'_, AppState>,
) -> AppResult<Vec<AntigravityAccountWarmupStatus>> {
    let guard = lock_state(&state)?;
    let settings = guard.db.get_settings()?;
    let (accounts, _, _) = decorate_accounts_with_agy(
        guard.db.list_accounts()?,
        guard.active_antigravity_identity.as_deref(),
    );
    let agy_accounts = order_antigravity_accounts_for_warmup(
        accounts
            .into_iter()
            .filter(|a| a.platform == PlatformKind::AntigravityDesktop && a.enabled)
            .collect(),
    );

    let now = Utc::now();
    let families = antigravity_target_families(&settings.antigravity_warmup_target_group);
    let mut results = Vec::new();
    let mut chain = AntigravityWarmupChainTracker::new();

    for acc in &agy_accounts {
        observe_antigravity_weekly_boundaries(&guard.db, acc, now);
        let chain_ctx = chain.context_and_advance(acc);
        let decision = evaluate_antigravity_warmup(acc, &settings, chain_ctx, now, |fam, is_wk| {
            let key = antigravity_window_state_key(fam, is_wk);
            guard.db.get_warmup_window_state(&acc.id, &key).ok().flatten()
        });

        let mut last_warmed_at: Option<String> = None;
        for &fam in &families {
            for is_wk in [false, true] {
                let key = antigravity_window_state_key(fam, is_wk);
                if let Some(ts) = guard
                    .db
                    .get_warmup_window_state(&acc.id, &key)
                    .ok()
                    .flatten()
                    .and_then(|s| s.warmed_at)
                {
                    if last_warmed_at
                        .as_deref()
                        .map_or(true, |cur| ts.as_str() > cur)
                    {
                        last_warmed_at = Some(ts);
                    }
                }
            }
        }

        let gemini_q = extract_antigravity_family_quota(acc, AntigravityQuotaFamily::Gemini);
        let claude_q = extract_antigravity_family_quota(acc, AntigravityQuotaFamily::Claude);

        results.push(AntigravityAccountWarmupStatus {
            account_id: acc.id.clone(),
            email: acc.email.clone(),
            is_active: acc.is_active,
            gemini_h5_remaining_percent: gemini_q.h5_remaining_percent,
            gemini_weekly_remaining_percent: gemini_q.weekly_remaining_percent,
            claude_h5_remaining_percent: claude_q.h5_remaining_percent,
            claude_weekly_remaining_percent: claude_q.weekly_remaining_percent,
            decision,
            last_warmed_at,
        });
    }

    Ok(results)
}

/// Shared Antigravity warmup executor used by both the manual/check IPC command and the
/// 5-minute background scheduler. Performs 1-time forced OAuth refresh recovery on expired
/// pre-prompt ACP tokens, refreshes quotas after ping, and persists window states & logs.
pub(crate) async fn execute_antigravity_account_warmup(
    state: &AppState,
    acc: &AccountSummary,
    targets: &[(AntigravityQuotaFamily, bool)],
    reason: &str,
    daily_key: Option<&str>,
    log_prefix: &str,
    now: DateTime<Utc>,
) -> WarmupRunOutcome {
    let loaded = {
        let Ok(guard) = lock_state(state) else {
            return WarmupRunOutcome {
                account_id: acc.id.clone(),
                email: acc.email.clone(),
                triggered: true,
                reason: reason.to_owned(),
                error: Some("内部状态锁异常".to_owned()),
                executed_at: now.to_rfc3339(),
            };
        };
        let meta = guard.db.get_account_credential_meta(&acc.id);
        match meta {
            Ok((account_meta, Some(cred_ref))) => match guard
                .vault
                .unseal::<AntigravityCredentialBlob>(&cred_ref, ANTIGRAVITY_VAULT_CREDENTIAL_KIND)
            {
                Ok(Some(blob)) => Ok((
                    account_meta.token_generation,
                    cred_ref,
                    blob,
                    guard.app_data_dir.clone(),
                )),
                _ => Err("未在本地密库找到该账号的 Antigravity 登录凭据".to_owned()),
            },
            _ => Err("该账号尚未绑定官方登录凭据，请先授权或导入本机".to_owned()),
        }
    };

    let (mut generation, cred_ref, mut blob, app_data_dir) = match loaded {
        Ok(tuple) => tuple,
        Err(msg) => {
            return WarmupRunOutcome {
                account_id: acc.id.clone(),
                email: acc.email.clone(),
                triggered: true,
                reason: reason.to_owned(),
                error: Some(msg),
                executed_at: now.to_rfc3339(),
            };
        }
    };

    let mut errors: Vec<String> = Vec::new();
    let mut succeeded_models: Vec<String> = Vec::new();
    let mut refreshed_token_once = false;

    for &(family, is_weekly) in targets {
        let window_key = antigravity_window_state_key(family, is_weekly);
        let prev_state = lock_state(state)
            .ok()
            .and_then(|g| g.db.get_warmup_window_state(&acc.id, &window_key).ok())
            .flatten();

        let ping_res = match send_antigravity_warmup_ping(&app_data_dir, &blob, family).await {
            Ok(ok) => Ok(ok),
            Err(first_err) if first_err.recoverable_auth && !refreshed_token_once => {
                refreshed_token_once = true;
                let flight_lock = state.refresh_gate.lock_for(&acc.id);
                let _flight_guard = flight_lock.lock().await;
                let refresh_ok =
                    fetch_antigravity_quota_via_cli_with_refresh(&app_data_dir, &mut blob, true)
                        .await;
                if let Ok(outcome) = refresh_ok {
                    if let Ok(guard) = lock_state(state) {
                        if guard
                            .db
                            .bump_token_generation_if_current(
                                &acc.id,
                                generation,
                                outcome.subscription_tier.as_deref(),
                            )
                            .unwrap_or(false)
                        {
                            generation += 1;
                            if outcome.token_refreshed {
                                let _ = guard.vault.seal(
                                    &cred_ref,
                                    ANTIGRAVITY_VAULT_CREDENTIAL_KIND,
                                    &blob,
                                );
                            }
                            let _ = guard
                                .db
                                .save_grouped_quota_snapshots(&acc.id, &outcome.groups);
                        }
                    }
                    send_antigravity_warmup_ping(&app_data_dir, &blob, family).await
                } else {
                    Err(first_err)
                }
            }
            Err(err) => Err(err),
        };

        match ping_res {
            Ok(ok) => {
                succeeded_models.push(format!("{}: {}", family.display_name(), ok.model_id));
                let _ = refresh_single_antigravity_quota_inner(state, &acc.id).await;

                let fresh_quota = lock_state(state).ok().and_then(|guard| {
                    guard
                        .db
                        .list_accounts()
                        .ok()
                        .and_then(|list| list.into_iter().find(|a| a.id == acc.id))
                        .map(|a| extract_antigravity_family_quota(&a, family))
                });
                let fallback_quota = extract_antigravity_family_quota(acc, family);
                let effective_q = fresh_quota.unwrap_or(fallback_quota);

                // Persist state for the target window, and also sync the 5h window when a
                // weekly warmup ran (since every model prompt activates both 5h and weekly).
                let keys_to_update: Vec<(String, Option<String>)> = if is_weekly {
                    vec![
                        (
                            antigravity_window_state_key(family, true),
                            effective_q.weekly_reset_at,
                        ),
                        (
                            antigravity_window_state_key(family, false),
                            effective_q.h5_reset_at,
                        ),
                    ]
                } else {
                    vec![(window_key, effective_q.h5_reset_at)]
                };

                if let Ok(guard) = lock_state(state) {
                    for (k, reset_at) in keys_to_update {
                        let mut next_state = guard
                            .db
                            .get_warmup_window_state(&acc.id, &k)
                            .ok()
                            .flatten()
                            .unwrap_or_else(|| WarmupWindowRecord {
                                account_id: acc.id.clone(),
                                window_name: k,
                                ..WarmupWindowRecord::default()
                            });
                        next_state.warmed_at = Some(now.to_rfc3339());
                        next_state.last_resets_at = reset_at;
                        if let Some(dk) = daily_key {
                            next_state.last_daily_key = Some(dk.to_owned());
                        }
                        next_state.pending = false;
                        next_state.failed_count = 0;
                        next_state.idle_retries = 0;
                        next_state.next_retry_at = None;
                        let _ = guard.db.save_warmup_window_state(&next_state);
                    }
                    let _ = guard.db.append_log(
                        "warmup",
                        &acc.email,
                        &format!(
                            "{log_prefix}{reason} ({}: {})",
                            family.display_name(),
                            ok.model_id
                        ),
                        "ok",
                        None,
                    );
                }
            }
            Err(err) => {
                let mut next_state = prev_state.unwrap_or_else(|| WarmupWindowRecord {
                    account_id: acc.id.clone(),
                    window_name: window_key,
                    ..WarmupWindowRecord::default()
                });
                let prev_expired = is_prev_reset_expired(next_state.last_resets_at.as_deref(), now);
                next_state.pending = true;
                next_state.failed_count = if prev_expired {
                    1
                } else {
                    next_state.failed_count + 1
                };
                let q = extract_antigravity_family_quota(acc, family);
                let fallback_span = if is_weekly {
                    SEVEN_DAYS_SECS
                } else {
                    FIVE_HOURS_SECS
                };
                next_state.last_resets_at = if is_weekly {
                    q.weekly_reset_at
                } else {
                    q.h5_reset_at
                }
                .or_else(|| Some((now + chrono::Duration::seconds(fallback_span)).to_rfc3339()));
                next_state.next_retry_at =
                    Some(compute_next_idle_retry(next_state.failed_count, now));

                if let Ok(guard) = lock_state(state) {
                    let _ = guard.db.save_warmup_window_state(&next_state);
                    if err.requires_reauth {
                        let _ = guard.db.mark_account_reauth_if_current(
                            &acc.id,
                            generation,
                            &err.message,
                        );
                    }
                    let _ = guard.db.append_log(
                        "warmup",
                        &acc.email,
                        &format!("{log_prefix}{reason} ({})", family.display_name()),
                        "error",
                        Some(&err.message),
                    );
                }
                errors.push(format!("{} {}", family.display_name(), err.message));
            }
        }
    }

    let final_error = if errors.is_empty() {
        None
    } else {
        Some(errors.join("；"))
    };
    let final_reason = if succeeded_models.is_empty() {
        reason.to_owned()
    } else {
        format!("{reason} · {}", succeeded_models.join(", "))
    };

    WarmupRunOutcome {
        account_id: acc.id.clone(),
        email: acc.email.clone(),
        triggered: true,
        reason: final_reason,
        error: final_error,
        executed_at: now.to_rfc3339(),
    }
}

/// Evaluates Antigravity accounts sequentially and executes at most one due warmup pass
/// (or a targeted account for manual single-account warmup).
#[tauri::command]
pub async fn run_antigravity_warmup_now(
    app: AppHandle,
    state: State<'_, AppState>,
    account_id: Option<String>,
) -> AppResult<Vec<WarmupRunOutcome>> {
    // When running a full check ("立即检查") while either scheduled warmup or relay is enabled,
    // refresh live Antigravity quotas first so rules evaluate against fresh data.
    if account_id.is_none() {
        let refresh_ids: Vec<String> = {
            let guard = lock_state(&state)?;
            let current_settings = guard.db.get_settings()?;
            if current_settings.antigravity_warmup_enabled
                || current_settings.antigravity_warmup_relay_enabled
            {
                guard
                    .db
                    .list_accounts()?
                    .into_iter()
                    .filter(|a| {
                        a.platform == PlatformKind::AntigravityDesktop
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
            let _ = refresh_single_antigravity_quota_inner(&state, &id).await;
        }
    }

    let (settings, candidates) = {
        let guard = lock_state(&state)?;
        let settings = guard.db.get_settings()?;
        let (accounts, _, _) = decorate_accounts_with_agy(
            guard.db.list_accounts()?,
            guard.active_antigravity_identity.as_deref(),
        );
        let agy = order_antigravity_accounts_for_warmup(
            accounts
                .into_iter()
                .filter(|a| {
                    a.platform == PlatformKind::AntigravityDesktop
                        && (account_id.is_some() || a.enabled)
                })
                .collect(),
        );
        (settings, agy)
    };

    let now = Utc::now();
    let mut outcomes = Vec::new();
    let mut chain = AntigravityWarmupChainTracker::new();
    let mut executed_count = 0usize;
    let is_weekly_mode = settings
        .antigravity_warmup_mode
        .trim()
        .eq_ignore_ascii_case("weekly_reset");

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

        let mut decision = {
            let guard = lock_state(&state)?;
            observe_antigravity_weekly_boundaries(&guard.db, acc, now);
            evaluate_antigravity_warmup(acc, &settings, chain_ctx, now, |fam, is_wk| {
                let key = antigravity_window_state_key(fam, is_wk);
                guard.db.get_warmup_window_state(&acc.id, &key).ok().flatten()
            })
        };

        let mut target_windows: Vec<(AntigravityQuotaFamily, bool)> = decision
            .windows
            .iter()
            .filter_map(|tok| parse_antigravity_window_token(tok))
            .collect();

        // Allow manual single-account warmup as long as credentials are valid and the target
        // family isn't exhausted (preventing unintended AI Credits spend).
        if account_id.is_some()
            && !decision.should_warmup
            && acc.enabled
            && acc.has_oauth_credential
            && !acc.requires_reauth
            && !decision.reason.contains("AI Credits")
        {
            let families = antigravity_target_families(&settings.antigravity_warmup_target_group);
            let manual_targets: Vec<(AntigravityQuotaFamily, bool)> = families
                .into_iter()
                .filter(|&fam| {
                    let q = extract_antigravity_family_quota(acc, fam);
                    q.h5_remaining_percent != Some(0) && q.weekly_remaining_percent != Some(0)
                })
                .map(|fam| (fam, is_weekly_mode))
                .collect();
            if !manual_targets.is_empty() {
                decision.should_warmup = true;
                decision.reason = "手动触发单号预热".to_owned();
                target_windows = manual_targets;
            }
        }

        if !decision.should_warmup || target_windows.is_empty() {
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
        let outcome = execute_antigravity_account_warmup(
            &state,
            acc,
            &target_windows,
            &decision.reason,
            decision.daily_key.as_deref(),
            "",
            now,
        )
        .await;
        outcomes.push(outcome);
        crate::refresh_tray_menu(&app);
    }

    Ok(outcomes)
}
