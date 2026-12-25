//! Model catalog preferences, drag-reordering, and Codex catalog synchronization commands.

use tauri::State;

use crate::adapters::codex::app_server::reload_codex_app_server;
use crate::adapters::codex::auth_store::{
    default_codex_home, detect_codex_active_mode, CodexActiveMode,
};
use crate::adapters::codex::relay::{
    provider_toml_slug, sync_gateway_catalog_to_codex_home,
    sync_model_catalog_to_codex_home_with_cache,
};
use crate::core::atomic_config::create_config_backup;
use crate::core::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{
    CodexReloadResult, CreateModelRequest, ModelCatalogEntry, UpdateModelPreferenceRequest,
};

use super::state::{is_codex_gateway_active, lock_state, refresh_gateway_routes, AppState};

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
        let win_reopen = guard
            .db
            .get_settings()
            .map(|s| s.windows_auto_reopen_codex)
            .unwrap_or(false);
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
        let win_reopen = guard
            .db
            .get_settings()
            .map(|s| s.windows_auto_reopen_codex)
            .unwrap_or(false);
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
) -> AppResult<CodexReloadResult> {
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
            sync_gateway_catalog_to_codex_home(
                &codex_home,
                &providers,
                &models,
                Some(&cache_file),
            )?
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
