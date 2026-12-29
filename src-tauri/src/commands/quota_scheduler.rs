//! Background and interactive quota auto-refresh scheduler with single-flight cooldowns.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use chrono::{DateTime, Utc};
use tauri::{AppHandle, Emitter, Manager};

use crate::adapters::antigravity::credential::{
    AntigravityCredentialBlob, ANTIGRAVITY_VAULT_CREDENTIAL_KIND,
};
use crate::adapters::antigravity::quota::fetch_antigravity_quota_via_cli;
use crate::models::{AccountSummary, PlatformKind};

use super::state::{decorate_accounts_with_agy, refresh_single_codex_quota, AppState};

/// Hard minimum cooldown between passive/automatic quota fetches per account.
const AUTO_REFRESH_MIN_COOLDOWN_SECS: i64 = 30;
/// Active Codex & Antigravity accounts auto-refresh on every 5-minute wall-clock beat.
const AUTO_REFRESH_ACTIVE_BEAT_SECS: i64 = 4 * 60 + 30;
/// Non-active enabled pool accounts follow the 15-minute background cadence.
const AUTO_REFRESH_POOL_BEAT_SECS: i64 = 14 * 60 + 30;
/// Startup / focus / tray-open interactive freshness threshold.
pub const AUTO_REFRESH_INTERACTIVE_STALE_SECS: i64 = 60;

#[derive(Debug, Clone, Copy)]
pub enum AutoRefreshScope {
    /// Only active Codex + active Antigravity accounts (used on tray open & window focus).
    ActiveOnly { max_age_secs: i64 },
    /// All enabled accounts on startup if cached quota is stale.
    Startup,
    /// Wall-clock 5-minute scheduler tick: active accounts every ~5m, pool accounts every ~15m.
    BackgroundBeat,
}

#[derive(Default)]
struct AutoRefreshGateState {
    in_flight: HashSet<String>,
    last_attempt: HashMap<String, Instant>,
}

fn auto_refresh_gate() -> &'static Mutex<AutoRefreshGateState> {
    static GATE: OnceLock<Mutex<AutoRefreshGateState>> = OnceLock::new();
    GATE.get_or_init(|| Mutex::new(AutoRefreshGateState::default()))
}

fn try_claim_auto_refresh_slot(account_id: &str, force: bool) -> bool {
    let Ok(mut gate) = auto_refresh_gate().lock() else {
        return false;
    };
    if gate.in_flight.contains(account_id) {
        return false;
    }
    if !force {
        if let Some(prev) = gate.last_attempt.get(account_id) {
            if prev.elapsed().as_secs() < AUTO_REFRESH_MIN_COOLDOWN_SECS as u64 {
                return false;
            }
        }
    }
    gate.in_flight.insert(account_id.to_owned());
    gate.last_attempt
        .insert(account_id.to_owned(), Instant::now());
    true
}

fn release_auto_refresh_slot(account_id: &str) {
    if let Ok(mut gate) = auto_refresh_gate().lock() {
        gate.in_flight.remove(account_id);
        gate.last_attempt
            .insert(account_id.to_owned(), Instant::now());
    }
}

