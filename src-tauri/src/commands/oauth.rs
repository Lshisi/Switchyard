//! OAuth login & privacy-first browser launch Tauri commands for Codex and Antigravity.

use tauri::{AppHandle, Emitter, Manager, State};

use crate::adapters::antigravity::credential::ANTIGRAVITY_VAULT_CREDENTIAL_KIND;
use crate::adapters::antigravity::oauth::{
    finish_antigravity_oauth_session, prepare_antigravity_oauth_session, session_ttl,
    local_login_email, verify_expected_email, LoginResult, PreparedOAuthFlow,
};
use crate::adapters::codex::auth_store::CODEX_VAULT_CREDENTIAL_KIND;
use crate::adapters::codex::oauth::{complete_pkce_oauth_login, prepare_pkce_oauth_login};
use crate::core::browser::open_url_in_incognito as launch_url_in_incognito;
use crate::error::{AppError, AppResult};
use crate::models::{AccountSummary, PlatformKind};

use super::{
    decorate_accounts_with_agy, lock_state, refresh_single_antigravity_quota_inner,
    refresh_single_codex_quota, AppState,
};

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexOAuthFinishedEvent {
    pub flow_id: String,
    pub ok: bool,
    pub email: Option<String>,
    pub error: Option<String>,
}

#[tauri::command]
pub fn open_url_in_incognito(url: String) -> AppResult<String> {
    launch_url_in_incognito(&url)
}

#[tauri::command]
pub async fn prepare_codex_oauth_login(
    app: AppHandle,
    state: State<'_, AppState>,
    expected_email: Option<String>,
) -> AppResult<PreparedOAuthFlow> {
    let expected_clean = expected_email
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let session = prepare_pkce_oauth_login().await?;
    let flow_id = session.flow_id.clone();
    let auth_url = session.auth_url.clone();
    let (cancel_rx, manual_rx) = state
        .pending_oauth
        .register(flow_id.clone(), session.state_token.clone());

    let app_bg = app.clone();
    let flow_bg = flow_id.clone();
    let expected_bg = expected_clean.clone();
    tauri::async_runtime::spawn(async move {
        let outcome: AppResult<String> = async {
            let blob = complete_pkce_oauth_login(session, cancel_rx, manual_rx).await?;
            verify_expected_email(expected_bg.as_deref(), &blob.email)?;

            let Some(app_state) = app_bg.try_state::<AppState>() else {
                return Err(AppError::InvalidInput("应用状态未就绪".to_owned()));
            };
            let (account_id, email) = {
                let guard = lock_state(&app_state)?;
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
                    "codex_oauth_login",
                    "ok",
                    None,
                );
                (summary.id, summary.email)
            };

            let _ = refresh_single_codex_quota(&app_state, &account_id).await;
            crate::refresh_tray_menu(&app_bg);
            Ok(email)
        }
        .await;

        if let Some(app_state) = app_bg.try_state::<AppState>() {
            app_state.pending_oauth.clear_if_matching(&flow_bg);
        }

        let payload = match outcome {
            Ok(email) => CodexOAuthFinishedEvent {
                flow_id: flow_bg,
                ok: true,
                email: Some(email),
                error: None,
            },
            Err(err) => CodexOAuthFinishedEvent {
                flow_id: flow_bg,
                ok: false,
                email: None,
                error: Some(err.to_string()),
            },
        };
        let _ = app_bg.emit("switchyard://codex-oauth-finished", payload);
    });

    Ok(PreparedOAuthFlow {
        flow_id,
        auth_url,
        expected_email: expected_clean,
    })
}

#[tauri::command]
pub fn submit_codex_oauth_callback(
    state: State<'_, AppState>,
    flow_id: String,
    callback_url: String,
) -> AppResult<()> {
    state
        .pending_oauth
        .submit_manual_callback(&flow_id, &callback_url)
}

#[tauri::command]
pub fn cancel_codex_oauth_login(state: State<'_, AppState>, flow_id: Option<String>) {
    state.pending_oauth.cancel(flow_id.as_deref());
}

/// 桌面端页面只使用本机官方状态，并将结果同步到共享状态与系统托盘（解决 macOS 托盘未触发切换前不同步的问题）。
#[tauri::command]
pub async fn antigravity_local_login_email(
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<Option<String>> {
    let email = local_login_email().await?;
    let canonical = email.as_deref().map(|s| s.trim().to_ascii_lowercase());
    let changed = if let Ok(mut guard) = lock_state(&state) {
        if guard.active_antigravity_identity != canonical {
            guard.active_antigravity_identity = canonical;
            true
        } else {
            false
        }
    } else {
        false
    };
    if changed {
        crate::refresh_tray_menu(&app);
    }
    Ok(email)
}

/// 由官方登录状态决定授权环境，回调阶段不允许更换目标。
#[tauri::command]
pub async fn prepare_antigravity_oauth_login(
    app: AppHandle,
    state: State<'_, AppState>,
    expected_email: Option<String>,
    manual: bool,
) -> AppResult<PreparedOAuthFlow> {
    let (flow_id, session) = prepare_antigravity_oauth_session(expected_email, manual).await?;
    let auth_url = session.auth_url.clone();
    let expected = session.expected_email.clone();
    state.pending_agy_oauth.insert(flow_id.clone(), session);

    // Ensure abandoned isolated `agy` login processes are cleaned up after 10 minutes.
    let app_bg = app.clone();
    let flow_bg = flow_id.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(session_ttl()).await;
        if let Some(app_state) = app_bg.try_state::<AppState>() {
            app_state.pending_agy_oauth.cancel(Some(&flow_bg));
        }
    });

    Ok(PreparedOAuthFlow {
        flow_id,
        auth_url,
        expected_email: expected,
    })
}

/// 统一登录后复用本机导入，邮箱必须与本次官方回调一致。
#[tauri::command]
pub async fn submit_antigravity_oauth_callback(
    app: AppHandle,
    state: State<'_, AppState>,
    flow_id: String,
    callback_input: Option<String>,
) -> AppResult<Vec<AccountSummary>> {
    let session = if callback_input.is_some() {
        state.pending_agy_oauth.take(&flow_id).ok_or_else(|| {
            AppError::InvalidInput("当前登录会话已过期或已取消，请重新登录".to_owned())
        })?
    } else {
        state.pending_agy_oauth.wait_for_callback(&flow_id).await?
    };
    let blob = match finish_antigravity_oauth_session(session, callback_input.as_deref()).await? {
        LoginResult::Isolated(blob) => blob,
        LoginResult::Desktop(email) => {
            return super::accounts::import_antigravity_account(app, state, Some(&email)).await;
        }
    };
    let account_id = {
        let guard = lock_state(&state)?;
        let (summary, cred_ref) =
            guard
                .db
                .upsert_oauth_account(PlatformKind::AntigravityDesktop, &blob.email, None)?;
        guard
            .vault
            .seal(&cred_ref, ANTIGRAVITY_VAULT_CREDENTIAL_KIND, &blob)?;
        let _ = guard.db.append_log(
            "account",
            &summary.email,
            "antigravity_oauth_login",
            "ok",
            None,
        );
        summary.id
    };

    let _ = refresh_single_antigravity_quota_inner(&state, &account_id).await;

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

#[tauri::command]
pub fn cancel_antigravity_oauth_login(state: State<'_, AppState>, flow_id: Option<String>) {
    state.pending_agy_oauth.cancel(flow_id.as_deref());
}
