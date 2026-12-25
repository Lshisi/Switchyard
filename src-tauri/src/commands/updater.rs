//! Application version check and self-updater Tauri commands.

use tauri::{AppHandle, State};

use crate::core::updater::{
    check_github_updates, download_and_install_release_asset, UpdateCheckResult,
    UpdateInstallOutcome, CURRENT_VERSION,
};
use crate::error::AppResult;

use super::{lock_state, AppState};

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
        let _ = guard
            .db
            .append_log("update", &asset_name, &outcome.mode, "ok", None);
    }
    Ok(outcome)
}
