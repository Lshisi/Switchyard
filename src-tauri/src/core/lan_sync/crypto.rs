//! AES-256-GCM encryption and 6-digit pairing key derivation for Switchyard LAN sync.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chrono::{DateTime, Utc};
use rand::RngCore;
use sha2::{Digest, Sha256};

use crate::error::{AppError, AppResult};

const PAIRING_TTL_SECS: i64 = 5 * 60;

pub fn generate_6digit_code() -> (String, DateTime<Utc>) {
    let mut bytes = [0u8; 4];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let num = u32::from_be_bytes(bytes) % 1_000_000;
    let code = format!("{num:06}");
    let expires = Utc::now() + chrono::Duration::seconds(PAIRING_TTL_SECS);
    (code, expires)
}

pub fn peer_vault_key_ref(device_id: &str) -> String {
    let clean: String = device_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(32)
        .collect();
    format!("lan_peer_{clean}")
}

pub(super) fn derive_pairing_key(code: &str, salt: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"switchyard-lan-pair-v1:");
    hasher.update(code.trim().as_bytes());
    hasher.update(b":");
    hasher.update(salt);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

pub fn encrypt_with_key(key: &[u8; 32], plaintext: &[u8]) -> AppResult<(String, String)> {
    let mut nonce_bytes = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|_| AppError::Vault("初始化局域网加密器失败".to_owned()))?;
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce_bytes), plaintext)
        .map_err(|_| AppError::Vault("加密局域网同步载荷失败".to_owned()))?;
    Ok((B64.encode(nonce_bytes), B64.encode(ciphertext)))
}

pub fn decrypt_with_key(
    key: &[u8; 32],
    nonce_b64: &str,
    ciphertext_b64: &str,
) -> AppResult<Vec<u8>> {
    let nonce_bytes = B64
        .decode(nonce_b64)
        .map_err(|_| AppError::Vault("同步包随机数格式无效".to_owned()))?;
    if nonce_bytes.len() != 12 {
        return Err(AppError::Vault("同步包随机数长度无效".to_owned()));
    }
    let ciphertext = B64
        .decode(ciphertext_b64)
        .map_err(|_| AppError::Vault("同步包密文格式无效".to_owned()))?;
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|_| AppError::Vault("初始化局域网解密器失败".to_owned()))?;
    cipher
        .decrypt(Nonce::from_slice(&nonce_bytes), ciphertext.as_slice())
        .map_err(|_| AppError::Vault("局域网数据包解密或配对码校验失败".to_owned()))
}
