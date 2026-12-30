//! Bootstrap, environment probe, config backup/restore, settings, logs, and external importer commands.

use std::collections::HashSet;
use std::path::PathBuf;

use tauri::{AppHandle, Manager, State};

use crate::adapters::antigravity::credential::restore_keyring_backup;
use crate::adapters::codex::instances::hydrate_instance_runtime_state;
use crate::core::atomic_config::{create_config_backup, restore_config_backup};
use crate::core::importer::{
    commit_import, preview_import, suggested_source_dir, ImportCommitResult, ImportPreview,
};
use crate::core::probe::probe_local_environment;
use crate::error::AppResult;
use crate::models::{
    AppSettings, BootstrapPayload, ConfigBackupRecord, EnvironmentProbe, OperationLogEntry,
    VaultStatus,
};

use super::lan_sync::build_lan_sync_status;
use super::state::{decorate_accounts_with_agy, decorate_providers, lock_state, AppState};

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
    if record.target_path.starts_with("keyring:") {
        restore_keyring_backup(&record)?;
    } else {
        restore_config_backup(&record)?;
    }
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

#[tauri::command]
pub fn suggest_import_dir(source: String) -> String {
    suggested_source_dir(&source)
}

#[tauri::command]
pub async fn preview_external_import(
    app: AppHandle,
    source: String,
    source_dir: String,
) -> AppResult<ImportPreview> {
    tokio::task::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let guard = lock_state(&state)?;
        preview_import(&guard.db, &source, PathBuf::from(source_dir.trim()).as_path())
    })
    .await
    .map_err(|e| crate::error::AppError::InvalidInput(format!("扫描任务中断: {e}")))?
}

#[tauri::command]
pub async fn commit_external_import(
    app: AppHandle,
    source: String,
    source_dir: String,
    selected_keys: Option<Vec<String>>,
) -> AppResult<ImportCommitResult> {
    let app_for_blocking = app.clone();
    let res = tokio::task::spawn_blocking(move || {
        let state = app_for_blocking.state::<AppState>();
        let guard = lock_state(&state)?;
        let selected_set: Option<HashSet<String>> =
            selected_keys.map(|keys| keys.into_iter().collect());
        let res = commit_import(
            &guard.db,
            &guard.vault,
            &guard.app_data_dir,
            &source,
            PathBuf::from(source_dir.trim()).as_path(),
            selected_set.as_ref(),
        )?;
        if res.imported_mcp_servers > 0 || res.imported_skills > 0 {
            let home = crate::core::library::agents::default_home_dir();
            let _ = crate::core::library::sync::sync_everything_in(
                &guard.db,
                &guard.vault,
                &guard.app_data_dir,
                &home,
                true,
            );
        }
        let _ = guard.db.append_log(
            "import",
            &source,
            &format!(
                "导入 {} 账号 / {} 中转站 / {} 模型 / {} MCP / {} 技能",
                res.imported_accounts,
                res.imported_providers,
                res.imported_models,
                res.imported_mcp_servers,
                res.imported_skills
            ),
            "ok",
            None,
        );
        Ok::<ImportCommitResult, crate::error::AppError>(res)
    })
    .await
    .map_err(|e| crate::error::AppError::InvalidInput(format!("导入任务中断: {e}")))??;
    crate::refresh_tray_menu(&app);
    Ok(res)
}
