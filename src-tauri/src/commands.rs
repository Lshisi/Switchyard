use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chrono::{DateTime, Utc};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;
use uuid::Uuid;

use crate::adapters::antigravity::credential::{
    default_gemini_dir, detect_active_antigravity_email_file_only, is_antigravity_turn_busy,
    parse_antigravity_blob, read_native_credential, safe_switch_native_credential,
    AntigravityCredentialBlob, ANTIGRAVITY_VAULT_CREDENTIAL_KIND,
};
use crate::adapters::antigravity::process::{
    launch_antigravity_desktop, relaunch_antigravity_desktop_after_switch,
    stop_antigravity_desktop_for_switch,
};
use crate::adapters::antigravity::quota::fetch_antigravity_quota_via_cli;
use crate::adapters::codex::app_server::{relaunch_codex_desktop, reload_codex_app_server};
use crate::adapters::codex::auth_store::{
    default_codex_home, detect_codex_active_mode, extract_credential_blob, is_token_expiring_soon,
    read_codex_auth_at, write_codex_auth_at, CodexActiveMode, CodexCredentialBlob,
    CODEX_VAULT_CREDENTIAL_KIND,
};
use crate::adapters::codex::gateway::{
    build_provider_prefixes, GatewayProviderRoute, GatewayRuntime,
    SWITCHYARD_GATEWAY_PROVIDER_SLUG,
};
use crate::adapters::codex::instances::{
    find_running_instance_pids, hydrate_instance_runtime_state, launch_isolated_codex_desktop,
    prepare_isolated_codex_dirs, stop_isolated_codex_instance, sync_codex_workspace_snapshot,
    write_official_instance_config, write_provider_instance_config,
};
use crate::adapters::codex::oauth::{
    refresh_codex_tokens, run_pkce_oauth_login, AccountRefreshGate, PendingOAuthLogin,
};
use crate::adapters::codex::pelican::{
    create_running_pelican_record, run_pelican_on_official_with_id,
    run_pelican_on_provider_with_id, PelicanRunRecord, PelicanRunRequest,
};
use crate::adapters::codex::quota::{fetch_codex_usage, QuotaFetchError};
use crate::adapters::codex::relay::{
    apply_gateway_to_codex_home, apply_provider_to_codex_home, fetch_official_codex_models,
    fetch_provider_models, provider_toml_slug, sync_gateway_catalog_to_codex_home,
    sync_model_catalog_to_codex_home_with_cache, test_official_account_connectivity,
    test_provider_connectivity, test_raw_provider_connectivity, SWITCHYARD_MODEL_CATALOG_FILENAME,
};
use crate::core::atomic_config::{
    create_config_backup, render_codex_official_toml, restore_config_backup, write_config_atomic,
};
use crate::core::db::Database;
use crate::core::importer::{
    commit_import, preview_import, suggested_source_dir, ImportCommitResult, ImportPreview,
};
use crate::core::lan_sync::{
    apply_sync_bundle, client_exchange_sync_bundle, client_pair_with_peer,
    detect_lan_ipv4_candidates, export_sync_bundle, generate_6digit_code, handle_server_pair,
    handle_server_sync, local_device_name, normalize_peer_addr, peer_vault_key_ref,
    run_lan_server, ActivePairingWindow, LanSyncApplyReport, LanSyncRuntime, LanSyncStatus,
    DEFAULT_LAN_PORT, LAN_PEER_KEY_KIND,
};
use crate::core::probe::probe_local_environment;
use crate::core::totp::compute_current_totp;
use crate::core::updater::{
    check_github_updates, download_and_install_release_asset, UpdateCheckResult,
    UpdateInstallOutcome, CURRENT_VERSION,
};
use crate::core::usage::{compute_local_usage_summary, UsageScannerCache, UsageSummaryPayload};
use crate::core::vault::LocalVault;
use crate::core::warmup::{
    compute_next_idle_retry, evaluate_codex_warmup, send_codex_warmup_ping, WarmupDecision,
    WarmupRunOutcome, WarmupWindowRecord,
};
use crate::error::{AppError, AppResult};
use crate::models::{
    AccountNotesPayload, AccountSecretNote, AccountSummary, AppSettings, ApplyProviderResult,
    BootstrapPayload, ConfigBackupRecord, ConnectivityTestResult, CreateAccountRequest,
    CreateInstanceRequest, CreateModelRequest, CreateProviderRequest, EnvironmentProbe,
    InstanceProfileSummary, ModelCatalogEntry, OperationLogEntry, PairedPeerSummary, PlatformKind,
    ProviderSummary, SaveAccountNotesRequest, SaveProviderResult, SwitchAccountResult,
    SyncProviderModelsResult, TotpCodeResult, UpdateLanPeerPolicyRequest,
    UpdateModelPreferenceRequest, UpdateProviderRequest, VaultStatus,
};

const REFRESH_LEAD_SECONDS: i64 = 5 * 60;

pub struct CoreState {
    pub app_data_dir: PathBuf,
    pub device_id: String,
    pub db: Database,
    pub vault: LocalVault,
    pub active_antigravity_identity: Option<String>,
}

pub struct AppState {
    pub core: Mutex<CoreState>,
    pub refresh_gate: AccountRefreshGate,
    pub pending_oauth: PendingOAuthLogin,
    pub lan_runtime: LanSyncRuntime,
    pub gateway_runtime: GatewayRuntime,
    pub usage_cache: Arc<UsageScannerCache>,
}

/// Refreshes the in-memory local API-Key-only multi-provider routing table from SQLite + LocalVault.
pub fn refresh_gateway_routes(
    db: &Database,
    vault: &LocalVault,
    runtime: &GatewayRuntime,
) -> AppResult<String> {
    let token = db.get_or_create_gateway_token()?;
    let providers = db.list_providers()?;
    let all_models = db.list_models()?;
    let prefixes = build_provider_prefixes(&providers);

    let mut routes = Vec::new();
    for p in providers {
        if !p.enabled || !p.wire_api.eq_ignore_ascii_case("responses") {
            continue;
        }
        let Some(prefix) = prefixes.get(&p.id).cloned() else {
            continue;
        };
        let api_key = match db.get_provider_with_cred_ref(&p.id) {
            Ok((_, Some(cred_ref))) => vault
                .unseal::<String>(&cred_ref, "provider_api_key")
                .ok()
                .flatten(),
            _ => None,
        };
        let model_ids: Vec<String> = all_models
            .iter()
            .filter(|m| m.source_type == "provider" && m.source_id == p.id && m.available)
            .map(|m| m.model_id.clone())
            .collect();
        routes.push(GatewayProviderRoute {
            provider_id: p.id,
            prefix,
            name: p.name,
            base_url: p.base_url,
            wire_api: p.wire_api,
            api_key,
            model_ids,
        });
    }

    runtime.update_routes(token.clone(), routes);
    Ok(token)
}

fn is_codex_gateway_active(codex_home: &std::path::Path) -> bool {
    matches!(
        detect_codex_active_mode(codex_home),
        CodexActiveMode::Provider { provider_slug }
            if provider_slug == SWITCHYARD_GATEWAY_PROVIDER_SLUG
    )
}

fn lock_state<'a>(state: &'a AppState) -> AppResult<std::sync::MutexGuard<'a, CoreState>> {
    state.core.lock().map_err(|_| AppError::LockPoisoned)
}

fn decorate_accounts_with_agy(
    mut accounts: Vec<AccountSummary>,
    cached_agy_identity: Option<&str>,
) -> (Vec<AccountSummary>, String, Option<String>) {
    let codex_home = default_codex_home();
    let mode = detect_codex_active_mode(&codex_home);
    let agy_active = cached_agy_identity
        .map(ToOwned::to_owned)
        .or_else(|| detect_active_antigravity_email_file_only(&default_gemini_dir()));

    for acc in &mut accounts {
        if acc.platform == PlatformKind::AntigravityDesktop {
            acc.is_active = agy_active
                .as_deref()
                .is_some_and(|cid| cid == acc.canonical_identity);
        }
    }

    match mode {
        CodexActiveMode::Official {
            canonical_identity, ..
        } => {
            for acc in &mut accounts {
                if acc.platform == PlatformKind::Codex {
                    acc.is_active = canonical_identity
                        .as_deref()
                        .is_some_and(|cid| cid == acc.canonical_identity);
                }
            }
            (accounts, "official".to_owned(), None)
        }
        CodexActiveMode::Provider { provider_slug } => {
            (accounts, "provider".to_owned(), Some(provider_slug))
        }
        CodexActiveMode::Unconfigured => (accounts, "unconfigured".to_owned(), None),
    }
}

fn decorate_accounts(accounts: Vec<AccountSummary>) -> (Vec<AccountSummary>, String, Option<String>) {
    decorate_accounts_with_agy(accounts, None)
}

/// Ensures a Codex account's OAuth credential is fresh under a per-account async mutex.
/// For the currently active local account, prefers adopting a newer unexpired token from disk
/// before issuing a remote refresh so we don't race the live Codex client on rotating refresh tokens.
async fn ensure_fresh_codex_credential(
    state: &AppState,
    account_id: &str,
    force_refresh: bool,
) -> AppResult<CodexCredentialBlob> {
    let flight_lock = state.refresh_gate.lock_for(account_id);
    let _flight_guard = flight_lock.lock().await;

    let (summary, cred_ref, mut blob) = {
        let guard = lock_state(state)?;
        let (summary, cred_ref_opt) = guard.db.get_account_credential_meta(account_id)?;
        let cred_ref = cred_ref_opt.ok_or_else(|| {
            AppError::InvalidInput("该账号尚未绑定官方 OAuth 登录凭据，请先登录授权".to_owned())
        })?;
        let blob = guard
            .vault
            .unseal::<CodexCredentialBlob>(&cred_ref, CODEX_VAULT_CREDENTIAL_KIND)?
            .ok_or_else(|| AppError::InvalidInput("未在本地密库找到该账号的登录凭据".to_owned()))?;
        (summary, cred_ref, blob)
    };

    // Active-account read-first protection: reuse fresher token written by live client on disk.
    let codex_home = default_codex_home();
    if let Ok(Some(disk_auth)) = read_codex_auth_at(&codex_home) {
        if let Ok(disk_blob) = extract_credential_blob(&disk_auth) {
            let same_account =
                disk_blob.email.trim().to_ascii_lowercase() == summary.canonical_identity;
            let disk_is_different = disk_blob.access_token != blob.access_token;
            if same_account
                && disk_is_different
                && !is_token_expiring_soon(&disk_blob.access_token, REFRESH_LEAD_SECONDS)
            {
                let guard = lock_state(state)?;
                if guard
                    .db
                    .bump_token_generation_if_current(
                        account_id,
                        summary.token_generation,
                        disk_blob.plan_type.as_deref(),
                    )?
                {
                    guard
                        .vault
                        .seal(&cred_ref, CODEX_VAULT_CREDENTIAL_KIND, &disk_blob)?;
                }
                blob = disk_blob;
                if !force_refresh {
                    return Ok(blob);
                }
            }
        }
    }

    if !force_refresh && !is_token_expiring_soon(&blob.access_token, REFRESH_LEAD_SECONDS) {
        return Ok(blob);
    }

    match refresh_codex_tokens(&blob).await {
        Ok(refreshed) => {
            let guard = lock_state(state)?;
            let updated = guard.db.bump_token_generation_if_current(
                account_id,
                summary.token_generation,
                refreshed.plan_type.as_deref(),
            )?;
            if updated {
                guard
                    .vault
                    .seal(&cred_ref, CODEX_VAULT_CREDENTIAL_KIND, &refreshed)?;
                // If this account is currently active in `~/.codex/auth.json`, sync back so client stays valid.
                if let CodexActiveMode::Official {
                    canonical_identity: Some(active_cid),
                    ..
                } = detect_codex_active_mode(&codex_home)
                {
                    if active_cid == summary.canonical_identity {
                        let _ = write_codex_auth_at(&codex_home, &refreshed);
                    }
                }
            }
            Ok(refreshed)
        }
        Err(err) => {
            if err.requires_reauth {
                let guard = lock_state(state)?;
                let _ = guard.db.mark_account_reauth_if_current(
                    account_id,
                    summary.token_generation,
                    &err.message,
                );
            }
            Err(AppError::InvalidInput(err.message))
        }
    }
}

