//! HTTP/1.1 LAN pairing and encrypted sync transport (client + server).

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chrono::Utc;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::core::db::Database;
use crate::core::vault::LocalVault;
use crate::error::{AppError, AppResult};
use crate::models::PairedPeerSummary;

use super::bundle::{apply_sync_bundle, export_sync_bundle};
use super::crypto::{decrypt_with_key, derive_pairing_key, encrypt_with_key, peer_vault_key_ref};
use super::network::{is_usable_lan_ipv4, local_device_name, normalize_peer_addr};
use super::{ActivePairingWindow, LanSyncBundle, DEFAULT_LAN_PORT, LAN_PEER_KEY_KIND};

const MAX_PACKET_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PairRequestEnvelope {
    sender_device_id: String,
    sender_device_name: String,
    sender_os: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sender_listen_port: Option<u16>,
    salt_b64: String,
    nonce_b64: String,
    ciphertext_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PairSecretInner {
    shared_key_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PairResponseBody {
    device_id: String,
    device_name: String,
    os: String,
    nonce_b64: String,
    ciphertext_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EncryptedSyncPacket {
    sender_device_id: String,
    nonce_b64: String,
    ciphertext_b64: String,
}

/// Client side: initiates encrypted pairing with a peer's LAN address and 6-digit pairing code.
pub async fn client_pair_with_peer(
    local_device_id: &str,
    local_listen_port: Option<u16>,
    peer_addr: &str,
    code: &str,
) -> AppResult<(String, String, String, [u8; 32])> {
    let clean_addr = normalize_peer_addr(peer_addr)?;
    let mut salt = [0u8; 16];
    let mut shared_key = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    rand::rngs::OsRng.fill_bytes(&mut shared_key);

    let pair_key = derive_pairing_key(code, &salt);
    let inner = serde_json::to_vec(&PairSecretInner {
        shared_key_b64: B64.encode(shared_key),
    })?;
    let (nonce_b64, ciphertext_b64) = encrypt_with_key(&pair_key, &inner)?;

    let req_body = PairRequestEnvelope {
        sender_device_id: local_device_id.to_owned(),
        sender_device_name: local_device_name(),
        sender_os: std::env::consts::OS.to_owned(),
        sender_listen_port: local_listen_port,
        salt_b64: B64.encode(salt),
        nonce_b64,
        ciphertext_b64,
    };

    // Bypass system/env HTTP proxies so local LAN requests always connect directly.
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|e| AppError::InvalidInput(format!("创建配对请求失败: {e}")))?;
    let resp = client
        .post(format!("http://{clean_addr}/pair"))
        .json(&req_body)
        .send()
        .await
        .map_err(|e| {
            AppError::InvalidInput(format!(
                "无法连接对方局域网服务 ({clean_addr})，请确认对方已开启局域网共享、两台设备在同一局域网且防火墙放行端口: {e}"
            ))
        })?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(AppError::InvalidInput(format!(
            "配对被拒绝 (HTTP {}): {}",
            status.as_u16(),
            text.trim()
        )));
    }

    let parsed: PairResponseBody = serde_json::from_str(&text)?;
    let verified_ack = decrypt_with_key(&shared_key, &parsed.nonce_b64, &parsed.ciphertext_b64)?;
    if verified_ack != b"switchyard-pair-ok" {
        return Err(AppError::Vault("配对确认签名无效".to_owned()));
    }

    Ok((parsed.device_id, parsed.device_name, parsed.os, shared_key))
}

/// Client side: performs bidirectional encrypted sync with a paired peer.
pub async fn client_exchange_sync_bundle(
    local_device_id: &str,
    peer_addr: &str,
    shared_key: &[u8; 32],
    outbound_bundle: &LanSyncBundle,
) -> AppResult<LanSyncBundle> {
    let clean_addr = normalize_peer_addr(peer_addr)?;
    let plain = serde_json::to_vec(outbound_bundle)?;
    let (nonce_b64, ciphertext_b64) = encrypt_with_key(shared_key, &plain)?;

    let packet = EncryptedSyncPacket {
        sender_device_id: local_device_id.to_owned(),
        nonce_b64,
        ciphertext_b64,
    };

    // Bypass system/env HTTP proxies so local LAN sync always connects directly.
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| AppError::InvalidInput(format!("创建同步请求失败: {e}")))?;
    let resp = client
        .post(format!("http://{clean_addr}/sync"))
        .json(&packet)
        .send()
        .await
        .map_err(|e| AppError::InvalidInput(format!("连接局域网设备失败 ({clean_addr}): {e}")))?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(AppError::InvalidInput(format!(
            "局域网同步被拒绝 (HTTP {}): {}",
            status.as_u16(),
            text.trim()
        )));
    }

    let reply: EncryptedSyncPacket = serde_json::from_str(&text)?;
    let decrypted = decrypt_with_key(shared_key, &reply.nonce_b64, &reply.ciphertext_b64)?;
    let inbound: LanSyncBundle = serde_json::from_slice(&decrypted)?;
    Ok(inbound)
}

