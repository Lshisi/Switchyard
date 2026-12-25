//! Shared Tauri application state and cross-command account/provider decoration helpers.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::adapters::antigravity::credential::{
    default_gemini_dir, detect_active_antigravity_email_file_only,
};
use crate::adapters::antigravity::oauth::PendingAntigravityOAuth;
use crate::adapters::codex::auth_store::{
    default_codex_home, detect_codex_active_mode, extract_credential_blob, is_token_expiring_soon,
    read_codex_auth_at, write_codex_auth_at, CodexActiveMode, CodexCredentialBlob,
    CODEX_VAULT_CREDENTIAL_KIND,
};
use crate::adapters::codex::gateway::{
    build_provider_prefixes, GatewayProviderRoute, GatewayRuntime,
    SWITCHYARD_GATEWAY_PROVIDER_SLUG,
};
use crate::adapters::codex::oauth::{refresh_codex_tokens, AccountRefreshGate, PendingOAuthLogin};
use crate::adapters::codex::quota::{fetch_codex_usage, QuotaFetchError};
use crate::adapters::codex::relay::provider_toml_slug;
use crate::core::db::Database;
use crate::core::lan_sync::LanSyncRuntime;
use crate::core::usage::UsageScannerCache;
use crate::core::vault::LocalVault;
use crate::error::{AppError, AppResult};
use crate::models::{AccountSummary, PlatformKind, ProviderSummary};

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
    pub pending_agy_oauth: PendingAntigravityOAuth,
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

pub(crate) fn is_codex_gateway_active(codex_home: &Path) -> bool {
    matches!(
        detect_codex_active_mode(codex_home),
        CodexActiveMode::Provider { provider_slug }
            if provider_slug == SWITCHYARD_GATEWAY_PROVIDER_SLUG
    )
}

pub(crate) fn lock_state<'a>(
    state: &'a AppState,
) -> AppResult<std::sync::MutexGuard<'a, CoreState>> {
    state.core.lock().map_err(|_| AppError::LockPoisoned)
}

pub(crate) fn decorate_accounts_with_agy(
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

pub(crate) fn decorate_accounts(
    accounts: Vec<AccountSummary>,
) -> (Vec<AccountSummary>, String, Option<String>) {
    decorate_accounts_with_agy(accounts, None)
}

pub(crate) fn decorate_providers(
    mut providers: Vec<ProviderSummary>,
    active_provider_slug: Option<&str>,
) -> Vec<ProviderSummary> {
    for p in &mut providers {
        p.is_active = active_provider_slug.is_some_and(|slug| slug == provider_toml_slug(&p.id));
    }
    providers
}

/// Ensures a Codex account's OAuth credential is fresh under a per-account async mutex.
/// For the currently active local account, prefers adopting a newer unexpired token from disk
/// before issuing a remote refresh so we don't race the live Codex client on rotating refresh tokens.
pub(crate) async fn ensure_fresh_codex_credential(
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
                if guard.db.bump_token_generation_if_current(
                    account_id,
                    summary.token_generation,
                    disk_blob.plan_type.as_deref(),
                )? {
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

pub(crate) async fn refresh_single_codex_quota(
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