async fn refresh_single_codex_quota(
    state: &AppState,
    account_id: &str,
) -> AppResult<()> {
    let blob = ensure_fresh_codex_credential(state, account_id, false).await?;
    let usage_result = match fetch_codex_usage(&blob).await {
        Ok(usage) => Ok(usage),
        Err(QuotaFetchError::Unauthorized) => {
            let refreshed = ensure_fresh_codex_credential(state, account_id, true).await?;
            fetch_codex_usage(&refreshed).await
        }
        Err(other) => Err(other),
    };

    match usage_result {
        Ok(usage) => {
            let guard = lock_state(state)?;
            guard.db.save_codex_quota_snapshots(
                account_id,
                usage.plan_type.as_deref(),
                &usage.windows,
                &usage.extra_groups,
                &usage.collected_at,
            )?;
            Ok(())
        }
        Err(err) => Err(AppError::InvalidInput(err.to_string())),
    }
}

/// Magpie-aligned hard minimum cooldown between passive/automatic quota fetches per account.
const AUTO_REFRESH_MIN_COOLDOWN_SECS: i64 = 30;
/// Active Codex & Antigravity accounts auto-refresh on every 5-minute wall-clock beat.
const AUTO_REFRESH_ACTIVE_BEAT_SECS: i64 = 4 * 60 + 30;
/// Non-active enabled pool accounts follow Magpie's 15-minute background cadence.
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
/// following Magpie's anti-spam cooldown (30s) + reset-boundary catchup + staleness interval.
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