/// Minimal async HTTP/1.1 listener serving `/pair` and `/sync` for Switchyard LAN sync.
pub async fn run_lan_server<F>(
    listener: TcpListener,
    mut stop_rx: watch::Receiver<bool>,
    handler: F,
) where
    F: Fn(&str, &str, SocketAddr) -> Result<String, (u16, String)> + Send + Sync + 'static,
{
    let handler = std::sync::Arc::new(handler);
    loop {
        tokio::select! {
            changed = stop_rx.changed() => {
                if changed.is_err() || *stop_rx.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                let Ok((stream, remote_addr)) = accepted else { continue };
                let h = std::sync::Arc::clone(&handler);
                tokio::spawn(async move {
                    let _ = handle_tcp_connection(stream, remote_addr, h).await;
                });
            }
        }
    }
}

async fn handle_tcp_connection<F>(
    mut stream: TcpStream,
    remote_addr: SocketAddr,
    handler: std::sync::Arc<F>,
) -> std::io::Result<()>
where
    F: Fn(&str, &str, SocketAddr) -> Result<String, (u16, String)>,
{
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let mut header_end: Option<usize> = None;
    let mut content_length: usize = 0;

    while buf.len() < MAX_PACKET_BYTES {
        let Ok(read_res) =
            tokio::time::timeout(Duration::from_secs(15), stream.read(&mut chunk)).await
        else {
            return Ok(());
        };
        let n = read_res?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if header_end.is_none() {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                let head = String::from_utf8_lossy(&buf[..pos]);
                for line in head.lines() {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_length = v.trim().parse::<usize>().unwrap_or(0);
                        }
                    }
                }
            }
        }
        if let Some(end) = header_end {
            if buf.len() >= end + content_length {
                break;
            }
        }
    }

    let Some(end) = header_end else {
        return Ok(());
    };
    let head = String::from_utf8_lossy(&buf[..end]);
    let first_line = head.lines().next().unwrap_or_default();
    let path = first_line.split_whitespace().nth(1).unwrap_or("/");
    let body_slice = &buf[end..buf.len().min(end + content_length)];
    let body_str = String::from_utf8_lossy(body_slice);

    let (status, resp_body) = match handler(path, &body_str, remote_addr) {
        Ok(json) => (200u16, json),
        Err((code, msg)) => (code, msg),
    };
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Error",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
        resp_body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await
}

