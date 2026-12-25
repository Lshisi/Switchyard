//! Isolated Codex multi-instance management Tauri commands.

use std::fs;
use std::path::PathBuf;

use tauri::State;

use crate::adapters::codex::instances::{
    find_running_instance_pids, hydrate_instance_runtime_state, launch_isolated_codex_desktop,
    prepare_isolated_codex_dirs, stop_isolated_codex_instance, sync_codex_workspace_snapshot,
    write_official_instance_config, write_provider_instance_config,
};
use crate::error::{AppError, AppResult};
use crate::models::{CreateInstanceRequest, InstanceProfileSummary, ModelCatalogEntry};

use super::state::{ensure_fresh_codex_credential, lock_state, AppState};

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