fn parse_rfc3339_utc(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn latest_quota_collected_at(acc: &AccountSummary) -> Option<DateTime<Utc>> {
    match acc.platform {
        PlatformKind::Codex => acc
            .quota
            .as_ref()
            .and_then(|q| q.collected_at.as_deref())
            .and_then(parse_rfc3339_utc)
            .or_else(|| acc.last_checked_at.as_deref().and_then(parse_rfc3339_utc)),
        PlatformKind::AntigravityDesktop => acc
            .quota_groups
            .iter()
            .filter_map(|g| parse_rfc3339_utc(&g.collected_at))
            .max()
            .or_else(|| acc.last_checked_at.as_deref().and_then(parse_rfc3339_utc)),
    }
}

fn has_passed_uncollected_reset(
    acc: &AccountSummary,
    collected_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> bool {
    let mut reset_candidates: Vec<&str> = Vec::new();
    if let Some(q) = &acc.quota {
        if let Some(ref iso) = q.hourly_reset_at {
            reset_candidates.push(iso.as_str());
        }
        if let Some(ref iso) = q.weekly_reset_at {
            reset_candidates.push(iso.as_str());
        }
    }
    for g in &acc.quota_groups {
        if let Some(ref iso) = g.reset_at {
            reset_candidates.push(iso.as_str());
        }
    }
    reset_candidates
        .into_iter()
        .filter_map(parse_rfc3339_utc)
        .any(|reset_at| reset_at <= now && collected_at < reset_at)
}

/// Evaluates whether an account's cached quota should be automatically refreshed
/// following anti-spam cooldown (30s) + reset-boundary catchup + staleness interval.
pub fn account_needs_auto_refresh(
    acc: &AccountSummary,
    max_age_secs: i64,
    now: DateTime<Utc>,
) -> bool {
    if !acc.enabled || !acc.has_oauth_credential || acc.requires_reauth {
        return false;
    }
    let Some(collected) = latest_quota_collected_at(acc) else {
        return true;
    };
    let age_secs = (now - collected).num_seconds();
    if age_secs < AUTO_REFRESH_MIN_COOLDOWN_SECS {
        return false;
    }
    if has_passed_uncollected_reset(acc, collected, now) {
        return true;
    }
    age_secs >= max_age_secs
}

/// 后台刷新只更新原授权，退出或重新授权后丢弃旧结果。
pub(crate) async fn refresh_single_antigravity_quota_inner(
    state: &AppState,
    account_id: &str,
) -> bool {
    let flight_lock = state.refresh_gate.lock_for(account_id);
    let _flight_guard = flight_lock.lock().await;

    let meta = {
        let Ok(guard) = state.core.lock() else {
            return false;
        };
        let Ok((account, Some(cred_ref))) = guard.db.get_account_credential_meta(account_id) else {
            return false;
        };
        let Ok(Some(blob)) = guard
            .vault
            .unseal::<AntigravityCredentialBlob>(&cred_ref, ANTIGRAVITY_VAULT_CREDENTIAL_KIND)
        else {
            return false;
        };
        (account.token_generation, cred_ref, blob, guard.app_data_dir.clone())
    };
    let (generation, cred_ref, mut blob, app_data_dir) = meta;
    let Ok(outcome) = fetch_antigravity_quota_via_cli(&app_data_dir, &mut blob).await else {
        return false;
    };
    if let Ok(guard) = state.core.lock() {
        if !guard.db.bump_token_generation_if_current(
            account_id, generation, outcome.subscription_tier.as_deref(),
        ).unwrap_or(false) {
            return false;
        }
        if outcome.token_refreshed {
            let _ = guard
                .vault
                .seal(&cred_ref, ANTIGRAVITY_VAULT_CREDENTIAL_KIND, &blob);
        }
        let _ = guard
            .db
            .save_grouped_quota_snapshots(account_id, &outcome.groups);
        true
    } else {
        false
    }
}

/// Automatically refreshes stale Codex & Antigravity quotas based on scope, respecting
/// single-flight deduplication and 30-second per-account cooldown.
pub async fn auto_refresh_stale_quotas(app: &AppHandle, scope: AutoRefreshScope) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };

    let decorated = {
        let Ok(guard) = state.core.lock() else {
            return;
        };
        let Ok(raw) = guard.db.list_accounts() else {
            return;
        };
        let cached_agy = guard.active_antigravity_identity.clone();
        drop(guard);
        let (accounts, _, _) = decorate_accounts_with_agy(raw, cached_agy.as_deref());
        accounts
    };

    let now = Utc::now();

    let active_codex_id = decorated
        .iter()
        .find(|a| a.platform == PlatformKind::Codex && a.is_active)
        .or_else(|| {
            decorated.iter().find(|a| {
                a.platform == PlatformKind::Codex
                    && a.enabled
                    && a.has_oauth_credential
                    && !a.requires_reauth
            })
        })
        .map(|a| a.id.clone());

    let active_agy_id = decorated
        .iter()
        .find(|a| a.platform == PlatformKind::AntigravityDesktop && a.is_active)
        .or_else(|| {
            decorated.iter().find(|a| {
                a.platform == PlatformKind::AntigravityDesktop
                    && a.enabled
                    && a.has_oauth_credential
                    && !a.requires_reauth
            })
        })
        .map(|a| a.id.clone());

    let mut codex_targets = Vec::new();
    let mut agy_targets = Vec::new();

    for acc in &decorated {
        let is_primary = match acc.platform {
            PlatformKind::Codex => active_codex_id.as_deref() == Some(acc.id.as_str()),
            PlatformKind::AntigravityDesktop => active_agy_id.as_deref() == Some(acc.id.as_str()),
        };

        let max_age_secs = match scope {
            AutoRefreshScope::ActiveOnly { max_age_secs } => {
                if !is_primary {
                    continue;
                }
                max_age_secs
            }
            AutoRefreshScope::Startup => AUTO_REFRESH_INTERACTIVE_STALE_SECS,
            AutoRefreshScope::BackgroundBeat => {
                if is_primary {
                    AUTO_REFRESH_ACTIVE_BEAT_SECS
                } else {
                    AUTO_REFRESH_POOL_BEAT_SECS
                }
            }
        };

        if !account_needs_auto_refresh(acc, max_age_secs, now) {
            continue;
        }
        if !try_claim_auto_refresh_slot(&acc.id, false) {
            continue;
        }
        match acc.platform {
            PlatformKind::Codex => codex_targets.push(acc.id.clone()),
            PlatformKind::AntigravityDesktop => agy_targets.push(acc.id.clone()),
        }
    }

    if codex_targets.is_empty() && agy_targets.is_empty() {
        return;
    }

    let _ = app.emit("switchyard://auto-refresh-state", true);

    let codex_fut = async {
        for id in codex_targets {
            let ok = refresh_single_codex_quota(&state, &id).await.is_ok();
            release_auto_refresh_slot(&id);
            if ok {
                crate::refresh_tray_menu(app);
            }
        }
    };

    let agy_fut = async {
        for id in agy_targets {
            let ok = refresh_single_antigravity_quota_inner(&state, &id).await;
            release_auto_refresh_slot(&id);
            if ok {
                crate::refresh_tray_menu(app);
            }
        }
    };

    tokio::join!(codex_fut, agy_fut);
    let _ = app.emit("switchyard://auto-refresh-state", false);
}

