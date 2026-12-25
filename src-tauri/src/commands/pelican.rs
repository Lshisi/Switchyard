//! Pelican SVG benchmark execution and history commands.

use tauri::{AppHandle, Manager, State};

use crate::adapters::codex::pelican::{
    create_running_pelican_record, run_pelican_on_official_with_id,
    run_pelican_on_provider_with_id, PelicanRunRecord, PelicanRunRequest,
};
use crate::error::{AppError, AppResult};

use super::state::{ensure_fresh_codex_credential, lock_state, AppState};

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
