//! Third-party Codex relay provider management, model discovery, and connectivity probe commands.

use tauri::{AppHandle, State};
use uuid::Uuid;

use crate::adapters::codex::app_server::reload_codex_app_server;
use crate::adapters::codex::auth_store::default_codex_home;
use crate::adapters::codex::gateway::is_switchyard_gateway_slug;
use crate::adapters::codex::relay::{
    apply_gateway_to_codex_home, apply_provider_to_codex_home, fetch_official_codex_models,
    fetch_provider_models, provider_toml_slug, sync_gateway_catalog_to_codex_home,
    sync_model_catalog_to_codex_home_with_cache, test_official_account_connectivity,
    test_provider_connectivity, test_raw_provider_connectivity,
};
use crate::adapters::codex::thread_migration::migrate_codex_threads_to_relay;
use crate::core::atomic_config::{create_config_backup, write_config_atomic};
use crate::core::probe::probe_local_environment;
use crate::error::{AppError, AppResult};
use crate::models::{
    ApplyProviderResult, ConnectivityTestResult, CreateProviderRequest, ModelCatalogEntry,
    PlatformKind, ProviderSummary, SaveProviderResult, SyncProviderModelsResult,
    UpdateProviderRequest,
};

use super::state::{
    decorate_accounts, decorate_accounts_with_agy, decorate_providers, ensure_fresh_codex_credential,
    is_codex_gateway_active, lock_state, refresh_gateway_routes, AppState,
};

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
            if enabled {
                "enable_provider"
            } else {
                "disable_provider"
            },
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
pub async fn apply_codex_relay_mode(
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<ApplyProviderResult> {
    let codex_home = default_codex_home();
    let port = state.gateway_runtime.ensure_started().await?;

    let (enabled_count, migration, allow_win_reopen) = {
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
        let migration = migrate_codex_threads_to_relay(&codex_home, &guard.db).unwrap_or_default();
        (
            enabled_cnt,
            migration,
            guard.db.get_settings()?.windows_auto_reopen_codex,
        )
    };

    let reload = reload_codex_app_server(allow_win_reopen).await;

    let (accounts, providers, active_slug, backups) = {
        let guard = lock_state(&state)?;
        let log_detail = if migration.migrated > 0 || migration.skipped > 0 {
            Some(format!(
                "已同步迁移 {} 个旧会话（跳过 {}）",
                migration.migrated, migration.skipped
            ))
        } else {
            None
        };
        let _ = guard.db.append_log(
            "provider_apply",
            &format!("Switchyard ({enabled_count} 个已启用 · 127.0.0.1:{port})"),
            "apply_codex_relay_mode",
            &reload.status,
            log_detail.as_deref(),
        );
        let (accounts, _, active_slug) = decorate_accounts_with_agy(
            guard.db.list_accounts()?,
            guard.active_antigravity_identity.as_deref(),
        );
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
        migrated_threads: migration.migrated,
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
        let (accounts, _, active_slug) = decorate_accounts_with_agy(
            guard.db.list_accounts()?,
            guard.active_antigravity_identity.as_deref(),
        );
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
        migrated_threads: 0,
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
    if active_slug.as_deref().is_some_and(is_switchyard_gateway_slug) {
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
