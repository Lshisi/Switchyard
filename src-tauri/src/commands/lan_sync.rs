//! Encrypted LAN peer pairing and tiered sync Tauri commands.

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chrono::Utc;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::core::lan_sync::{
    apply_sync_bundle, client_exchange_sync_bundle, client_pair_with_peer,
    detect_lan_ipv4_candidates, export_sync_bundle, generate_6digit_code, handle_server_pair,
    handle_server_sync, local_device_name, normalize_peer_addr, peer_vault_key_ref,
    run_lan_server, ActivePairingWindow, LanSyncApplyReport, LanSyncRuntime, LanSyncStatus,
    DEFAULT_LAN_PORT, LAN_PEER_KEY_KIND,
};
use crate::error::{AppError, AppResult};
use crate::models::{PairedPeerSummary, UpdateLanPeerPolicyRequest};

use super::{lock_state, AppState};

pub(super) fn build_lan_sync_status(runtime: &LanSyncRuntime, device_id: &str) -> LanSyncStatus {
    let listening_port = runtime.listening_port.lock().ok().and_then(|g| *g);
    let active_pairing = runtime
        .active_pairing
        .lock()
        .ok()
        .and_then(|mut g| {
            if let Some(ref w) = *g {
                if Utc::now() > w.expires_at {
                    *g = None;
                }
            }
            g.clone()
        });

    let candidates = detect_lan_ipv4_candidates();
    let local_address = candidates
        .first()
        .map(|c| c.address.clone())
        .unwrap_or_else(|| "127.0.0.1".to_owned());

    LanSyncStatus {
        running: listening_port.is_some(),
        device_id: device_id.to_owned(),
        device_name: local_device_name(),
        local_address,
        candidate_addresses: candidates,
        port: listening_port.unwrap_or(DEFAULT_LAN_PORT),
        active_pairing_code: active_pairing.as_ref().map(|w| w.code.clone()),
        pairing_expires_at: active_pairing.map(|w| w.expires_at.to_rfc3339()),
    }
}

async fn ensure_lan_server_started(
    app: &AppHandle,
    state: &State<'_, AppState>,
    port: u16,
) -> AppResult<()> {
    let already_running = state
        .lan_runtime
        .listening_port
        .lock()
        .ok()
        .is_some_and(|g| g.is_some());
    if already_running {
        return Ok(());
    }

    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port))
        .await
        .map_err(|e| AppError::InvalidInput(format!("启动局域网监听端口 {port} 失败: {e}")))?;
    let actual_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);

    if let Ok(mut stop_guard) = state.lan_runtime.server_stop.lock() {
        *stop_guard = Some(stop_tx);
    }
    if let Ok(mut port_guard) = state.lan_runtime.listening_port.lock() {
        *port_guard = Some(actual_port);
    }

    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        run_lan_server(listener, stop_rx, move |path, body, remote_addr| {
            let Some(app_state) = app_handle.try_state::<AppState>() else {
                return Err((500, "应用状态未就绪".to_owned()));
            };
            match path {
                "/pair" => {
                    let active_window = app_state
                        .lan_runtime
                        .active_pairing
                        .lock()
                        .ok()
                        .and_then(|g| g.clone());
                    let Ok(guard) = app_state.core.lock() else {
                        return Err((500, "内部锁异常".to_owned()));
                    };
                    let res = handle_server_pair(
                        &guard.device_id,
                        active_window.as_ref(),
                        &guard.db,
                        &guard.vault,
                        body,
                        Some(remote_addr.ip()),
                    );
                    if res.is_ok() {
                        if let Ok(mut p) = app_state.lan_runtime.active_pairing.lock() {
                            *p = None;
                        }
                        let _ = guard.db.append_log(
                            "lan_sync",
                            "lan_peer",
                            "accepted_lan_pairing",
                            "ok",
                            None,
                        );
                        let _ = app_handle.emit("switchyard://lan-sync-updated", ());
                    }
                    res
                }
                "/sync" => {
                    let Ok(guard) = app_state.core.lock() else {
                        return Err((500, "内部锁异常".to_owned()));
                    };
                    let res = handle_server_sync(&guard.device_id, &guard.db, &guard.vault, body);
                    if res.is_ok() {
                        let _ = guard.db.append_log(
                            "lan_sync",
                            "lan_peer",
                            "served_lan_sync",
                            "ok",
                            None,
                        );
                        let _ = app_handle.emit("switchyard://lan-sync-updated", ());
                    }
                    res
                }
                _ => Err((404, "Not Found".to_owned())),
            }
        })
        .await;
    });

    Ok(())
}

#[tauri::command]
pub fn get_lan_sync_status(state: State<'_, AppState>) -> AppResult<LanSyncStatus> {
    let device_id = lock_state(&state)?.device_id.clone();
    Ok(build_lan_sync_status(&state.lan_runtime, &device_id))
}

#[tauri::command]
pub async fn toggle_lan_sync_server(
    app: AppHandle,
    state: State<'_, AppState>,
    enable: bool,
    port: Option<u16>,
) -> AppResult<LanSyncStatus> {
    if enable {
        ensure_lan_server_started(&app, &state, port.unwrap_or(DEFAULT_LAN_PORT)).await?;
    } else {
        if let Ok(mut stop_guard) = state.lan_runtime.server_stop.lock() {
            if let Some(tx) = stop_guard.take() {
                let _ = tx.send(true);
            }
        }
        if let Ok(mut port_guard) = state.lan_runtime.listening_port.lock() {
            *port_guard = None;
        }
        if let Ok(mut pair_guard) = state.lan_runtime.active_pairing.lock() {
            *pair_guard = None;
        }
    }
    let device_id = lock_state(&state)?.device_id.clone();
    Ok(build_lan_sync_status(&state.lan_runtime, &device_id))
}

