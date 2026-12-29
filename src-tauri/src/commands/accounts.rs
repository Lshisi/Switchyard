//! Codex & Antigravity account management, discovery, quota refresh, switching, and secret notes commands.

use std::fs;

use chrono::Utc;
use tauri::{AppHandle, State};

use crate::adapters::antigravity::credential::{
    default_gemini_dir, has_antigravity_refresh_token, is_antigravity_token_expiring_soon,
    is_antigravity_turn_busy, parse_antigravity_blob, read_native_credential,
    safe_switch_native_credential, AntigravityCredentialBlob, ANTIGRAVITY_VAULT_CREDENTIAL_KIND,
};
use crate::adapters::antigravity::process::{
    launch_antigravity_desktop, relaunch_antigravity_desktop_after_switch,
    restore_antigravity_after_failed_switch, stop_antigravity_desktop_for_switch,
};
use crate::adapters::antigravity::quota::{
    fetch_antigravity_quota_via_cli, fetch_antigravity_quota_via_cli_with_refresh,
    is_antigravity_reauth_error,
};
use crate::adapters::codex::app_server::{relaunch_codex_desktop, reload_codex_app_server};
use crate::adapters::codex::auth_store::{
    default_codex_home, extract_credential_blob, read_codex_auth_at, write_codex_auth_at,
    CODEX_VAULT_CREDENTIAL_KIND,
};
use crate::adapters::codex::relay::{
    sync_model_catalog_to_codex_home_with_cache, SWITCHYARD_MODEL_CATALOG_FILENAME,
};
use crate::adapters::codex::thread_migration::migrate_codex_threads_to_official;
use crate::core::atomic_config::{
    create_config_backup, render_codex_official_toml, write_config_atomic,
};
use crate::core::totp::compute_current_totp;
use crate::error::{AppError, AppResult};
use crate::models::{
    AccountNotesPayload, AccountSecretNote, AccountSummary, CreateAccountRequest, PlatformKind,
    SaveAccountNotesRequest, SwitchAccountResult, TotpCodeResult,
};

use super::state::{
    decorate_accounts_with_agy, ensure_fresh_codex_credential, lock_state,
    refresh_single_codex_quota, AppState,
};

const ANTIGRAVITY_SWITCH_REFRESH_LEAD_SECS: i64 = 5 * 60;

fn resolve_account_log_target(state: &AppState, account_id: &str) -> String {
    lock_state(state)
        .ok()
        .and_then(|guard| guard.db.get_account_credential_meta(account_id).ok())
        .map(|(acc, _)| acc.email)
        .filter(|email| !email.trim().is_empty())
        .unwrap_or_else(|| account_id.to_owned())
}

fn append_switch_failure_log(
    state: &AppState,
    target_summary: &str,
    trigger_reason: &str,
    result: &str,
    error_message: &str,
) {
    if let Ok(guard) = lock_state(state) {
        let _ = guard.db.append_log(
            "switch",
            target_summary,
            trigger_reason,
            result,
            Some(error_message),
        );
    }
}

