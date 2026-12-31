use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::Utc;
use tauri::{AppHandle, Manager};

use crate::adapters::codex::app_server::reload_codex_app_server;
use crate::adapters::codex::auth_store::{
    default_codex_home, detect_codex_active_mode, write_codex_auth_at, CodexActiveMode,
    CodexCredentialBlob, CODEX_VAULT_CREDENTIAL_KIND,
};
use crate::adapters::codex::quota::fetch_codex_usage;
use crate::commands::{
    auto_refresh_stale_quotas, decorate_accounts_with_agy, ensure_fresh_codex_credential,
    execute_antigravity_account_warmup, observe_antigravity_weekly_boundaries, AppState,
    AutoRefreshScope,
};
use crate::core::atomic_config::create_config_backup;
use crate::core::warmup::{
    antigravity_window_state_key, compute_next_idle_retry, evaluate_antigravity_warmup,
    evaluate_codex_warmup, is_prev_reset_expired, order_antigravity_accounts_for_warmup,
    order_codex_accounts_for_warmup, parse_antigravity_window_token, send_codex_warmup_ping,
    AntigravityWarmupChainTracker, WarmupChainTracker, WarmupWindowRecord, FIVE_HOURS_SECS,
};
use crate::models::PlatformKind;

const BEAT_SECONDS: u64 = 5 * 60;

/// Computes duration until the next wall-clock multiple of `beat_secs` (inspired by `magpie/beat.go`).
/// Ensures multiple periodic checks align cleanly and never burst missed ticks after sleep/wake.
pub fn duration_until_next_wall_beat(now_unix_secs: u64, beat_secs: u64) -> Duration {
    let interval = beat_secs.max(1);
    let rem = now_unix_secs % interval;
    let wait = if rem == 0 { interval } else { interval - rem };
    Duration::from_secs(wait)
}

/// Starts the background wall-clock scheduler for:
/// 1) Startup stale quota sync (Codex & Antigravity)
/// 2) 5-minute wall-clock beat quota polling (active accounts every 5m, pool accounts every 15m,
///    plus immediate refresh whenever a 5h/weekly reset window passes)
/// 3) Codex warmup and optional auto-switch evaluated against freshly polled quotas.
pub fn spawn_background_scheduler(app: AppHandle) {
    // Warm refresh stale quotas shortly after startup so UI & tray show live numbers automatically
    let startup_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        auto_refresh_stale_quotas(&startup_handle, AutoRefreshScope::Startup).await;
    });

    tauri::async_runtime::spawn(async move {
        loop {
            let now_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let wait = duration_until_next_wall_beat(now_secs, BEAT_SECONDS);
            tokio::time::sleep(wait).await;

            run_scheduled_tick(&app).await;
        }
    });
}

