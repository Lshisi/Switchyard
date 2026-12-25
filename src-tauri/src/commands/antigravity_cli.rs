//! Official Antigravity CLI (`agy`) detection and one-click installer commands.

use tauri::{AppHandle, State};

use crate::adapters::antigravity::cli_install::{
    cancel_install, get_status, start_install, AgyCliStatus,
};
use crate::error::AppResult;

use super::{lock_state, AppState};

#[tauri::command]
pub async fn get_agy_cli_status(force: Option<bool>) -> AgyCliStatus {
    get_status(force.unwrap_or(false)).await
}

#[tauri::command]
pub async fn start_agy_cli_install(
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<AgyCliStatus> {
    let status = start_install(app).await?;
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
pub async fn cancel_agy_cli_install(app: AppHandle) -> AgyCliStatus {
    cancel_install(&app).await
}