async fn refresh_single_antigravity_quota_inner(state: &AppState, account_id: &str) -> bool {
    let meta = {
        let Ok(guard) = state.core.lock() else {
            return false;
        };
        let Ok((_, Some(cred_ref))) = guard.db.get_account_credential_meta(account_id) else {
            return false;
        };
        let Ok(Some(blob)) = guard
            .vault
            .unseal::<AntigravityCredentialBlob>(&cred_ref, ANTIGRAVITY_VAULT_CREDENTIAL_KIND)
        else {
            return false;
        };
        (cred_ref, blob, guard.app_data_dir.clone())
    };
    let (cred_ref, mut blob, app_data_dir) = meta;
    let Ok(outcome) = fetch_antigravity_quota_via_cli(&app_data_dir, &mut blob).await else {
        return false;
    };
    if let Ok(guard) = state.core.lock() {
        if outcome.token_refreshed {
            let _ = guard
                .vault
                .seal(&cred_ref, ANTIGRAVITY_VAULT_CREDENTIAL_KIND, &blob);
        }
        if let Some(ref tier) = outcome.subscription_tier {
            let _ = guard.db.upsert_oauth_account(
                PlatformKind::AntigravityDesktop,
                &blob.email,
                Some(tier.as_str()),
            );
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
/// single-flight deduplication and Magpie's 30-second per-account cooldown.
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

fn decorate_providers(mut providers: Vec<ProviderSummary>, active_provider_slug: Option<&str>) -> Vec<ProviderSummary> {
    for p in &mut providers {
        p.is_active = active_provider_slug
            .is_some_and(|slug| slug == provider_toml_slug(&p.id));
    }
    providers
}

#[tauri::command]
pub fn bootstrap_app(state: State<'_, AppState>) -> AppResult<BootstrapPayload> {
    let guard = lock_state(&state)?;
    let probe = probe_local_environment();
    let vault = guard.vault.status();
    let settings = guard.db.get_settings()?;
    let raw_accounts = guard.db.list_accounts()?;
    let (accounts, codex_active_mode, codex_active_provider) =
        decorate_accounts_with_agy(raw_accounts, guard.active_antigravity_identity.as_deref());
    let providers = decorate_providers(
        guard.db.list_providers()?,
        codex_active_provider.as_deref(),
    );
    let models = guard.db.list_models()?;
    let instances = hydrate_instance_runtime_state(guard.db.list_instances()?);
    let paired_peers = guard.db.list_paired_peers()?;
    let device_id = guard.device_id.clone();
    let backups = guard.db.list_backups(50)?;
    let logs = guard.db.list_logs(100)?;
    drop(guard);

    let lan_sync = build_lan_sync_status(&state.lan_runtime, &device_id);

    Ok(BootstrapPayload {
        probe,
        vault,
        settings,
        codex_active_mode,
        codex_active_provider,
        accounts,
        providers,
        models,
        instances,
        paired_peers,
        lan_sync,
        backups,
        logs,
    })
}

#[tauri::command]
pub fn probe_environment() -> EnvironmentProbe {
    probe_local_environment()
}

#[tauri::command]
pub fn get_vault_status(state: State<'_, AppState>) -> AppResult<VaultStatus> {
    let guard = lock_state(&state)?;
    Ok(guard.vault.status())
}

#[tauri::command]
pub fn list_accounts(state: State<'_, AppState>) -> AppResult<Vec<AccountSummary>> {
    let guard = lock_state(&state)?;
    let (accounts, _, _) = decorate_accounts(guard.db.list_accounts()?);
    Ok(accounts)
}

#[tauri::command]
pub fn create_account(
    state: State<'_, AppState>,
    req: CreateAccountRequest,
) -> AppResult<AccountSummary> {
    let guard = lock_state(&state)?;
    let account = guard.db.create_account(&req)?;
    let _ = guard.db.append_log(
        "account",
        &format!("{} ({})", account.email, account.platform.as_str()),
        "manual_create",
        "ok",
        None,
    );
    Ok(account)
}

#[tauri::command]
pub fn set_account_enabled(
    app: AppHandle,
    state: State<'_, AppState>,
    account_id: String,
    enabled: bool,
) -> AppResult<Vec<AccountSummary>> {
    let accounts = {
        let guard = lock_state(&state)?;
        guard.db.set_account_enabled(&account_id, enabled)?;
        let _ = guard.db.append_log(
            "account",
            &account_id,
            if enabled { "enable_account" } else { "disable_account" },
            "ok",
            None,
        );
        let (accounts, _, _) = decorate_accounts_with_agy(
            guard.db.list_accounts()?,
            guard.active_antigravity_identity.as_deref(),
        );
        accounts
    };
    crate::refresh_tray_menu(&app);
    Ok(accounts)
}

#[tauri::command]
pub async fn set_provider_enabled(
    app: AppHandle,
    state: State<'_, AppState>,
    provider_id: String,
    enabled: bool,
) -> AppResult<Vec<ProviderSummary>> {
    let (providers, synced_gateway, allow_win_reopen) = {
        let guard = lock_state(&state)?;
        guard.db.set_provider_enabled(&provider_id, enabled)?;
        let _ = guard.db.append_log(
            "provider",
            &provider_id,
            if enabled { "enable_provider" } else { "disable_provider" },
            "ok",
            None,
        );
        let _ = refresh_gateway_routes(&guard.db, &guard.vault, &state.gateway_runtime);
        let codex_home = default_codex_home();
        let all_providers = guard.db.list_providers()?;
        let synced = if is_codex_gateway_active(&codex_home) {
            let all_models = guard.db.list_models()?;
            let cache_file = guard.app_data_dir.join("codex-official-models.cache.json");
            sync_gateway_catalog_to_codex_home(
                &codex_home,
                &all_providers,
                &all_models,
                Some(&cache_file),
            )
            .unwrap_or(false)
        } else {
            false
        };
        let (_, _, active_slug) = decorate_accounts(Vec::new());
        let decorated = decorate_providers(all_providers, active_slug.as_deref());
        let win_reopen = guard
            .db
            .get_settings()
            .map(|s| s.windows_auto_reopen_codex)
            .unwrap_or(false);
        (decorated, synced, win_reopen)
    };
    if synced_gateway {
        let _ = reload_codex_app_server(allow_win_reopen).await;
    }
    crate::refresh_tray_menu(&app);
    Ok(providers)
}

#[tauri::command]
pub fn delete_account(
    app: AppHandle,
    state: State<'_, AppState>,
    account_id: String,
) -> AppResult<()> {
    {
        let guard = lock_state(&state)?;
        let (cred_ref, secret_note_ref) = guard.db.delete_account(&account_id)?;
        if let Some(r) = cred_ref {
            let _ = guard.vault.delete(&r);
        }
        if let Some(r) = secret_note_ref {
            let _ = guard.vault.delete(&r);
        }
        let _ = guard
            .db
            .append_log("account", &account_id, "manual_delete", "ok", None);
    }
    crate::refresh_tray_menu(&app);
    Ok(())
}

/// Discovers the currently signed-in local Codex official account from `~/.codex/auth.json`
/// (or macOS Codex Keychain), seals credentials into LocalVault, and fetches initial real quota.
#[tauri::command]
pub async fn discover_local_codex_account(
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<Vec<AccountSummary>> {
    let codex_home = default_codex_home();
    let auth = read_codex_auth_at(&codex_home)?.ok_or_else(|| {
        AppError::NotFound("未在本机检测到已登录的 Codex 账号（~/.codex/auth.json）".to_owned())
    })?;
    let blob = extract_credential_blob(&auth)?;

    let account_id = {
        let guard = lock_state(&state)?;
        let (summary, cred_ref) = guard.db.upsert_oauth_account(
            PlatformKind::Codex,
            &blob.email,
            blob.plan_type.as_deref(),
        )?;
        guard
            .vault
            .seal(&cred_ref, CODEX_VAULT_CREDENTIAL_KIND, &blob)?;
        let _ = guard.db.append_log(
            "account",
            &summary.email,
            "discover_local_codex",
            "ok",
            None,
        );
        summary.id
    };

    // Best-effort real quota fetch; import still succeeds if upstream quota is momentarily unreachable.
    let _ = refresh_single_codex_quota(&state, &account_id).await;

    let accounts = {
        let guard = lock_state(&state)?;
        let (accounts, _, _) = decorate_accounts(guard.db.list_accounts()?);
        accounts
    };
    crate::refresh_tray_menu(&app);
    Ok(accounts)
}

/// Runs the official OpenAI Codex PKCE browser OAuth flow, saves the encrypted credential into
/// Switchyard's vault, and reads real 5h/weekly quota without altering `~/.codex/auth.json`.
#[tauri::command]
pub async fn start_codex_oauth_login(
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<Vec<AccountSummary>> {
    let cancel_rx = state.pending_oauth.register();
    let result = run_pkce_oauth_login(cancel_rx, |auth_url| {
        app.opener()
            .open_url(auth_url, None::<&str>)
            .map_err(|e| AppError::InvalidInput(format!("打开系统浏览器失败: {e}")))
    })
    .await;
    state.pending_oauth.clear();

    let blob = result?;
    let account_id = {
        let guard = lock_state(&state)?;
        let (summary, cred_ref) = guard.db.upsert_oauth_account(
            PlatformKind::Codex,
            &blob.email,
            blob.plan_type.as_deref(),
        )?;
        guard
            .vault
            .seal(&cred_ref, CODEX_VAULT_CREDENTIAL_KIND, &blob)?;
        let _ = guard.db.append_log(
            "account",
            &summary.email,
            "codex_oauth_login",
            "ok",
            None,
        );
        summary.id
    };

    let _ = refresh_single_codex_quota(&state, &account_id).await;

    let accounts = {
        let guard = lock_state(&state)?;
        let (accounts, _, _) = decorate_accounts(guard.db.list_accounts()?);
        accounts
    };
    crate::refresh_tray_menu(&app);
    Ok(accounts)
}

#[tauri::command]
pub fn cancel_codex_oauth_login(state: State<'_, AppState>) {
    state.pending_oauth.cancel();
}

/// Refreshes real 5h & weekly quota for one Codex OAuth account or all enabled Codex OAuth accounts.
#[tauri::command]
pub async fn refresh_codex_quota(
    app: AppHandle,
    state: State<'_, AppState>,
    account_id: Option<String>,
) -> AppResult<Vec<AccountSummary>> {
    let targets: Vec<String> = if let Some(id) = account_id {
        vec![id]
    } else {
        let guard = lock_state(&state)?;
        guard
            .db
            .list_accounts()?
            .into_iter()
            .filter(|a| a.platform == PlatformKind::Codex && a.enabled && a.has_oauth_credential)
            .map(|a| a.id)
            .collect()
    };

    let mut first_error: Option<AppError> = None;
    for id in &targets {
        if let Err(err) = refresh_single_codex_quota(&state, id).await {
            if targets.len() == 1 {
                first_error = Some(err);
            }
        }
    }

    if let Some(err) = first_error {
        return Err(err);
    }

    let accounts = {
        let guard = lock_state(&state)?;
        let (accounts, _, _) = decorate_accounts(guard.db.list_accounts()?);
        accounts
    };
    crate::refresh_tray_menu(&app);
    Ok(accounts)
}

/// Switches the default Codex instance (`~/.codex`) to the chosen official account:
/// refreshes token if needed, backs up existing files, writes `auth.json` atomically,
/// cleans relay provider overrides from `config.toml` via lossless `toml_edit`,
/// and seamlessly reloads `codex app-server`.
#[tauri::command]
pub async fn switch_codex_official_account(
    app: AppHandle,
    state: State<'_, AppState>,
    account_id: String,
) -> AppResult<SwitchAccountResult> {
    let blob = ensure_fresh_codex_credential(&state, &account_id, false).await?;
    let codex_home = default_codex_home();

    let allow_win_reopen = {
        let guard = lock_state(&state)?;
        let config_path = codex_home.join("config.toml");
        let had_switchyard_catalog = config_path
            .is_file()
            .then(|| fs::read_to_string(&config_path).ok())
            .flatten()
            .is_some_and(|s| s.contains(SWITCHYARD_MODEL_CATALOG_FILENAME));
        if config_path.is_file() {
            let existing_toml = fs::read_to_string(&config_path)?;
            let cleaned_toml = render_codex_official_toml(&existing_toml)?;
            if cleaned_toml != existing_toml {
                let backup = create_config_backup(
                    &guard.app_data_dir,
                    "codex",
                    "default",
                    &config_path,
                    &format!("切回官方直连 ({})", blob.email),
                )?;
                guard.db.record_backup(&backup)?;
                write_config_atomic(&config_path, cleaned_toml.as_bytes())?;
            }
        }

        let auth_path = codex_home.join("auth.json");
        if auth_path.is_file() {
            let backup = create_config_backup(
                &guard.app_data_dir,
                "codex",
                "default",
                &auth_path,
                &format!("切换官方账号至 {}", blob.email),
            )?;
            guard.db.record_backup(&backup)?;
        }

        write_codex_auth_at(&codex_home, &blob)?;
        if had_switchyard_catalog {
            let models = guard.db.list_models().unwrap_or_default();
            let cache_file = guard.app_data_dir.join("codex-official-models.cache.json");
            let _ = sync_model_catalog_to_codex_home_with_cache(
                &codex_home,
                &models,
                None,
                false,
                Some(&cache_file),
            );
        }
        guard.db.get_settings()?.windows_auto_reopen_codex
    };

    let reload = reload_codex_app_server(allow_win_reopen).await;

    let (accounts, backups) = {
        let guard = lock_state(&state)?;
        let _ = guard.db.append_log(
            "switch",
            &blob.email,
            "switch_codex_official",
            &reload.status,
            None,
        );
        let (accounts, _, _) = decorate_accounts(guard.db.list_accounts()?);
        let backups = guard.db.list_backups(50)?;
        (accounts, backups)
    };
    crate::refresh_tray_menu(&app);

    Ok(SwitchAccountResult {
        accounts,
        reload,
        backups,
    })
}

#[tauri::command]
pub fn restart_codex_desktop(state: State<'_, AppState>) -> AppResult<()> {
    relaunch_codex_desktop()?;
    if let Ok(guard) = lock_state(&state) {
        let _ = guard.db.append_log(
            "restart",
            "Codex Desktop",
            "user_confirmed_relaunch",
            "ok",
            None,
        );
    }
    Ok(())
}

/// Discovers the currently signed-in Antigravity Desktop official account from OS keyring
/// or fallback file, stores its encrypted credential in LocalVault, and fetches grouped quotas.
#[tauri::command]
pub async fn discover_local_antigravity_account(
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<Vec<AccountSummary>> {
    let gemini_dir = default_gemini_dir();
    let (route, raw_secret) = read_native_credential(&gemini_dir)?.ok_or_else(|| {
        AppError::NotFound(
            "未在本机检测到已登录的 Antigravity 桌面端账号，请先在 Antigravity 桌面端完成官方登录".to_owned(),
        )
    })?;
    let mut blob = parse_antigravity_blob(&raw_secret, route.unified)?;
    let canonical = blob.email.trim().to_ascii_lowercase();

    let (account_id, cred_ref, app_data_dir) = {
        let mut guard = lock_state(&state)?;
        let (summary, cred_ref) = guard.db.upsert_oauth_account(
            PlatformKind::AntigravityDesktop,
            &blob.email,
            None,
        )?;
        guard
            .vault
            .seal(&cred_ref, ANTIGRAVITY_VAULT_CREDENTIAL_KIND, &blob)?;
        guard.active_antigravity_identity = Some(canonical);
        let _ = guard.db.append_log(
            "account",
            &summary.email,
            "discover_local_antigravity",
            "ok",
            None,
        );
        (summary.id, cred_ref, guard.app_data_dir.clone())
    };

    if let Ok(outcome) = fetch_antigravity_quota_via_cli(&app_data_dir, &mut blob).await {
        if let Ok(guard) = lock_state(&state) {
            if outcome.token_refreshed {
                let _ = guard
                    .vault
                    .seal(&cred_ref, ANTIGRAVITY_VAULT_CREDENTIAL_KIND, &blob);
            }
            if let Some(ref tier) = outcome.subscription_tier {
                let _ = guard.db.upsert_oauth_account(
                    PlatformKind::AntigravityDesktop,
                    &blob.email,
                    Some(tier.as_str()),
                );
            }
            let _ = guard
                .db
                .save_grouped_quota_snapshots(&account_id, &outcome.groups);
        }
    }

    let accounts = {
        let guard = lock_state(&state)?;
        let (accounts, _, _) = decorate_accounts_with_agy(
            guard.db.list_accounts()?,
            guard.active_antigravity_identity.as_deref(),
        );
        accounts
    };
    crate::refresh_tray_menu(&app);
    Ok(accounts)
}

#[tauri::command]
pub async fn refresh_antigravity_quota(
    app: AppHandle,
    state: State<'_, AppState>,
    account_id: String,
) -> AppResult<Vec<AccountSummary>> {
    let (cred_ref, mut blob, app_data_dir) = {
        let guard = lock_state(&state)?;
        let (_, cred_ref) = guard.db.get_account_credential_meta(&account_id)?;
        let cred_ref = cred_ref.ok_or_else(|| {
            AppError::InvalidInput("该账号尚未绑定 Antigravity 官方凭据，请先导入本机登录".to_owned())
        })?;
        let blob = guard
            .vault
            .unseal::<AntigravityCredentialBlob>(&cred_ref, ANTIGRAVITY_VAULT_CREDENTIAL_KIND)?
            .ok_or_else(|| AppError::InvalidInput("密库中未找到 Antigravity 凭据".to_owned()))?;
        (cred_ref, blob, guard.app_data_dir.clone())
    };

    let outcome = fetch_antigravity_quota_via_cli(&app_data_dir, &mut blob).await?;

    let accounts = {
        let guard = lock_state(&state)?;
        if outcome.token_refreshed {
            guard
                .vault
                .seal(&cred_ref, ANTIGRAVITY_VAULT_CREDENTIAL_KIND, &blob)?;
        }
        if let Some(ref tier) = outcome.subscription_tier {
            let _ = guard.db.upsert_oauth_account(
                PlatformKind::AntigravityDesktop,
                &blob.email,
                Some(tier.as_str()),
            );
        }
        guard
            .db
            .save_grouped_quota_snapshots(&account_id, &outcome.groups)?;
        let (accounts, _, _) = decorate_accounts_with_agy(
            guard.db.list_accounts()?,
            guard.active_antigravity_identity.as_deref(),
        );
        accounts
    };
    crate::refresh_tray_menu(&app);
    Ok(accounts)
}

#[tauri::command]
pub async fn switch_antigravity_account(
    app: AppHandle,
    state: State<'_, AppState>,
    account_id: String,
    force_if_busy: Option<bool>,
) -> AppResult<SwitchAccountResult> {
    let gemini_dir = default_gemini_dir();
    if !force_if_busy.unwrap_or(false) && is_antigravity_turn_busy(&gemini_dir) {
        return Err(AppError::InvalidInput(
            "检测到 Antigravity 桌面端正在进行活跃对话，请等待当前回复结束后再切号".to_owned(),
        ));
    }

    // 1. Validate & unseal target credential BEFORE stopping the desktop app
    let (blob, app_data_dir) = {
        let guard = lock_state(&state)?;
        let (_, cred_ref) = guard.db.get_account_credential_meta(&account_id)?;
        let cred_ref = cred_ref.ok_or_else(|| {
            AppError::InvalidInput("该账号尚未导入 Antigravity 登录凭据，请先在桌面端登录后导入".to_owned())
        })?;
        let blob = guard
            .vault
            .unseal::<AntigravityCredentialBlob>(&cred_ref, ANTIGRAVITY_VAULT_CREDENTIAL_KIND)?
            .ok_or_else(|| AppError::InvalidInput("密库中未找到 Antigravity 凭据".to_owned()))?;
        (blob, guard.app_data_dir.clone())
    };

    // 2. Gracefully stop Antigravity Desktop first so its language_server cannot overwrite
    //    the newly swapped credential during shutdown.
    let stopped = stop_antigravity_desktop_for_switch().await;

    // 3. Swap native credential atomically and verify read-back
    let switch_res = safe_switch_native_credential(&app_data_dir, &gemini_dir, &blob);
    let backup = match switch_res {
        Ok(bk) => bk,
        Err(err) => {
            // If we stopped the running app but credential swap failed, relaunch it so user isn't left closed
            if stopped.was_running {
                let _ = relaunch_antigravity_desktop_after_switch(&stopped);
            }
            return Err(err);
        }
    };

    // 4. Automatically launch / relaunch Antigravity Desktop with the new account
    let reload = relaunch_antigravity_desktop_after_switch(&stopped);

    let (accounts, backups) = {
        let mut guard = lock_state(&state)?;
        if let Some(rec) = backup {
            guard.db.record_backup(&rec)?;
        }
        guard.active_antigravity_identity = Some(blob.email.trim().to_ascii_lowercase());

        let _ = guard.db.append_log(
            "switch",
            &blob.email,
            "switch_antigravity_desktop",
            &reload.status,
            None,
        );

        let (accounts, _, _) = decorate_accounts_with_agy(
            guard.db.list_accounts()?,
            guard.active_antigravity_identity.as_deref(),
        );
        let backups = guard.db.list_backups(50)?;
        (accounts, backups)
    };
    crate::refresh_tray_menu(&app);

    Ok(SwitchAccountResult {
        accounts,
        reload,
        backups,
    })
}

#[tauri::command]
pub fn open_antigravity_desktop(state: State<'_, AppState>) -> AppResult<()> {
    launch_antigravity_desktop()?;
    if let Ok(guard) = lock_state(&state) {
        let _ = guard.db.append_log(
            "launch",
            "Antigravity Desktop",
            "launch_antigravity_desktop",
            "ok",
            None,
        );
    }
    Ok(())
}

#[tauri::command]
pub fn get_account_notes(
    state: State<'_, AppState>,
    account_id: String,
) -> AppResult<AccountNotesPayload> {
    let guard = lock_state(&state)?;
    let (note, secret_ref) = guard.db.get_account_note_meta(&account_id)?;
    let secret_note = guard
        .vault
        .unseal::<AccountSecretNote>(&secret_ref, "account_secret_note")?
        .unwrap_or_default();
    Ok(AccountNotesPayload {
        account_id,
        note,
        secret_note,
    })
}

#[tauri::command]
pub fn save_account_notes(
    state: State<'_, AppState>,
    req: SaveAccountNotesRequest,
) -> AppResult<AccountSummary> {
    let guard = lock_state(&state)?;
    let (_, secret_ref) = guard.db.get_account_note_meta(&req.account_id)?;

    let mut clean_secret = req.secret_note.normalized();
    let has_password = clean_secret.has_password();
    let has_2fa = clean_secret.has_2fa();
    let has_sensitive = clean_secret.has_any_sensitive();

    if has_sensitive {
        clean_secret.updated_at = Some(Utc::now().to_rfc3339());
        guard
            .vault
            .seal(&secret_ref, "account_secret_note", &clean_secret)?;
    } else {
        guard.vault.delete(&secret_ref)?;
    }

    let clean_note = req
        .note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    guard.db.update_account_note_summary(
        &req.account_id,
        clean_note,
        &secret_ref,
        has_password,
        has_2fa,
        has_sensitive,
    )?;

    let _ = guard.db.append_log(
        "vault",
        &req.account_id,
        "save_account_secret_note",
        "ok",
        None,
    );

    let (accounts, _, _) = decorate_accounts(guard.db.list_accounts()?);
    accounts
        .into_iter()
        .find(|a| a.id == req.account_id)
        .ok_or_else(|| AppError::NotFound(format!("账号 {}", req.account_id)))
}

#[tauri::command]
pub fn compute_totp(raw_input: String) -> AppResult<TotpCodeResult> {
    compute_current_totp(&raw_input)
}

#[tauri::command]
pub fn list_providers(state: State<'_, AppState>) -> AppResult<Vec<ProviderSummary>> {
    let guard = lock_state(&state)?;
    let (_, _, active_slug) = decorate_accounts(Vec::new());
    Ok(decorate_providers(
        guard.db.list_providers()?,
        active_slug.as_deref(),
    ))
}

#[tauri::command]
pub async fn apply_codex_relay_mode(
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<ApplyProviderResult> {
    let codex_home = default_codex_home();
    let port = state.gateway_runtime.ensure_started().await?;

    let (enabled_count, allow_win_reopen) = {
        let guard = lock_state(&state)?;
        let token = refresh_gateway_routes(&guard.db, &guard.vault, &state.gateway_runtime)?;
        let providers = guard.db.list_providers()?;
        let enabled_cnt = providers
            .iter()
            .filter(|p| p.enabled && p.wire_api.eq_ignore_ascii_case("responses"))
            .count();
        if enabled_cnt == 0 {
            return Err(AppError::InvalidInput(
                "请先勾选启用至少一个支持 Responses API 的中转站".to_owned(),
            ));
        }
        let all_models = guard.db.list_models()?;
        let config_path = codex_home.join("config.toml");
        if config_path.is_file() {
            let backup = create_config_backup(
                &guard.app_data_dir,
                "codex",
                "default",
                &config_path,
                "切换为中转模式",
            )?;
            guard.db.record_backup(&backup)?;
        }
        let cache_file = guard.app_data_dir.join("codex-official-models.cache.json");
        apply_gateway_to_codex_home(
            &codex_home,
            port,
            &token,
            &providers,
            &all_models,
            Some(&cache_file),
        )?;
        (
            enabled_cnt,
            guard.db.get_settings()?.windows_auto_reopen_codex,
        )
    };

    let reload = reload_codex_app_server(allow_win_reopen).await;

    let (accounts, providers, active_slug, backups) = {
        let guard = lock_state(&state)?;
        let _ = guard.db.append_log(
            "provider_apply",
            &format!("Switchyard ({enabled_count} 个已启用 · 127.0.0.1:{port})"),
            "apply_codex_relay_mode",
            &reload.status,
            None,
        );
        let (accounts, _, active_slug) = decorate_accounts(guard.db.list_accounts()?);
        let providers = decorate_providers(guard.db.list_providers()?, active_slug.as_deref());
        let backups = guard.db.list_backups(50)?;
        (accounts, providers, active_slug, backups)
    };
    crate::refresh_tray_menu(&app);

    Ok(ApplyProviderResult {
        accounts,
        providers,
        codex_active_provider: active_slug,
        reload,
        backups,
    })
}

#[tauri::command]
pub async fn apply_codex_provider(
    app: AppHandle,
    state: State<'_, AppState>,
    provider_id: String,
    model_id: Option<String>,
) -> AppResult<ApplyProviderResult> {
    let codex_home = default_codex_home();

    let (provider_name, allow_win_reopen) = {
        let guard = lock_state(&state)?;
        let (provider, cred_ref) = guard.db.get_provider_with_cred_ref(&provider_id)?;
        let api_key = match cred_ref {
            Some(ref r) => guard.vault.unseal::<String>(r, "provider_api_key")?,
            None => None,
        };
        let provider_models: Vec<ModelCatalogEntry> = guard
            .db
            .list_models()?
            .into_iter()
            .filter(|m| m.source_type == "provider" && m.source_id == provider_id)
            .collect();

        let config_path = codex_home.join("config.toml");
        if config_path.is_file() {
            let backup = create_config_backup(
                &guard.app_data_dir,
                "codex",
                "default",
                &config_path,
                &format!("切换中转站 ({})", provider.name),
            )?;
            guard.db.record_backup(&backup)?;
        }

        apply_provider_to_codex_home(
            &codex_home,
            &provider,
            api_key.as_deref(),
            &provider_models,
            model_id.as_deref(),
        )?;
        (
            provider.name,
            guard.db.get_settings()?.windows_auto_reopen_codex,
        )
    };

    let reload = reload_codex_app_server(allow_win_reopen).await;

    let (accounts, providers, active_slug, backups) = {
        let guard = lock_state(&state)?;
        let _ = guard.db.append_log(
            "provider_apply",
            &provider_name,
            "apply_codex_provider",
            &reload.status,
            None,
        );
        let (accounts, _, active_slug) = decorate_accounts(guard.db.list_accounts()?);
        let providers = decorate_providers(guard.db.list_providers()?, active_slug.as_deref());
        let backups = guard.db.list_backups(50)?;
        (accounts, providers, active_slug, backups)
    };
    crate::refresh_tray_menu(&app);

    Ok(ApplyProviderResult {
        accounts,
        providers,
        codex_active_provider: active_slug,
        reload,
        backups,
    })
}

#[tauri::command]
pub async fn sync_official_codex_models(
    state: State<'_, AppState>,
) -> AppResult<SyncProviderModelsResult> {
    let target_account_id = {
        let guard = lock_state(&state)?;
        let (accounts, _, _) = decorate_accounts(guard.db.list_accounts()?);
        accounts
            .iter()
            .find(|a| {
                a.platform == PlatformKind::Codex
                    && a.enabled
                    && a.has_oauth_credential
                    && a.is_active
            })
            .or_else(|| {
                accounts.iter().find(|a| {
                    a.platform == PlatformKind::Codex
                        && a.enabled
                        && a.has_oauth_credential
                        && !a.requires_reauth
                })
            })
            .map(|a| a.id.clone())
            .ok_or_else(|| {
                AppError::InvalidInput("请先登录或导入至少一个 Codex 官方账号后再拉取官方模型".to_owned())
            })?
    };

    let blob = ensure_fresh_codex_credential(&state, &target_account_id, false).await?;
    let cli_ver = probe_local_environment().codex_cli_version;
    let (fetched, raw_bytes) = fetch_official_codex_models(&blob, cli_ver.as_deref()).await?;
    let total_fetched = fetched.len();

    let guard = lock_state(&state)?;
    let cache_path = guard.app_data_dir.join("codex-official-models.cache.json");
    let _ = write_config_atomic(&cache_path, &raw_bytes);
    let added_count = guard.db.upsert_official_codex_models(&fetched)?;
    let _ = guard.db.append_log(
        "models",
        "Codex 官方",
        "sync_official_codex_models",
        "ok",
        None,
    );
    let models = guard.db.list_models()?;
    Ok(SyncProviderModelsResult {
        added_count,
        total_fetched,
        models,
    })
}

#[tauri::command]
pub async fn sync_provider_models(
    state: State<'_, AppState>,
    provider_id: String,
) -> AppResult<SyncProviderModelsResult> {
    let (base_url, api_key, provider_name) = {
        let guard = lock_state(&state)?;
        let (provider, cred_ref) = guard.db.get_provider_with_cred_ref(&provider_id)?;
        let api_key = match cred_ref {
            Some(ref r) => guard.vault.unseal::<String>(r, "provider_api_key")?,
            None => None,
        };
        (provider.base_url, api_key, provider.name)
    };

    let fetched = fetch_provider_models(&base_url, api_key.as_deref()).await?;
    let total_fetched = fetched.len();

    let guard = lock_state(&state)?;
    let added_count = guard.db.upsert_provider_models(&provider_id, &fetched)?;
    let _ = guard.db.append_log(
        "provider",
        &provider_name,
        "sync_provider_models",
        "ok",
        None,
    );
    let models = guard.db.list_models()?;

    Ok(SyncProviderModelsResult {
        added_count,
        total_fetched,
        models,
    })
}

#[tauri::command]
pub async fn probe_provider_connectivity(
    state: State<'_, AppState>,
    name: String,
    base_url: String,
    api_key: Option<String>,
    provider_id: Option<String>,
) -> AppResult<ConnectivityTestResult> {
    let explicit_key = api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let effective_key = if explicit_key.is_some() {
        explicit_key
    } else if let Some(ref pid) = provider_id {
        let guard = lock_state(&state)?;
        let (_, cred_ref) = guard.db.get_provider_with_cred_ref(pid)?;
        match cred_ref {
            Some(ref r) => guard.vault.unseal::<String>(r, "provider_api_key")?,
            None => None,
        }
    } else {
        None
    };

    Ok(test_raw_provider_connectivity(&name, &base_url, effective_key.as_deref()).await)
}

#[tauri::command]
pub async fn test_codex_provider(
    state: State<'_, AppState>,
    provider_id: String,
) -> AppResult<ConnectivityTestResult> {
    let (provider, api_key) = {
        let guard = lock_state(&state)?;
        let (provider, cred_ref) = guard.db.get_provider_with_cred_ref(&provider_id)?;
        let api_key = match cred_ref {
            Some(ref r) => guard.vault.unseal::<String>(r, "provider_api_key")?,
            None => None,
        };
        (provider, api_key)
    };

    Ok(test_provider_connectivity(&provider, api_key.as_deref()).await)
}

#[tauri::command]
pub async fn test_codex_official_account(
    state: State<'_, AppState>,
    account_id: String,
) -> AppResult<ConnectivityTestResult> {
    let blob = ensure_fresh_codex_credential(&state, &account_id, false).await?;
    let email = blob.email.clone();
    Ok(test_official_account_connectivity(&email, &blob).await)
}

#[tauri::command]
pub fn list_instances(state: State<'_, AppState>) -> AppResult<Vec<InstanceProfileSummary>> {
    let guard = lock_state(&state)?;
    Ok(hydrate_instance_runtime_state(guard.db.list_instances()?))
}

#[tauri::command]
pub async fn create_codex_instance(
    state: State<'_, AppState>,
    req: CreateInstanceRequest,
) -> AppResult<Vec<InstanceProfileSummary>> {
    let created = {
        let guard = lock_state(&state)?;
        let inst = guard.db.create_instance(&guard.app_data_dir, &req)?;
        let _ = guard.db.append_log(
            "instance",
            &inst.name,
            "create_codex_instance",
            "ok",
            None,
        );
        inst
    };

    prepare_codex_instance_files(&state, &created).await?;

    let guard = lock_state(&state)?;
    Ok(hydrate_instance_runtime_state(guard.db.list_instances()?))
}

async fn prepare_codex_instance_files(
    state: &State<'_, AppState>,
    inst: &InstanceProfileSummary,
) -> AppResult<()> {
    let config_dir = PathBuf::from(&inst.config_dir);
    let user_data_dir = PathBuf::from(
        inst.user_data_dir
            .as_deref()
            .unwrap_or(&inst.config_dir),
    );
    prepare_isolated_codex_dirs(&config_dir, &user_data_dir, &inst.shared_assets)?;

    // Safely seed Codex projects & chat sessions from main ~/.codex when the instance isn't running
    // and either explicitly opted in or has not yet initialized any projects.
    let is_running = inst
        .user_data_dir
        .as_deref()
        .is_some_and(|d| !find_running_instance_pids(d).is_empty());
    if !is_running {
        let _ = sync_codex_workspace_snapshot(&config_dir, false);
    }

    let target_id = inst
        .bind_target_id
        .as_deref()
        .ok_or_else(|| AppError::InvalidInput("实例未绑定账号或中转站".to_owned()))?;

    if inst.bind_mode == "official_account" {
        let blob = ensure_fresh_codex_credential(state, target_id, false).await?;
        write_official_instance_config(&config_dir, &blob)?;
    } else if inst.bind_mode == "provider" {
        let guard = lock_state(state)?;
        let (provider, cred_ref) = guard.db.get_provider_with_cred_ref(target_id)?;
        let api_key = match cred_ref {
            Some(ref r) => guard.vault.unseal::<String>(r, "provider_api_key")?,
            None => None,
        };
        let models: Vec<ModelCatalogEntry> = guard
            .db
            .list_models()?
            .into_iter()
            .filter(|m| m.source_type == "provider" && m.source_id == target_id)
            .collect();
        write_provider_instance_config(&config_dir, &provider, api_key.as_deref(), &models)?;
    }
    Ok(())
}

#[tauri::command]
pub async fn launch_codex_instance(
    state: State<'_, AppState>,
    instance_id: String,
) -> AppResult<Vec<InstanceProfileSummary>> {
    let inst = {
        let guard = lock_state(&state)?;
        guard.db.get_instance(&instance_id)?
    };
    prepare_codex_instance_files(&state, &inst).await?;

    let config_dir = PathBuf::from(&inst.config_dir);
    let user_data_dir = PathBuf::from(
        inst.user_data_dir
            .as_deref()
            .unwrap_or(&inst.config_dir),
    );
    let _pid = launch_isolated_codex_desktop(&config_dir, &user_data_dir)?;

    let guard = lock_state(&state)?;
    let _ = guard.db.append_log(
        "instance",
        &inst.name,
        "launch_codex_instance",
        "ok",
        None,
    );
    Ok(hydrate_instance_runtime_state(guard.db.list_instances()?))
}

#[tauri::command]
pub fn sync_codex_instance_workspace(
    state: State<'_, AppState>,
    instance_id: String,
) -> AppResult<Vec<InstanceProfileSummary>> {
    let guard = lock_state(&state)?;
    let inst = guard.db.get_instance(&instance_id)?;
    let is_running = inst
        .user_data_dir
        .as_deref()
        .is_some_and(|d| !find_running_instance_pids(d).is_empty());
    if is_running {
        return Err(AppError::InvalidInput(
            "请先停止该独立实例，再从主 Codex 同步项目与会话（避免读写冲突）".to_owned(),
        ));
    }
    let config_dir = PathBuf::from(&inst.config_dir);
    let synced = sync_codex_workspace_snapshot(&config_dir, true)?;
    if !synced {
        return Err(AppError::NotFound(
            "未在主 ~/.codex 目录找到可同步的项目或会话数据".to_owned(),
        ));
    }
    let _ = guard.db.append_log(
        "instance",
        &inst.name,
        "sync_codex_instance_workspace",
        "ok",
        None,
    );
    Ok(hydrate_instance_runtime_state(guard.db.list_instances()?))
}

#[tauri::command]
pub fn stop_codex_instance(
    state: State<'_, AppState>,
    instance_id: String,
) -> AppResult<Vec<InstanceProfileSummary>> {
    let guard = lock_state(&state)?;
    let inst = guard.db.get_instance(&instance_id)?;
    if let Some(ref data_dir) = inst.user_data_dir {
        let _ = stop_isolated_codex_instance(data_dir);
    }
    let _ = guard.db.append_log(
        "instance",
        &inst.name,
        "stop_codex_instance",
        "ok",
        None,
    );
    Ok(hydrate_instance_runtime_state(guard.db.list_instances()?))
}

#[tauri::command]
pub fn delete_codex_instance(
    state: State<'_, AppState>,
    instance_id: String,
) -> AppResult<Vec<InstanceProfileSummary>> {
    let guard = lock_state(&state)?;
    let inst = guard.db.delete_instance(&instance_id)?;
    if let Some(ref data_dir) = inst.user_data_dir {
        let _ = stop_isolated_codex_instance(data_dir);
    }
    // Remove only Switchyard-owned isolated directory under app_data_dir/instances
    let config_path = PathBuf::from(&inst.config_dir);
    if let Some(inst_root) = config_path.parent() {
        if inst_root.starts_with(guard.app_data_dir.join("instances")) {
            let _ = fs::remove_dir_all(inst_root);
        }
    }
    let _ = guard.db.append_log(
        "instance",
        &inst.name,
        "delete_codex_instance",
        "ok",
        None,
    );
    Ok(hydrate_instance_runtime_state(guard.db.list_instances()?))
}

#[tauri::command]
pub async fn probe_provider_models(
    state: State<'_, AppState>,
    base_url: String,
    api_key: Option<String>,
    provider_id: Option<String>,
) -> AppResult<Vec<String>> {
    let explicit_key = api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let effective_key = if explicit_key.is_some() {
        explicit_key
    } else if let Some(ref pid) = provider_id {
        let guard = lock_state(&state)?;
        let (_, cred_ref) = guard.db.get_provider_with_cred_ref(pid)?;
        match cred_ref {
            Some(ref r) => guard.vault.unseal::<String>(r, "provider_api_key")?,
            None => None,
        }
    } else {
        None
    };

    fetch_provider_models(&base_url, effective_key.as_deref()).await
}

#[tauri::command]
pub fn create_provider(
    state: State<'_, AppState>,
    req: CreateProviderRequest,
) -> AppResult<SaveProviderResult> {
    let guard = lock_state(&state)?;
    let api_key = req
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let cred_ref = if let Some(key) = api_key {
        let key_ref = format!("prv_key_{}", Uuid::new_v4().simple());
        guard.vault.seal(&key_ref, "provider_api_key", &key)?;
        Some(key_ref)
    } else {
        None
    };

    let created = match guard.db.create_provider(&req, cred_ref.as_deref()) {
        Ok(p) => p,
        Err(err) => {
            if let Some(ref r) = cred_ref {
                let _ = guard.vault.delete(r);
            }
            return Err(err);
        }
    };

    if let Some(ref model_configs) = req.model_configs {
        if !model_configs.is_empty() {
            let _ = guard
                .db
                .upsert_provider_models_with_configs(&created.id, model_configs);
        }
    } else if let Some(ref selected_models) = req.models {
        if !selected_models.is_empty() {
            let _ = guard.db.upsert_provider_models(&created.id, selected_models);
        }
    }

    let _ = refresh_gateway_routes(&guard.db, &guard.vault, &state.gateway_runtime);
    if is_codex_gateway_active(&default_codex_home()) {
        let all_providers = guard.db.list_providers()?;
        let all_models = guard.db.list_models()?;
        let cache_file = guard.app_data_dir.join("codex-official-models.cache.json");
        let _ = sync_gateway_catalog_to_codex_home(
            &default_codex_home(),
            &all_providers,
            &all_models,
            Some(&cache_file),
        );
    }

    let _ = guard
        .db
        .append_log("provider", &created.name, "manual_create", "ok", None);

    let (_, _, active_slug) = decorate_accounts(Vec::new());
    let providers = decorate_providers(guard.db.list_providers()?, active_slug.as_deref());
    let models = guard.db.list_models()?;
    Ok(SaveProviderResult {
        provider: created,
        providers,
        models,
    })
}

#[tauri::command]
pub fn update_provider(
    state: State<'_, AppState>,
    req: UpdateProviderRequest,
) -> AppResult<SaveProviderResult> {
    let guard = lock_state(&state)?;
    let api_key = req
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let new_cred_ref = if let Some(key) = api_key {
        let key_ref = format!("prv_key_{}", Uuid::new_v4().simple());
        guard.vault.seal(&key_ref, "provider_api_key", &key)?;
        Some(key_ref)
    } else {
        None
    };

    let (updated, replaced_old) = match guard.db.update_provider(&req, new_cred_ref.as_deref()) {
        Ok(res) => res,
        Err(err) => {
            if let Some(ref r) = new_cred_ref {
                let _ = guard.vault.delete(r);
            }
            return Err(err);
        }
    };
    if let Some(old_ref) = replaced_old {
        let _ = guard.vault.delete(&old_ref);
    }

    if let Some(ref model_configs) = req.model_configs {
        guard
            .db
            .replace_provider_models_with_configs(&updated.id, model_configs)?;
    } else if let Some(ref selected_models) = req.models {
        guard.db.replace_provider_models(&updated.id, selected_models)?;
    }

    let _ = refresh_gateway_routes(&guard.db, &guard.vault, &state.gateway_runtime);
    let (_, _, active_slug) = decorate_accounts(Vec::new());
    if active_slug.as_deref() == Some(SWITCHYARD_GATEWAY_PROVIDER_SLUG) {
        let all_providers = guard.db.list_providers()?;
        let all_models = guard.db.list_models()?;
        let cache_file = guard.app_data_dir.join("codex-official-models.cache.json");
        let _ = sync_gateway_catalog_to_codex_home(
            &default_codex_home(),
            &all_providers,
            &all_models,
            Some(&cache_file),
        );
    } else if active_slug.as_deref() == Some(provider_toml_slug(&updated.id).as_str()) {
        let all_models = guard.db.list_models()?;
        let cache_file = guard.app_data_dir.join("codex-official-models.cache.json");
        let _ = sync_model_catalog_to_codex_home_with_cache(
            &default_codex_home(),
            &all_models,
            Some(&updated.id),
            true,
            Some(&cache_file),
        );
    }

    let _ = guard
        .db
        .append_log("provider", &updated.name, "manual_update", "ok", None);

    let (_, _, active_slug) = decorate_accounts(Vec::new());
    let providers = decorate_providers(guard.db.list_providers()?, active_slug.as_deref());
    let models = guard.db.list_models()?;
    Ok(SaveProviderResult {
        provider: updated,
        providers,
        models,
    })
}

#[tauri::command]
pub fn delete_provider(state: State<'_, AppState>, provider_id: String) -> AppResult<()> {
    let guard = lock_state(&state)?;
    if let Some(cred_ref) = guard.db.delete_provider(&provider_id)? {
        let _ = guard.vault.delete(&cred_ref);
    }
    let _ = refresh_gateway_routes(&guard.db, &guard.vault, &state.gateway_runtime);
    if is_codex_gateway_active(&default_codex_home()) {
        let all_providers = guard.db.list_providers()?;
        let all_models = guard.db.list_models()?;
        let cache_file = guard.app_data_dir.join("codex-official-models.cache.json");
        let _ = sync_gateway_catalog_to_codex_home(
            &default_codex_home(),
            &all_providers,
            &all_models,
            Some(&cache_file),
        );
    }
    let _ = guard
        .db
        .append_log("provider", &provider_id, "manual_delete", "ok", None);
    Ok(())
}

#[tauri::command]
pub fn list_models(state: State<'_, AppState>) -> AppResult<Vec<ModelCatalogEntry>> {
    let guard = lock_state(&state)?;
    guard.db.list_models()
}

#[tauri::command]
pub fn create_model(
    state: State<'_, AppState>,
    req: CreateModelRequest,
) -> AppResult<ModelCatalogEntry> {
    let guard = lock_state(&state)?;
    guard.db.create_model(&req)
}

fn active_switchyard_provider_id(db: &Database) -> Option<String> {
    let codex_home = default_codex_home();
    if let CodexActiveMode::Provider { provider_slug } = detect_codex_active_mode(&codex_home) {
        if let Ok(providers) = db.list_providers() {
            return providers
                .into_iter()
                .find(|p| provider_toml_slug(&p.id) == provider_slug)
                .map(|p| p.id);
        }
    }
    None
}

#[tauri::command]
pub async fn update_model_preference(
    state: State<'_, AppState>,
    req: UpdateModelPreferenceRequest,
) -> AppResult<Vec<ModelCatalogEntry>> {
    let (models, synced, allow_win_reopen) = {
        let guard = lock_state(&state)?;
        guard.db.update_model_preference(&req)?;
        let models = guard.db.list_models()?;
        let codex_home = default_codex_home();
        let cache_file = guard.app_data_dir.join("codex-official-models.cache.json");
        let synced = if is_codex_gateway_active(&codex_home) {
            let _ = refresh_gateway_routes(&guard.db, &guard.vault, &state.gateway_runtime);
            let providers = guard.db.list_providers()?;
            sync_gateway_catalog_to_codex_home(&codex_home, &providers, &models, Some(&cache_file))
                .unwrap_or(false)
        } else {
            let active_pid = active_switchyard_provider_id(&guard.db);
            sync_model_catalog_to_codex_home_with_cache(
                &codex_home,
                &models,
                active_pid.as_deref(),
                false,
                Some(&cache_file),
            )
            .unwrap_or(false)
        };
        let win_reopen = guard.db.get_settings().map(|s| s.windows_auto_reopen_codex).unwrap_or(false);
        (models, synced, win_reopen)
    };
    if synced {
        let _ = reload_codex_app_server(allow_win_reopen).await;
    }
    Ok(models)
}

#[tauri::command]
pub async fn reorder_models(
    state: State<'_, AppState>,
    ordered_uids: Vec<String>,
) -> AppResult<Vec<ModelCatalogEntry>> {
    let (models, synced, allow_win_reopen) = {
        let guard = lock_state(&state)?;
        guard.db.reorder_models(&ordered_uids)?;
        let models = guard.db.list_models()?;
        let codex_home = default_codex_home();
        let cache_file = guard.app_data_dir.join("codex-official-models.cache.json");
        let synced = if is_codex_gateway_active(&codex_home) {
            let _ = refresh_gateway_routes(&guard.db, &guard.vault, &state.gateway_runtime);
            let providers = guard.db.list_providers()?;
            sync_gateway_catalog_to_codex_home(&codex_home, &providers, &models, Some(&cache_file))
                .unwrap_or(false)
        } else {
            let active_pid = active_switchyard_provider_id(&guard.db);
            sync_model_catalog_to_codex_home_with_cache(
                &codex_home,
                &models,
                active_pid.as_deref(),
                false,
                Some(&cache_file),
            )
            .unwrap_or(false)
        };
        let win_reopen = guard.db.get_settings().map(|s| s.windows_auto_reopen_codex).unwrap_or(false);
        (models, synced, win_reopen)
    };
    if synced {
        let _ = reload_codex_app_server(allow_win_reopen).await;
    }
    Ok(models)
}

#[tauri::command]
pub async fn sync_codex_model_catalog(
    state: State<'_, AppState>,
) -> AppResult<crate::models::CodexReloadResult> {
    let allow_win_reopen = {
        let guard = lock_state(&state)?;
        let models = guard.db.list_models()?;
        let codex_home = default_codex_home();
        let config_path = codex_home.join("config.toml");
        if config_path.is_file() {
            if let Ok(bk) = create_config_backup(
                &guard.app_data_dir,
                "codex",
                "default",
                &config_path,
                "同步模型顺序到 Codex",
            ) {
                let _ = guard.db.record_backup(&bk);
            }
        }
        let cache_file = guard.app_data_dir.join("codex-official-models.cache.json");
        let wrote = if is_codex_gateway_active(&codex_home) {
            let _ = refresh_gateway_routes(&guard.db, &guard.vault, &state.gateway_runtime);
            let providers = guard.db.list_providers()?;
            sync_gateway_catalog_to_codex_home(&codex_home, &providers, &models, Some(&cache_file))?
        } else {
            let active_pid = active_switchyard_provider_id(&guard.db);
            sync_model_catalog_to_codex_home_with_cache(
                &codex_home,
                &models,
                active_pid.as_deref(),
                false,
                Some(&cache_file),
            )?
        };
        if !wrote {
            return Err(AppError::InvalidInput(
                "当前模式没有可同步的模型条目，请先拉取模型".to_owned(),
            ));
        }
        let _ = guard.db.append_log(
            "models",
            "switchyard-model-catalog.json",
            "sync_codex_model_catalog",
            "ok",
            None,
        );
        guard.db.get_settings()?.windows_auto_reopen_codex
    };

    Ok(reload_codex_app_server(allow_win_reopen).await)
}

#[tauri::command]
pub fn snapshot_codex_config(
    state: State<'_, AppState>,
    reason: String,
) -> AppResult<ConfigBackupRecord> {
    let guard = lock_state(&state)?;
    let probe = probe_local_environment();
    let config_path = PathBuf::from(&probe.codex_home_dir).join("config.toml");
    let backup = create_config_backup(
        &guard.app_data_dir,
        "codex",
        "default",
        &config_path,
        reason.trim(),
    )?;
    guard.db.record_backup(&backup)?;
    let _ = guard.db.append_log(
        "backup",
        &backup.target_path,
        "manual_snapshot",
        "ok",
        None,
    );
    Ok(backup)
}

#[tauri::command]
pub fn list_backups(state: State<'_, AppState>) -> AppResult<Vec<ConfigBackupRecord>> {
    let guard = lock_state(&state)?;
    guard.db.list_backups(50)
}

#[tauri::command]
pub fn restore_backup(
    state: State<'_, AppState>,
    backup_id: String,
) -> AppResult<Vec<ConfigBackupRecord>> {
    let guard = lock_state(&state)?;
    let record = guard.db.get_backup(&backup_id)?;
    restore_config_backup(&record)?;
    guard.db.mark_backup_restored(&backup_id)?;
    let _ = guard.db.append_log(
        "backup",
        &record.target_path,
        "manual_restore",
        "ok",
        None,
    );
    guard.db.list_backups(50)
}

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> AppResult<AppSettings> {
    let guard = lock_state(&state)?;
    guard.db.get_settings()
}

#[tauri::command]
pub fn save_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    settings: AppSettings,
) -> AppResult<AppSettings> {
    {
        let guard = lock_state(&state)?;
        guard.db.save_settings(&settings)?;
        let _ = guard
            .db
            .append_log("settings", "global", "save_settings", "ok", None);
    }
    crate::refresh_tray_menu(&app);
    Ok(settings)
}

#[tauri::command]
pub fn list_operation_logs(state: State<'_, AppState>) -> AppResult<Vec<OperationLogEntry>> {
    let guard = lock_state(&state)?;
    guard.db.list_logs(100)
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountWarmupStatus {
    pub account_id: String,
    pub email: String,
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
    let codex_accounts: Vec<AccountSummary> = accounts
        .into_iter()
        .filter(|a| a.platform == PlatformKind::Codex && a.enabled)
        .collect();

    let now = Utc::now();
    let mut results = Vec::new();
    let mut prev_chain_threshold_met = true;

    for (idx, acc) in codex_accounts.iter().enumerate() {
        let chain_unlocked =
            idx == 0 || settings.codex_warmup_chain_threshold == 0 || prev_chain_threshold_met;
        let prev_state = guard.db.get_warmup_window_state(&acc.id, "5h")?;
        let decision = evaluate_codex_warmup(acc, &settings, prev_state.as_ref(), chain_unlocked, now);
        results.push(AccountWarmupStatus {
            account_id: acc.id.clone(),
            email: acc.email.clone(),
            decision,
            last_warmed_at: prev_state.and_then(|s| s.warmed_at),
        });

        let used_pct = acc
            .quota
            .as_ref()
            .and_then(|q| q.hourly_remaining_percent)
            .map(|rem| 100 - rem)
            .unwrap_or(0);
        prev_chain_threshold_met = used_pct >= settings.codex_warmup_chain_threshold as i32;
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
    let (settings, candidates) = {
        let guard = lock_state(&state)?;
        let settings = guard.db.get_settings()?;
        let (accounts, _, _) = decorate_accounts_with_agy(
            guard.db.list_accounts()?,
            guard.active_antigravity_identity.as_deref(),
        );
        let codex: Vec<AccountSummary> = accounts
            .into_iter()
            .filter(|a| a.platform == PlatformKind::Codex)
            .collect();
        (settings, codex)
    };

    let now = Utc::now();
    let mut outcomes = Vec::new();
    let mut prev_threshold_met = true;
    let mut executed_count = 0usize;

    for (idx, acc) in candidates.iter().enumerate() {
        if let Some(ref target_id) = account_id {
            if &acc.id != target_id {
                continue;
            }
        }
        // Never blast all accounts concurrently: execute at most one scheduled warmup per pass.
        if account_id.is_none() && executed_count >= 1 {
            break;
        }

        let chain_unlocked = account_id.is_some()
            || idx == 0
            || settings.codex_warmup_chain_threshold == 0
            || prev_threshold_met;
        let prev_state = {
            let guard = lock_state(&state)?;
            guard.db.get_warmup_window_state(&acc.id, "5h")?
        };
        let mut decision =
            evaluate_codex_warmup(acc, &settings, prev_state.as_ref(), chain_unlocked, now);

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

        let used_pct = acc
            .quota
            .as_ref()
            .and_then(|q| q.hourly_remaining_percent)
            .map(|rem| 100 - rem)
            .unwrap_or(0);
        prev_threshold_met = used_pct >= settings.codex_warmup_chain_threshold as i32;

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
            send_codex_warmup_ping(&blob).await
        }
        .await;

        let mut next_state = prev_state.unwrap_or_else(|| WarmupWindowRecord {
            account_id: acc.id.clone(),
            window_name: "5h".to_owned(),
            ..WarmupWindowRecord::default()
        });

        match run_result {
            Ok(()) => {
                next_state.warmed_at = Some(now.to_rfc3339());
                next_state.last_resets_at = acc
                    .quota
                    .as_ref()
                    .and_then(|q| q.hourly_reset_at.clone());
                if let Some(dk) = decision.daily_key {
                    next_state.last_daily_key = Some(dk);
                }
                next_state.pending = false;
                next_state.failed_count = 0;
                next_state.idle_retries += 1;
                next_state.next_retry_at = Some(compute_next_idle_retry(next_state.idle_retries, now));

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
                let _ = refresh_single_codex_quota(&state, &acc.id).await;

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
                let err_str = err.to_string();
                next_state.pending = true;
                next_state.failed_count += 1;
                next_state.next_retry_at = Some(compute_next_idle_retry(next_state.failed_count, now));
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

#[tauri::command]
pub fn suggest_import_dir(source: String) -> String {
    suggested_source_dir(&source)
}

#[tauri::command]
pub fn preview_external_import(
    state: State<'_, AppState>,
    source: String,
    source_dir: String,
) -> AppResult<ImportPreview> {
    let guard = lock_state(&state)?;
    preview_import(&guard.db, &source, PathBuf::from(source_dir.trim()).as_path())
}

#[tauri::command]
pub fn commit_external_import(
    app: AppHandle,
    state: State<'_, AppState>,
    source: String,
    source_dir: String,
) -> AppResult<ImportCommitResult> {
    let res = {
        let guard = lock_state(&state)?;
        let res = commit_import(
            &guard.db,
            &guard.vault,
            &source,
            PathBuf::from(source_dir.trim()).as_path(),
        )?;
        let _ = guard.db.append_log(
            "import",
            &source,
            &format!(
                "导入 {} 账号 / {} 中转站 / {} 模型",
                res.imported_accounts, res.imported_providers, res.imported_models
            ),
            "ok",
            None,
        );
        res
    };
    crate::refresh_tray_menu(&app);
    Ok(res)
}

fn build_lan_sync_status(runtime: &LanSyncRuntime, device_id: &str) -> LanSyncStatus {
    let listening_port = runtime.listening_port.lock().ok().and_then(|g| *g);
    let active_pairing = runtime
        .active_pairing
        .lock()
        .ok()
        .and_then(|mut g| {
            if let Some(ref w) = *g {
                if Utc::now() > w.expires_at {
                    *g = None;
                }
            }
            g.clone()
        });

    let candidates = detect_lan_ipv4_candidates();
    let local_address = candidates
        .first()
        .map(|c| c.address.clone())
        .unwrap_or_else(|| "127.0.0.1".to_owned());

    LanSyncStatus {
        running: listening_port.is_some(),
        device_id: device_id.to_owned(),
        device_name: local_device_name(),
        local_address,
        candidate_addresses: candidates,
        port: listening_port.unwrap_or(DEFAULT_LAN_PORT),
        active_pairing_code: active_pairing.as_ref().map(|w| w.code.clone()),
        pairing_expires_at: active_pairing.map(|w| w.expires_at.to_rfc3339()),
    }
}

async fn ensure_lan_server_started(
    app: &AppHandle,
    state: &State<'_, AppState>,
    port: u16,
) -> AppResult<()> {
    let already_running = state
        .lan_runtime
        .listening_port
        .lock()
        .ok()
        .is_some_and(|g| g.is_some());
    if already_running {
        return Ok(());
    }

    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port))
        .await
        .map_err(|e| AppError::InvalidInput(format!("启动局域网监听端口 {port} 失败: {e}")))?;
    let actual_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);

    if let Ok(mut stop_guard) = state.lan_runtime.server_stop.lock() {
        *stop_guard = Some(stop_tx);
    }
    if let Ok(mut port_guard) = state.lan_runtime.listening_port.lock() {
        *port_guard = Some(actual_port);
    }

    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        run_lan_server(listener, stop_rx, move |path, body, remote_addr| {
            let Some(app_state) = app_handle.try_state::<AppState>() else {
                return Err((500, "应用状态未就绪".to_owned()));
            };
            match path {
                "/pair" => {
                    let active_window = app_state
                        .lan_runtime
                        .active_pairing
                        .lock()
                        .ok()
                        .and_then(|g| g.clone());
                    let Ok(guard) = app_state.core.lock() else {
                        return Err((500, "内部锁异常".to_owned()));
                    };
                    let res = handle_server_pair(
                        &guard.device_id,
                        active_window.as_ref(),
                        &guard.db,
                        &guard.vault,
                        body,
                        Some(remote_addr.ip()),
                    );
                    if res.is_ok() {
                        // One-time pairing code consumed after successful verification.
                        if let Ok(mut p) = app_state.lan_runtime.active_pairing.lock() {
                            *p = None;
                        }
                        let _ = guard.db.append_log(
                            "lan_sync",
                            "lan_peer",
                            "accepted_lan_pairing",
                            "ok",
                            None,
                        );
                        let _ = app_handle.emit("switchyard://lan-sync-updated", ());
                    }
                    res
                }
                "/sync" => {
                    let Ok(guard) = app_state.core.lock() else {
                        return Err((500, "内部锁异常".to_owned()));
                    };
                    let res = handle_server_sync(&guard.device_id, &guard.db, &guard.vault, body);
                    if res.is_ok() {
                        let _ = guard.db.append_log(
                            "lan_sync",
                            "lan_peer",
                            "served_lan_sync",
                            "ok",
                            None,
                        );
                        let _ = app_handle.emit("switchyard://lan-sync-updated", ());
                    }
                    res
                }
                _ => Err((404, "Not Found".to_owned())),
            }
        })
        .await;
    });

    Ok(())
}

#[tauri::command]
pub fn get_lan_sync_status(state: State<'_, AppState>) -> AppResult<LanSyncStatus> {
    let device_id = lock_state(&state)?.device_id.clone();
    Ok(build_lan_sync_status(&state.lan_runtime, &device_id))
}

#[tauri::command]
pub async fn toggle_lan_sync_server(
    app: AppHandle,
    state: State<'_, AppState>,
    enable: bool,
    port: Option<u16>,
) -> AppResult<LanSyncStatus> {
    if enable {
        ensure_lan_server_started(&app, &state, port.unwrap_or(DEFAULT_LAN_PORT)).await?;
    } else {
        if let Ok(mut stop_guard) = state.lan_runtime.server_stop.lock() {
            if let Some(tx) = stop_guard.take() {
                let _ = tx.send(true);
            }
        }
        if let Ok(mut port_guard) = state.lan_runtime.listening_port.lock() {
            *port_guard = None;
        }
        if let Ok(mut pair_guard) = state.lan_runtime.active_pairing.lock() {
            *pair_guard = None;
        }
    }
    let device_id = lock_state(&state)?.device_id.clone();
    Ok(build_lan_sync_status(&state.lan_runtime, &device_id))
}

#[tauri::command]
pub async fn generate_lan_pairing_code(
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<LanSyncStatus> {
    ensure_lan_server_started(&app, &state, DEFAULT_LAN_PORT).await?;
    let (code, expires_at) = generate_6digit_code();
    if let Ok(mut pair_guard) = state.lan_runtime.active_pairing.lock() {
        *pair_guard = Some(ActivePairingWindow { code, expires_at });
    }
    let device_id = lock_state(&state)?.device_id.clone();
    Ok(build_lan_sync_status(&state.lan_runtime, &device_id))
}

#[tauri::command]
pub async fn pair_lan_peer(
    state: State<'_, AppState>,
    peer_addr: String,
    code: String,
) -> AppResult<Vec<PairedPeerSummary>> {
    let clean_addr = normalize_peer_addr(&peer_addr)?;
    let clean_code = code.trim().to_owned();
    if clean_code.len() != 6 || !clean_code.chars().all(|c| c.is_ascii_digit()) {
        return Err(AppError::InvalidInput("请输入 6 位数字配对码".to_owned()));
    }

    let local_device_id = lock_state(&state)?.device_id.clone();
    let local_listen_port = state
        .lan_runtime
        .listening_port
        .lock()
        .ok()
        .and_then(|g| *g);
    let (remote_id, remote_name, remote_os, shared_key) =
        client_pair_with_peer(&local_device_id, local_listen_port, &clean_addr, &clean_code)
            .await?;

    let guard = lock_state(&state)?;
    let key_ref = peer_vault_key_ref(&remote_id);
    guard
        .vault
        .seal(&key_ref, LAN_PEER_KEY_KIND, &B64.encode(shared_key))?;
    let peer = PairedPeerSummary {
        device_id: remote_id,
        device_name: remote_name.clone(),
        os: remote_os,
        last_addr: Some(clean_addr),
        sync_providers: true,
        sync_secret_notes: true,
        sync_codex_oauth: false,
        role: "follower".to_owned(),
        last_seen_at: Some(Utc::now().to_rfc3339()),
    };
    guard.db.upsert_paired_peer(&peer, &key_ref)?;
    let _ = guard
        .db
        .append_log("lan_sync", &remote_name, "pair_lan_peer", "ok", None);
    guard.db.list_paired_peers()
}

#[tauri::command]
pub async fn sync_with_lan_peer(
    state: State<'_, AppState>,
    device_id: String,
) -> AppResult<LanSyncApplyReport> {
    let (local_device_id, peer, peer_addr, shared_key, outbound) = {
        let guard = lock_state(&state)?;
        let peer = guard.db.get_paired_peer(&device_id)?;
        let peer_addr = peer.last_addr.clone().ok_or_else(|| {
            AppError::InvalidInput("该设备未记录局域网地址，请先填写对方 IP:端口 或在对方设备上发起同步".to_owned())
        })?;
        let key_ref = peer_vault_key_ref(&peer.device_id);
        let key_b64 = guard
            .vault
            .unseal::<String>(&key_ref, LAN_PEER_KEY_KIND)?
            .ok_or_else(|| AppError::Vault("本地未找到该配对设备的共享密钥，请重新配对".to_owned()))?;
        let key_vec = B64
            .decode(&key_b64)
            .map_err(|_| AppError::Vault("配对设备密钥格式损坏".to_owned()))?;
        if key_vec.len() != 32 {
            return Err(AppError::Vault("配对设备密钥长度无效".to_owned()));
        }
        let mut shared_key = [0u8; 32];
        shared_key.copy_from_slice(&key_vec);

        let outbound = export_sync_bundle(&guard.db, &guard.vault, &peer)?;
        (guard.device_id.clone(), peer, peer_addr, shared_key, outbound)
    };

    let inbound =
        client_exchange_sync_bundle(&local_device_id, &peer_addr, &shared_key, &outbound).await?;

    let guard = lock_state(&state)?;
    let report = apply_sync_bundle(&guard.db, &guard.vault, &peer, inbound)?;
    let _ = guard.db.touch_paired_peer_seen(&peer.device_id);
    let _ = guard.db.append_log(
        "lan_sync",
        &peer.device_name,
        &format!(
            "局域网同步 (+{} 供应商 / +{} 账号 / {} 备注)",
            report.imported_providers, report.imported_accounts, report.updated_notes
        ),
        "ok",
        None,
    );
    Ok(report)
}

#[tauri::command]
pub fn update_lan_peer_policy(
    state: State<'_, AppState>,
    req: UpdateLanPeerPolicyRequest,
) -> AppResult<Vec<PairedPeerSummary>> {
    let guard = lock_state(&state)?;
    let updated = guard.db.update_paired_peer_policy(&req)?;
    let _ = guard.db.append_log(
        "lan_sync",
        &updated.device_name,
        "update_lan_peer_policy",
        "ok",
        None,
    );
    guard.db.list_paired_peers()
}

#[tauri::command]
pub fn remove_lan_peer(
    state: State<'_, AppState>,
    device_id: String,
) -> AppResult<Vec<PairedPeerSummary>> {
    let guard = lock_state(&state)?;
    if let Some(key_ref) = guard.db.delete_paired_peer(&device_id)? {
        let _ = guard.vault.delete(&key_ref);
    }
    let _ = guard
        .db
        .append_log("lan_sync", &device_id, "remove_lan_peer", "ok", None);
    guard.db.list_paired_peers()
}

#[tauri::command]
pub async fn run_pelican_benchmark(
    app: AppHandle,
    state: State<'_, AppState>,
    req: PelicanRunRequest,
) -> AppResult<PelicanRunRecord> {
    match req.target_type.as_str() {
        "official_account" => {
            let blob = ensure_fresh_codex_credential(&state, &req.target_id, false).await?;
            let running = create_running_pelican_record(
                "official_account",
                &req.target_id,
                &blob.email,
                &req.model,
                &req.effort,
                &req.prompt,
            );
            {
                let guard = lock_state(&state)?;
                guard.db.save_pelican_run(&running)?;
            }

            let run_id = running.id.clone();
            let created_at = running.created_at.clone();
            let target_id = req.target_id.clone();
            let model = running.requested_model.clone();
            let effort = running.effort.clone();
            let prompt = running.prompt.clone();
            let app_bg = app.clone();

            tokio::spawn(async move {
                let finished = run_pelican_on_official_with_id(
                    run_id,
                    created_at,
                    &target_id,
                    &blob,
                    &model,
                    &effort,
                    &prompt,
                )
                .await;
                if let Some(st) = app_bg.try_state::<AppState>() {
                    if let Ok(guard) = st.core.lock() {
                        let _ = guard.db.update_pelican_run_if_exists(&finished);
                        let _ = guard.db.append_log(
                            "pelican",
                            &format!("{} · {}", finished.target_label, finished.requested_model),
                            "run_pelican_official_cli",
                            &finished.status,
                            finished.error_message.as_deref(),
                        );
                    }
                }
            });

            Ok(running)
        }
        "provider" => {
            let (provider, api_key) = {
                let guard = lock_state(&state)?;
                let (provider, cred_ref) = guard.db.get_provider_with_cred_ref(&req.target_id)?;
                let api_key = match cred_ref {
                    Some(ref r) => guard.vault.unseal::<String>(r, "provider_api_key")?,
                    None => None,
                };
                (provider, api_key)
            };
            let running = create_running_pelican_record(
                "provider",
                &provider.id,
                &provider.name,
                &req.model,
                &req.effort,
                &req.prompt,
            );
            {
                let guard = lock_state(&state)?;
                guard.db.save_pelican_run(&running)?;
            }

            let run_id = running.id.clone();
            let created_at = running.created_at.clone();
            let model = running.requested_model.clone();
            let effort = running.effort.clone();
            let prompt = running.prompt.clone();
            let app_bg = app.clone();

            tokio::spawn(async move {
                let finished = run_pelican_on_provider_with_id(
                    run_id,
                    created_at,
                    &provider,
                    api_key.as_deref(),
                    &model,
                    &effort,
                    &prompt,
                )
                .await;
                if let Some(st) = app_bg.try_state::<AppState>() {
                    if let Ok(guard) = st.core.lock() {
                        let _ = guard.db.update_pelican_run_if_exists(&finished);
                        let _ = guard.db.append_log(
                            "pelican",
                            &format!("{} · {}", finished.target_label, finished.requested_model),
                            "run_pelican_provider",
                            &finished.status,
                            finished.error_message.as_deref(),
                        );
                    }
                }
            });

            Ok(running)
        }
        _ => Err(AppError::InvalidInput("不支持的测试目标类型".to_owned())),
    }
}

#[tauri::command]
pub fn list_pelican_runs(state: State<'_, AppState>) -> AppResult<Vec<PelicanRunRecord>> {
    let guard = lock_state(&state)?;
    guard.db.list_pelican_runs(30)
}

#[tauri::command]
pub fn delete_pelican_run(
    state: State<'_, AppState>,
    id: String,
) -> AppResult<Vec<PelicanRunRecord>> {
    let guard = lock_state(&state)?;
    guard.db.delete_pelican_run(&id)?;
    guard.db.list_pelican_runs(30)
}

#[tauri::command]
pub fn clear_pelican_runs(state: State<'_, AppState>) -> AppResult<()> {
    let guard = lock_state(&state)?;
    guard.db.clear_pelican_runs()
}

#[tauri::command]
pub fn open_main_window(app: AppHandle) {
    #[cfg(desktop)]
    crate::show_main_window(&app);
}

#[tauri::command]
pub fn hide_tray_popover(app: AppHandle) {
    #[cfg(desktop)]
    crate::hide_tray_popover_window(&app);
}

#[tauri::command]
pub fn resize_tray_popover(app: AppHandle, height: f64) {
    #[cfg(desktop)]
    crate::resize_tray_popover_window(&app, height);
}

#[tauri::command]
pub async fn refresh_tray_quotas_now(app: AppHandle) {
    refresh_all_quotas_for_tray(&app).await;
    crate::refresh_tray_menu(&app);
}

#[tauri::command]
pub async fn get_usage_summary(
    state: State<'_, AppState>,
    range: Option<String>,
    platform: Option<String>,
) -> AppResult<UsageSummaryPayload> {
    let provider_names = {
        let guard = lock_state(&state)?;
        let providers = guard.db.list_providers().unwrap_or_default();
        let prefixes = build_provider_prefixes(&providers);
        let mut map = HashMap::new();
        for p in providers {
            if let Some(prefix) = prefixes.get(&p.id) {
                map.insert(prefix.to_ascii_lowercase(), p.name.clone());
            }
            map.insert(provider_toml_slug(&p.id), p.name.clone());
            map.insert(p.name.trim().to_ascii_lowercase(), p.name);
        }
        map
    };

    let cache = Arc::clone(&state.usage_cache);
    let range_str = range.unwrap_or_else(|| "7d".to_owned());
    let platform_str = platform.unwrap_or_else(|| "all".to_owned());

    tokio::task::spawn_blocking(move || {
        compute_local_usage_summary(&cache, &range_str, &platform_str, &provider_names)
    })
    .await
    .map_err(|e| AppError::InvalidInput(format!("统计本地用量失败: {e}")))
}

#[tauri::command]
pub fn get_app_version() -> String {
    CURRENT_VERSION.to_owned()
}

#[tauri::command]
pub async fn check_for_updates() -> AppResult<UpdateCheckResult> {
    check_github_updates().await
}

#[tauri::command]
pub async fn download_and_install_update(
    app: AppHandle,
    state: State<'_, AppState>,
    asset_url: String,
    asset_name: String,
    checksum_url: Option<String>,
) -> AppResult<UpdateInstallOutcome> {
    let app_data_dir = {
        let guard = lock_state(&state)?;
        guard.app_data_dir.clone()
    };
    let outcome = download_and_install_release_asset(
        &app,
        &app_data_dir,
        &asset_url,
        &asset_name,
        checksum_url.as_deref(),
    )
    .await?;
    if let Ok(guard) = lock_state(&state) {
        let _ = guard.db.append_log(
            "update",
            &asset_name,
            &outcome.mode,
            "ok",
            None,
        );
    }
    Ok(outcome)
}

#[tauri::command]
pub async fn get_agy_cli_status(force: Option<bool>) -> crate::adapters::antigravity::cli_install::AgyCliStatus {
    crate::adapters::antigravity::cli_install::get_status(force.unwrap_or(false)).await
}

#[tauri::command]
pub async fn start_agy_cli_install(
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<crate::adapters::antigravity::cli_install::AgyCliStatus> {
    let status = crate::adapters::antigravity::cli_install::start_install(app).await?;
    if let Ok(guard) = lock_state(&state) {
        let _ = guard.db.append_log(
            "antigravity",
            "agy-cli",
            "start_agy_cli_install",
            "ok",
            None,
        );
    }
    Ok(status)
}

#[tauri::command]
pub async fn cancel_agy_cli_install(
    app: AppHandle,
) -> crate::adapters::antigravity::cli_install::AgyCliStatus {
    crate::adapters::antigravity::cli_install::cancel_install(&app).await
}