/// Server-side handler for `/pair`: verifies active 6-digit code, decrypts shared key, stores peer.
pub fn handle_server_pair(
    local_device_id: &str,
    active_window: Option<&ActivePairingWindow>,
    db: &Database,
    vault: &LocalVault,
    body_json: &str,
    remote_ip: Option<IpAddr>,
) -> Result<String, (u16, String)> {
    let Some(window) = active_window else {
        return Err((403, "当前未开启配对码".to_owned()));
    };
    if Utc::now() > window.expires_at {
        return Err((403, "配对码已过期，请重新生成".to_owned()));
    }

    let req: PairRequestEnvelope =
        serde_json::from_str(body_json).map_err(|_| (400, "配对请求格式无效".to_owned()))?;
    let salt = B64
        .decode(&req.salt_b64)
        .map_err(|_| (400, "盐值编码无效".to_owned()))?;
    let pair_key = derive_pairing_key(&window.code, &salt);
    let plain = decrypt_with_key(&pair_key, &req.nonce_b64, &req.ciphertext_b64)
        .map_err(|_| (401, "配对码错误".to_owned()))?;
    let inner: PairSecretInner =
        serde_json::from_slice(&plain).map_err(|_| (400, "共享密钥格式无效".to_owned()))?;
    let key_vec = B64
        .decode(&inner.shared_key_b64)
        .map_err(|_| (400, "共享密钥解码失败".to_owned()))?;
    if key_vec.len() != 32 {
        return Err((400, "共享密钥长度无效".to_owned()));
    }
    let mut shared_key = [0u8; 32];
    shared_key.copy_from_slice(&key_vec);

    let key_ref = peer_vault_key_ref(&req.sender_device_id);
    vault
        .seal(&key_ref, LAN_PEER_KEY_KIND, &inner.shared_key_b64)
        .map_err(|_| (500, "保存配对密钥失败".to_owned()))?;

    let inferred_last_addr = remote_ip.and_then(|ip| match ip {
        IpAddr::V4(v4) if is_usable_lan_ipv4(v4) => {
            let port = req.sender_listen_port.unwrap_or(DEFAULT_LAN_PORT);
            Some(format!("{v4}:{port}"))
        }
        _ => None,
    });

    let peer = PairedPeerSummary {
        device_id: req.sender_device_id,
        device_name: req.sender_device_name,
        os: req.sender_os,
        last_addr: inferred_last_addr,
        sync_providers: true,
        sync_secret_notes: true,
        sync_codex_oauth: false,
        role: "follower".to_owned(),
        last_seen_at: Some(Utc::now().to_rfc3339()),
    };
    db.upsert_paired_peer(&peer, &key_ref)
        .map_err(|_| (500, "写入配对设备失败".to_owned()))?;

    let (ack_nonce, ack_cipher) = encrypt_with_key(&shared_key, b"switchyard-pair-ok")
        .map_err(|_| (500, "生成配对确认失败".to_owned()))?;
    let reply = PairResponseBody {
        device_id: local_device_id.to_owned(),
        device_name: local_device_name(),
        os: std::env::consts::OS.to_owned(),
        nonce_b64: ack_nonce,
        ciphertext_b64: ack_cipher,
    };
    serde_json::to_string(&reply).map_err(|_| (500, "序列化响应失败".to_owned()))
}

/// Server-side handler for `/sync`: authenticates peer via E2E AES-256-GCM key,
/// merges inbound bundle, and responds with encrypted outbound bundle.
pub fn handle_server_sync(
    local_device_id: &str,
    db: &Database,
    vault: &LocalVault,
    body_json: &str,
) -> Result<String, (u16, String)> {
    let packet: EncryptedSyncPacket =
        serde_json::from_str(body_json).map_err(|_| (400, "同步请求格式无效".to_owned()))?;
    let peer = db
        .get_paired_peer(&packet.sender_device_id)
        .map_err(|_| (403, "未配对的设备".to_owned()))?;

    let key_ref = peer_vault_key_ref(&peer.device_id);
    let key_b64 = vault
        .unseal::<String>(&key_ref, LAN_PEER_KEY_KIND)
        .map_err(|_| (500, "读取设备密钥失败".to_owned()))?
        .ok_or_else(|| (403, "设备密钥不存在".to_owned()))?;
    let key_vec = B64
        .decode(&key_b64)
        .map_err(|_| (500, "设备密钥损坏".to_owned()))?;
    if key_vec.len() != 32 {
        return Err((500, "设备密钥长度无效".to_owned()));
    }
    let mut shared_key = [0u8; 32];
    shared_key.copy_from_slice(&key_vec);

    let plain = decrypt_with_key(&shared_key, &packet.nonce_b64, &packet.ciphertext_b64)
        .map_err(|_| (401, "同步数据包验签失败".to_owned()))?;
    let inbound: LanSyncBundle =
        serde_json::from_slice(&plain).map_err(|_| (400, "同步载荷解析失败".to_owned()))?;

    let _ = apply_sync_bundle(db, vault, &peer, inbound);
    let _ = db.touch_paired_peer_seen(&peer.device_id);

    let outbound = export_sync_bundle(db, vault, &peer)
        .map_err(|_| (500, "导出同步数据失败".to_owned()))?;
    let out_bytes = serde_json::to_vec(&outbound).map_err(|_| (500, "序列化失败".to_owned()))?;
    let (nonce_b64, ciphertext_b64) =
        encrypt_with_key(&shared_key, &out_bytes).map_err(|_| (500, "加密响应失败".to_owned()))?;

    let reply = EncryptedSyncPacket {
        sender_device_id: local_device_id.to_owned(),
        nonce_b64,
        ciphertext_b64,
    };
    serde_json::to_string(&reply).map_err(|_| (500, "序列化响应失败".to_owned()))
}