#[tauri::command]
pub fn list_accounts(state: State<'_, AppState>) -> AppResult<Vec<AccountSummary>> {
    let guard = lock_state(&state)?;
    let (accounts, _, _) = decorate_accounts_with_agy(
        guard.db.list_accounts()?,
        guard.active_antigravity_identity.as_deref(),
    );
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
            if enabled {
                "enable_account"
            } else {
                "disable_account"
            },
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

/// 退出 Switchyard 中指定账号的登录，保留独立客户端会话和账号资料。
#[tauri::command]
pub fn logout_account(
    app: AppHandle,
    state: State<'_, AppState>,
    account_id: String,
) -> AppResult<Vec<AccountSummary>> {
    let accounts = {
        let guard = lock_state(&state)?;
        guard.db.logout_account(&account_id, |key| guard.vault.delete(key))?;
        let _ = guard.db.append_log("account", &account_id, "logout_account", "ok", None);
        decorate_accounts_with_agy(
            guard.db.list_accounts()?,
            guard.active_antigravity_identity.as_deref(),
        ).0
    };
    crate::refresh_tray_menu(&app);
    Ok(accounts)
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

/// 手动导入用户当前已登录的桌面端账号。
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
        let (accounts, _, _) = decorate_accounts_with_agy(
            guard.db.list_accounts()?,
            guard.active_antigravity_identity.as_deref(),
        );
        accounts
    };
    crate::refresh_tray_menu(&app);
    Ok(accounts)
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
        let (accounts, _, _) = decorate_accounts_with_agy(
            guard.db.list_accounts()?,
            guard.active_antigravity_identity.as_deref(),
        );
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
    let target_label = resolve_account_log_target(&state, &account_id);
    let blob = match ensure_fresh_codex_credential(&state, &account_id, false).await {
        Ok(blob) => blob,
        Err(err) => {
            append_switch_failure_log(
                &state,
                &target_label,
                "switch_codex_official",
                "error",
                &err.to_string(),
            );
            return Err(err);
        }
    };
    let codex_home = default_codex_home();

    let write_res: AppResult<_> = (|| {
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
        let migration =
            migrate_codex_threads_to_official(&codex_home, &guard.db).unwrap_or_default();
        Ok((migration, guard.db.get_settings()?.windows_auto_reopen_codex))
    })();

    let (migration, allow_win_reopen) = match write_res {
        Ok(ok) => ok,
        Err(err) => {
            append_switch_failure_log(
                &state,
                &blob.email,
                "switch_codex_official",
                "error",
                &err.to_string(),
            );
            return Err(err);
        }
    };

    let reload = reload_codex_app_server(allow_win_reopen).await;

    let (accounts, backups) = {
        let guard = lock_state(&state)?;
        let log_detail = if migration.migrated > 0 || migration.skipped > 0 {
            Some(format!(
                "已迁回 {} 个旧会话（跳过 {}）",
                migration.migrated, migration.skipped
            ))
        } else {
            None
        };
        let _ = guard.db.append_log(
            "switch",
            &blob.email,
            "switch_codex_official",
            &reload.status,
            log_detail.as_deref(),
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
        migrated_threads: migration.migrated,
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
    import_antigravity_account(app, state, None).await
}

/// 官方授权后的导入必须匹配刚验证过的账号，防止读到旧的本机身份。
pub(super) async fn import_antigravity_account(
    app: AppHandle,
    state: State<'_, AppState>,
    expected_email: Option<&str>,
) -> AppResult<Vec<AccountSummary>> {
    let gemini_dir = default_gemini_dir();
    let (route, raw_secret) = read_native_credential(&gemini_dir)?.ok_or_else(|| {
        AppError::NotFound(
            "未在本机检测到已登录的 Antigravity 桌面端账号，请先在 Antigravity 桌面端完成官方登录".to_owned(),
        )
    })?;
    let mut blob = parse_antigravity_blob(&raw_secret, route.unified)?;
    crate::adapters::antigravity::oauth::verify_expected_email(expected_email, &blob.email)?;
    let canonical = blob.email.trim().to_ascii_lowercase();

    let (account_id, generation, cred_ref, app_data_dir) = {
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
        (summary.id, summary.token_generation, cred_ref, guard.app_data_dir.clone())
    };

    if let Ok(outcome) = fetch_antigravity_quota_via_cli(&app_data_dir, &mut blob).await {
        if let Ok(guard) = lock_state(&state) {
            // 导入后若已退出或重新授权，不能写回旧凭据。
            if !guard.db.bump_token_generation_if_current(
                &account_id, generation, outcome.subscription_tier.as_deref(),
            )? {
                return Ok(decorate_accounts_with_agy(
                    guard.db.list_accounts()?, guard.active_antigravity_identity.as_deref(),
                ).0);
            }
            if outcome.token_refreshed {
                let _ = guard
                    .vault
                    .seal(&cred_ref, ANTIGRAVITY_VAULT_CREDENTIAL_KIND, &blob);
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

/// 只把额度和更新后的凭据写回发起查询的那次授权。
#[tauri::command]
pub async fn refresh_antigravity_quota(
    app: AppHandle,
    state: State<'_, AppState>,
    account_id: String,
) -> AppResult<Vec<AccountSummary>> {
    let flight_lock = state.refresh_gate.lock_for(&account_id);
    let _flight_guard = flight_lock.lock().await;

    let (generation, cred_ref, mut blob, app_data_dir) = {
        let guard = lock_state(&state)?;
        let (account, cred_ref) = guard.db.get_account_credential_meta(&account_id)?;
        let cred_ref = cred_ref.ok_or_else(|| {
            AppError::InvalidInput("该账号尚未绑定 Antigravity 官方凭据，请先通过官方登录或导入本机保存凭据".to_owned())
        })?;
        let blob = guard
            .vault
            .unseal::<AntigravityCredentialBlob>(&cred_ref, ANTIGRAVITY_VAULT_CREDENTIAL_KIND)?
            .ok_or_else(|| AppError::InvalidInput("密库中未找到 Antigravity 凭据".to_owned()))?;
        (account.token_generation, cred_ref, blob, guard.app_data_dir.clone())
    };

    let outcome = fetch_antigravity_quota_via_cli(&app_data_dir, &mut blob).await?;

    let accounts = {
        let guard = lock_state(&state)?;
        if !guard.db.bump_token_generation_if_current(
            &account_id, generation, outcome.subscription_tier.as_deref(),
        )? {
            return Err(AppError::InvalidInput("登录状态已变化，已忽略旧额度".into()));
        }
        if outcome.token_refreshed {
            guard
                .vault
                .seal(&cred_ref, ANTIGRAVITY_VAULT_CREDENTIAL_KIND, &blob)?;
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
    let target_label = resolve_account_log_target(&state, &account_id);
    if !force_if_busy.unwrap_or(false) && is_antigravity_turn_busy(&gemini_dir) {
        let err = AppError::InvalidInput(
            "检测到 Antigravity 桌面端正在进行活跃对话，请等待当前回复结束后再切号".to_owned(),
        );
        append_switch_failure_log(
            &state,
            &target_label,
            "switch_antigravity_desktop",
            "blocked",
            &err.to_string(),
        );
        return Err(err);
    }

    // Serialize per-account refreshes so an in-flight background quota fetch finishes first
    // and we immediately observe any renewed token already sealed into LocalVault.
    let flight_lock = state.refresh_gate.lock_for(&account_id);
    let _flight_guard = flight_lock.lock().await;

    // 1. Validate & unseal target credential BEFORE stopping the desktop app
    let load_res: AppResult<_> = (|| {
        let guard = lock_state(&state)?;
        let (account, cred_ref) = guard.db.get_account_credential_meta(&account_id)?;
        let cred_ref = cred_ref.ok_or_else(|| {
            AppError::InvalidInput("该账号尚未绑定 Antigravity 登录凭据，请先通过官方登录或导入本机".to_owned())
        })?;
        let blob = guard
            .vault
            .unseal::<AntigravityCredentialBlob>(&cred_ref, ANTIGRAVITY_VAULT_CREDENTIAL_KIND)?
            .ok_or_else(|| AppError::InvalidInput("密库中未找到 Antigravity 凭据".to_owned()))?;
        Ok((account.token_generation, cred_ref, blob, guard.app_data_dir.clone()))
    })();

    let (generation, cred_ref, mut blob, app_data_dir) = match load_res {
        Ok(loaded) => loaded,
        Err(err) => {
            append_switch_failure_log(
                &state,
                &target_label,
                "switch_antigravity_desktop",
                "error",
                &err.to_string(),
            );
            return Err(err);
        }
    };

    // 1.5 Proactively refresh expired/expiring access tokens via official isolated `agy`
    //     BEFORE stopping Antigravity Desktop so `language_server` never stalls on startup
    //     trying to refresh a stale token under network jitter.
    let mut switch_note: Option<String> = None;
    if has_antigravity_refresh_token(&blob)
        && is_antigravity_token_expiring_soon(&blob, ANTIGRAVITY_SWITCH_REFRESH_LEAD_SECS)
    {
        match fetch_antigravity_quota_via_cli_with_refresh(&app_data_dir, &mut blob, true).await {
            Ok(outcome) => {
                let persist_res: AppResult<()> = (|| {
                    let guard = lock_state(&state)?;
                    if !guard.db.bump_token_generation_if_current(
                        &account_id,
                        generation,
                        outcome.subscription_tier.as_deref(),
                    )? {
                        return Err(AppError::InvalidInput(
                            "登录状态已变化，已中止切号".to_owned(),
                        ));
                    }
                    if outcome.token_refreshed {
                        guard
                            .vault
                            .seal(&cred_ref, ANTIGRAVITY_VAULT_CREDENTIAL_KIND, &blob)?;
                    }
                    let _ = guard
                        .db
                        .save_grouped_quota_snapshots(&account_id, &outcome.groups);
                    Ok(())
                })();
                if let Err(err) = persist_res {
                    append_switch_failure_log(
                        &state,
                        &blob.email,
                        "switch_antigravity_desktop",
                        "error",
                        &err.to_string(),
                    );
                    return Err(err);
                }
                if outcome.token_refreshed {
                    switch_note = Some("切号前已自动刷新过期令牌".to_owned());
                }
            }
            Err(refresh_err) => {
                if is_antigravity_reauth_error(&refresh_err) {
                    if let Ok(guard) = lock_state(&state) {
                        let _ = guard.db.mark_account_reauth_if_current(
                            &account_id,
                            generation,
                            &refresh_err.to_string(),
                        );
                    }
                    append_switch_failure_log(
                        &state,
                        &blob.email,
                        "switch_antigravity_desktop",
                        "error",
                        &refresh_err.to_string(),
                    );
                    return Err(refresh_err);
                }
                // Non-auth refresh errors (e.g. `agy` CLI not installed or momentary timeout)
                // degrade gracefully to the cached credential while recording diagnostics.
                switch_note = Some(format!("切号前刷新未完成，已使用缓存凭据继续: {refresh_err}"));
            }
        }
    }

    // 2. Gracefully stop Antigravity Desktop first so its language_server cannot overwrite
    //    the newly swapped credential during shutdown.
    let stopped = stop_antigravity_desktop_for_switch().await;

    // 3. Swap native credential atomically and verify read-back
    let switch_res = safe_switch_native_credential(&app_data_dir, &gemini_dir, &blob);
    let backup = match switch_res {
        Ok(bk) => bk,
        Err(err) => {
            restore_antigravity_after_failed_switch(&stopped);
            append_switch_failure_log(
                &state,
                &blob.email,
                "switch_antigravity_desktop",
                "error",
                &err.to_string(),
            );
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
            switch_note.as_deref(),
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
        migrated_threads: 0,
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

    let (accounts, _, _) = decorate_accounts_with_agy(
        guard.db.list_accounts()?,
        guard.active_antigravity_identity.as_deref(),
    );
    accounts
        .into_iter()
        .find(|a| a.id == req.account_id)
        .ok_or_else(|| AppError::NotFound(format!("账号 {}", req.account_id)))
}

#[tauri::command]
pub fn compute_totp(raw_input: String) -> AppResult<TotpCodeResult> {
    compute_current_totp(&raw_input)
}