#[tauri::command]
pub async fn generate_lan_pairing_code(
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<LanSyncStatus> {
    ensure_lan_server_started(&app, &state, DEFAULT_LAN_PORT).await?;
    let (code, expires_at) = generate_6digit_code();
    if let Ok(mut pair_guard) = state.lan_runtime.active_pairing.lock() {
        *pair_guard = Some(ActivePairingWindow { code, expires_at });
    }
    let device_id = lock_state(&state)?.device_id.clone();
    Ok(build_lan_sync_status(&state.lan_runtime, &device_id))
}

#[tauri::command]
pub async fn pair_lan_peer(
    state: State<'_, AppState>,
    peer_addr: String,
    code: String,
) -> AppResult<Vec<PairedPeerSummary>> {
    let clean_addr = normalize_peer_addr(&peer_addr)?;
    let clean_code = code.trim().to_owned();
    if clean_code.len() != 6 || !clean_code.chars().all(|c| c.is_ascii_digit()) {
        return Err(AppError::InvalidInput("请输入 6 位数字配对码".to_owned()));
    }

    let local_device_id = lock_state(&state)?.device_id.clone();
    let local_listen_port = state
        .lan_runtime
        .listening_port
        .lock()
        .ok()
        .and_then(|g| *g);
    let (remote_id, remote_name, remote_os, shared_key) =
        client_pair_with_peer(&local_device_id, local_listen_port, &clean_addr, &clean_code)
            .await?;

    let guard = lock_state(&state)?;
    let key_ref = peer_vault_key_ref(&remote_id);
    guard
        .vault
        .seal(&key_ref, LAN_PEER_KEY_KIND, &B64.encode(shared_key))?;
    let peer = PairedPeerSummary {
        device_id: remote_id,
        device_name: remote_name.clone(),
        os: remote_os,
        last_addr: Some(clean_addr),
        sync_providers: true,
        sync_secret_notes: true,
        sync_codex_oauth: false,
        role: "follower".to_owned(),
        last_seen_at: Some(Utc::now().to_rfc3339()),
    };
    guard.db.upsert_paired_peer(&peer, &key_ref)?;
    let _ = guard
        .db
        .append_log("lan_sync", &remote_name, "pair_lan_peer", "ok", None);
    guard.db.list_paired_peers()
}

#[tauri::command]
pub async fn sync_with_lan_peer(
    state: State<'_, AppState>,
    device_id: String,
) -> AppResult<LanSyncApplyReport> {
    let (local_device_id, peer, peer_addr, shared_key, outbound) = {
        let guard = lock_state(&state)?;
        let peer = guard.db.get_paired_peer(&device_id)?;
        let peer_addr = peer.last_addr.clone().ok_or_else(|| {
            AppError::InvalidInput(
                "该设备未记录局域网地址，请先填写对方 IP:端口 或在对方设备上发起同步".to_owned(),
            )
        })?;
        let key_ref = peer_vault_key_ref(&peer.device_id);
        let key_b64 = guard
            .vault
            .unseal::<String>(&key_ref, LAN_PEER_KEY_KIND)?
            .ok_or_else(|| {
                AppError::Vault("本地未找到该配对设备的共享密钥，请重新配对".to_owned())
            })?;
        let key_vec = B64
            .decode(&key_b64)
            .map_err(|_| AppError::Vault("配对设备密钥格式损坏".to_owned()))?;
        if key_vec.len() != 32 {
            return Err(AppError::Vault("配对设备密钥长度无效".to_owned()));
        }
        let mut shared_key = [0u8; 32];
        shared_key.copy_from_slice(&key_vec);

        let outbound = export_sync_bundle(&guard.db, &guard.vault, &peer)?;
        (guard.device_id.clone(), peer, peer_addr, shared_key, outbound)
    };

    let inbound =
        client_exchange_sync_bundle(&local_device_id, &peer_addr, &shared_key, &outbound).await?;

    let guard = lock_state(&state)?;
    let report = apply_sync_bundle(&guard.db, &guard.vault, &peer, inbound)?;
    let _ = guard.db.touch_paired_peer_seen(&peer.device_id);
    let _ = guard.db.append_log(
        "lan_sync",
        &peer.device_name,
        &format!(
            "局域网同步 (+{} 供应商 / +{} 账号 / {} 备注)",
            report.imported_providers, report.imported_accounts, report.updated_notes
        ),
        "ok",
        None,
    );
    Ok(report)
}

#[tauri::command]
pub fn update_lan_peer_policy(
    state: State<'_, AppState>,
    req: UpdateLanPeerPolicyRequest,
) -> AppResult<Vec<PairedPeerSummary>> {
    let guard = lock_state(&state)?;
    let updated = guard.db.update_paired_peer_policy(&req)?;
    let _ = guard.db.append_log(
        "lan_sync",
        &updated.device_name,
        "update_lan_peer_policy",
        "ok",
        None,
    );
    guard.db.list_paired_peers()
}

#[tauri::command]
pub fn remove_lan_peer(
    state: State<'_, AppState>,
    device_id: String,
) -> AppResult<Vec<PairedPeerSummary>> {
    let guard = lock_state(&state)?;
    if let Some(key_ref) = guard.db.delete_paired_peer(&device_id)? {
        let _ = guard.vault.delete(&key_ref);
    }
    let _ = guard
        .db
        .append_log("lan_sync", &device_id, "remove_lan_peer", "ok", None);
    guard.db.list_paired_peers()
}