/// Force-refreshes enabled Codex & Antigravity account quotas from an explicit user tray refresh
/// (bypassing the 30s passive cooldown) and broadcasts updates to both windows.
pub async fn refresh_all_quotas_for_tray(app: &AppHandle) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    let (codex_ids, agy_ids) = {
        let Ok(guard) = state.core.lock() else {
            return;
        };
        let Ok(all) = guard.db.list_accounts() else {
            return;
        };
        let codex: Vec<String> = all
            .iter()
            .filter(|a| a.platform == PlatformKind::Codex && a.enabled && a.has_oauth_credential)
            .map(|a| a.id.clone())
            .collect();
        let agy: Vec<String> = all
            .iter()
            .filter(|a| {
                a.platform == PlatformKind::AntigravityDesktop
                    && a.enabled
                    && a.has_oauth_credential
            })
            .map(|a| a.id.clone())
            .collect();
        (codex, agy)
    };

    let claimed_codex: Vec<String> = codex_ids
        .into_iter()
        .filter(|id| try_claim_auto_refresh_slot(id, true))
        .collect();
    let claimed_agy: Vec<String> = agy_ids
        .into_iter()
        .filter(|id| try_claim_auto_refresh_slot(id, true))
        .collect();

    let codex_fut = async {
        for id in claimed_codex {
            let _ = refresh_single_codex_quota(&state, &id).await;
            release_auto_refresh_slot(&id);
            crate::refresh_tray_menu(app);
        }
    };

    let agy_fut = async {
        for id in claimed_agy {
            let _ = refresh_single_antigravity_quota_inner(&state, &id).await;
            release_auto_refresh_slot(&id);
            crate::refresh_tray_menu(app);
        }
    };

    tokio::join!(codex_fut, agy_fut);
    crate::refresh_tray_menu(app);
}