async fn run_scheduled_tick(app: &AppHandle) {
    // 0. Refresh stale Codex & Antigravity quotas first (active every 5m, pool every 15m)
    auto_refresh_stale_quotas(app, AutoRefreshScope::BackgroundBeat).await;

    let Some(state) = app.try_state::<AppState>() else {
        return;
    };

    let (settings, codex_accounts, agy_accounts, official_models, cache_path) = {
        let Ok(guard) = state.core.lock() else {
            return;
        };
        let Ok(settings) = guard.db.get_settings() else {
            return;
        };
        let Ok(all) = guard.db.list_accounts() else {
            return;
        };
        let cached_agy = guard.active_antigravity_identity.clone();
        let official_models = guard
            .db
            .list_models()
            .unwrap_or_default()
            .into_iter()
            .filter(|m| m.source_type == "official")
            .collect::<Vec<_>>();
        let cache_path = guard.app_data_dir.join("codex-official-models.cache.json");
        drop(guard);

        let (decorated, _, _) = decorate_accounts_with_agy(all, cached_agy.as_deref());
        let codex = order_codex_accounts_for_warmup(
            decorated
                .iter()
                .filter(|a| a.platform == PlatformKind::Codex && a.enabled && a.has_oauth_credential)
                .cloned()
                .collect(),
        );
        let agy = order_antigravity_accounts_for_warmup(
            decorated
                .into_iter()
                .filter(|a| {
                    a.platform == PlatformKind::AntigravityDesktop
                        && a.enabled
                        && a.has_oauth_credential
                })
                .collect(),
        );
        (settings, codex, agy, official_models, cache_path)
    };

    if codex_accounts.is_empty() && agy_accounts.is_empty() {
        return;
    }

    // Single-leader guard: if a paired LAN peer is designated as leader, skip duplicate local warmup.
    let deferred_to_lan_leader = state
        .core
        .lock()
        .ok()
        .and_then(|g| g.db.list_paired_peers().ok())
        .map(|peers| peers.iter().any(|p| p.role == "leader"))
        .unwrap_or(false);

    // 1. Sequential Codex scheduled warmup & independent relay warmup (at most 1 account per beat)
    if !codex_accounts.is_empty()
        && (settings.codex_warmup_enabled || settings.codex_warmup_relay_enabled)
        && !deferred_to_lan_leader
    {
        let now = Utc::now();
        let mut chain = WarmupChainTracker::new();

        for acc in &codex_accounts {
            let chain_ctx = chain.context_and_advance(acc);
            let prev_state = state
                .core
                .lock()
                .ok()
                .and_then(|g| g.db.get_warmup_window_state(&acc.id, "5h").ok())
                .flatten();

            let decision =
                evaluate_codex_warmup(acc, &settings, prev_state.as_ref(), chain_ctx, now);

            if !decision.should_warmup {
                continue;
            }

            let Ok(blob) = ensure_fresh_codex_credential(&state, &acc.id, false).await else {
                continue;
            };

            let res = send_codex_warmup_ping(&blob, &official_models, Some(&cache_path)).await;
            let mut next_state = prev_state.unwrap_or_else(|| WarmupWindowRecord {
                account_id: acc.id.clone(),
                window_name: "5h".to_owned(),
                ..WarmupWindowRecord::default()
            });

            match res {
                Ok(()) => {
                    let prev_reset_at = acc.quota.as_ref().and_then(|q| q.hourly_reset_at.clone());
                    let mut fresh_rem: Option<i32> = None;
                    let mut fresh_reset_at = prev_reset_at.clone();

                    if let Ok(usage) = fetch_codex_usage(&blob).await {
                        if let Some(w5) = usage.windows.iter().find(|w| w.window_type == "5h") {
                            fresh_rem = Some(
                                (w5.remaining_ratio * 100.0).round().clamp(0.0, 100.0) as i32,
                            );
                            if w5.reset_at.is_some() {
                                fresh_reset_at = w5.reset_at.clone();
                            }
                        }
                        if let Ok(g) = state.core.lock() {
                            let _ = g.db.save_codex_quota_snapshots(
                                &acc.id,
                                usage.plan_type.as_deref(),
                                &usage.windows,
                                &usage.extra_groups,
                                &usage.collected_at,
                            );
                        }
                        crate::refresh_tray_menu(app);
                    }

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
                    if let Ok(g) = state.core.lock() {
                        let _ = g.db.save_warmup_window_state(&next_state);
                        let _ = g.db.append_log(
                            "warmup",
                            &acc.email,
                            &format!("定时预热: {}", decision.reason),
                            "ok",
                            None,
                        );
                    }
                }
                Err(err) => {
                    let err_msg = err
                        .to_string()
                        .trim_start_matches("参数无效:")
                        .trim_start_matches("未找到:")
                        .trim()
                        .to_owned();
                    next_state.pending = true;
                    let prev_expired =
                        is_prev_reset_expired(next_state.last_resets_at.as_deref(), now);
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
                    if let Ok(g) = state.core.lock() {
                        let _ = g.db.save_warmup_window_state(&next_state);
                        let _ = g.db.append_log(
                            "warmup",
                            &acc.email,
                            &format!("定时预热: {}", decision.reason),
                            "error",
                            Some(&err_msg),
                        );
                    }
                }
            }
            break;
        }
    }

    // 1b. Sequential Antigravity scheduled (5h/weekly/daily) & independent relay warmup (at most 1 per beat)
    if !agy_accounts.is_empty() {
        let now = Utc::now();
        if let Ok(g) = state.core.lock() {
            for acc in &agy_accounts {
                observe_antigravity_weekly_boundaries(&g.db, acc, now);
            }
        }
        if (settings.antigravity_warmup_enabled || settings.antigravity_warmup_relay_enabled)
            && !deferred_to_lan_leader
        {
            let mut chain = AntigravityWarmupChainTracker::new();
            for acc in &agy_accounts {
                let chain_ctx = chain.context_and_advance(acc);
                let decision = {
                    let Ok(g) = state.core.lock() else {
                        break;
                    };
                    evaluate_antigravity_warmup(acc, &settings, chain_ctx, now, |fam, is_wk| {
                        let key = antigravity_window_state_key(fam, is_wk);
                        g.db.get_warmup_window_state(&acc.id, &key).ok().flatten()
                    })
                };
                if !decision.should_warmup {
                    continue;
                }
                let targets: Vec<_> = decision
                    .windows
                    .iter()
                    .filter_map(|tok| parse_antigravity_window_token(tok))
                    .collect();
                if targets.is_empty() {
                    continue;
                }
                let _ = execute_antigravity_account_warmup(
                    &state,
                    acc,
                    &targets,
                    &decision.reason,
                    decision.daily_key.as_deref(),
                    "定时预热: ",
                    now,
                )
                .await;
                crate::refresh_tray_menu(app);
                break;
            }
        }
    }

    // 2. Optional auto-switch when active official account is exhausted
    if !codex_accounts.is_empty()
        && (settings.auto_switch_policy == "reload_appserver"
            || settings.auto_switch_policy == "next_session")
    {
        let codex_home = default_codex_home();
        if let CodexActiveMode::Official {
            canonical_identity: Some(active_cid),
            ..
        } = detect_codex_active_mode(&codex_home)
        {
            let active_exhausted = codex_accounts.iter().any(|a| {
                a.canonical_identity == active_cid
                    && a.quota
                        .as_ref()
                        .is_some_and(|q| q.hourly_remaining_percent == Some(0) || q.weekly_remaining_percent == Some(0))
            });
            if active_exhausted {
                let candidate = codex_accounts.iter().find(|a| {
                    a.canonical_identity != active_cid
                        && !a.requires_reauth
                        && a.quota.as_ref().map_or(true, |q| {
                            q.hourly_remaining_percent.unwrap_or(100) > 5
                                && q.weekly_remaining_percent.unwrap_or(100) > 5
                        })
                });
                if let Some(next_acc) = candidate {
                    let switched = {
                        let Ok(g) = state.core.lock() else {
                            return;
                        };
                        let blob_opt: Option<CodexCredentialBlob> = g
                            .db
                            .get_account_credential_meta(&next_acc.id)
                            .ok()
                            .and_then(|(_, r)| g.vault.unseal(&r?, CODEX_VAULT_CREDENTIAL_KIND).ok().flatten());
                        if let Some(blob) = blob_opt {
                            let auth_path = codex_home.join("auth.json");
                            if auth_path.is_file() {
                                if let Ok(bk) = create_config_backup(
                                    &g.app_data_dir,
                                    "codex",
                                    "default",
                                    &auth_path,
                                    &format!("自动轮换至 {}", next_acc.email),
                                ) {
                                    let _ = g.db.record_backup(&bk);
                                }
                            }
                            let ok = write_codex_auth_at(&codex_home, &blob).is_ok();
                            if ok {
                                let _ = g.db.append_log(
                                    "switch",
                                    &next_acc.email,
                                    "auto_switch_exhausted",
                                    "ok",
                                    None,
                                );
                            }
                            ok
                        } else {
                            false
                        }
                    };
                    if switched && settings.auto_switch_policy == "reload_appserver" {
                        let _ = reload_codex_app_server(settings.windows_auto_reopen_codex).await;
                    }
                    if switched {
                        crate::refresh_tray_menu(app);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::account_needs_auto_refresh;
    use crate::models::{AccountSummary, CodexQuotaSummary};
    use chrono::Duration as ChronoDuration;

    fn sample_codex_account(collected_at: Option<String>, hourly_reset_at: Option<String>) -> AccountSummary {
        AccountSummary {
            id: "acc-1".to_owned(),
            platform: PlatformKind::Codex,
            canonical_identity: "user@example.com".to_owned(),
            display_name: "user@example.com".to_owned(),
            email: "user@example.com".to_owned(),
            note: None,
            has_password: false,
            has_2fa: false,
            has_sensitive_note: false,
            has_oauth_credential: true,
            is_active: true,
            plan_type: Some("plus".to_owned()),
            token_generation: 1,
            requires_reauth: false,
            reauth_reason: None,
            enabled: true,
            last_checked_at: collected_at.clone(),
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            quota: Some(CodexQuotaSummary {
                hourly_remaining_percent: Some(80),
                hourly_reset_at,
                weekly_remaining_percent: Some(95),
                weekly_reset_at: None,
                collected_at,
            }),
            quota_groups: Vec::new(),
        }
    }

    #[test]
    fn wall_beat_should_align_to_next_5_minute_boundary() {
        assert_eq!(duration_until_next_wall_beat(60, 300), Duration::from_secs(240));
        assert_eq!(duration_until_next_wall_beat(300, 300), Duration::from_secs(300));
        assert_eq!(duration_until_next_wall_beat(299, 300), Duration::from_secs(1));
    }

    #[test]
    fn auto_refresh_should_enforce_30s_cooldown_and_catch_passed_resets() {
        let now = Utc::now();
        let fresh = sample_codex_account(Some((now - ChronoDuration::seconds(15)).to_rfc3339()), None);
        assert!(!account_needs_auto_refresh(&fresh, 60, now));

        let stale = sample_codex_account(Some((now - ChronoDuration::seconds(90)).to_rfc3339()), None);
        assert!(account_needs_auto_refresh(&stale, 60, now));
        assert!(!account_needs_auto_refresh(&stale, 300, now));

        // Even within 5m beat, if reset window just passed since last collection, refresh immediately
        let reset_passed = sample_codex_account(
            Some((now - ChronoDuration::seconds(90)).to_rfc3339()),
            Some((now - ChronoDuration::seconds(10)).to_rfc3339()),
        );
        assert!(account_needs_auto_refresh(&reset_passed, 300, now));
    }
}
