//! Local usage analytics Tauri command.

use std::collections::HashMap;
use std::sync::Arc;

use tauri::State;

use crate::adapters::codex::gateway::build_provider_prefixes;
use crate::adapters::codex::relay::provider_toml_slug;
use crate::core::usage::{compute_local_usage_summary, UsageSummaryPayload};
use crate::error::{AppError, AppResult};

use super::{lock_state, AppState};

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
