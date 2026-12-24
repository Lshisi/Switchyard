use std::fs;
use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chrono::Utc;
use rand::RngCore;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::core::atomic_config::write_private_atomic;
use crate::error::{AppError, AppResult};
use crate::models::VaultStatus;

const KEYRING_SERVICE: &str = "Switchyard";
const KEYRING_ACCOUNT: &str = "vault-master-key-v1";
const MASTER_KEY_FILE: &str = "vault.key";
const ENVELOPE_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SecureEnvelope {
    version: u32,
    kind: String,
    nonce_b64: String,
    ciphertext_b64: String,
    encrypted_at: String,
}

/// Local AES-256-GCM envelope vault.
/// Keeps at most ONE 32-byte Master Key in OS keyring (avoiding Windows 2560-byte
/// Credential Manager limits and macOS per-item Keychain prompt storms), with a
/// 0600 local keyfile fallback when OS keyring is unavailable or disabled.
pub struct LocalVault {
    vault_dir: PathBuf,
    master_key: [u8; 32],
    key_backend: String,
}

impl LocalVault {
    pub fn open(app_data_dir: &Path, prefer_os_keyring: bool) -> AppResult<Self> {
        let vault_dir = app_data_dir.join("vault");
        fs::create_dir_all(&vault_dir)?;

        let (master_key, key_backend) = load_or_create_master_key(app_data_dir, prefer_os_keyring)?;
        Ok(Self {
            vault_dir,
            master_key,
            key_backend,
        })
    }

    pub fn status(&self) -> VaultStatus {
        VaultStatus {
            unlocked: true,
            key_backend: self.key_backend.clone(),
            vault_dir: self.vault_dir.display().to_string(),
        }
    }

    pub fn seal<T: Serialize>(&self, secret_ref: &str, kind: &str, value: &T) -> AppResult<()> {
        validate_secret_ref(secret_ref)?;
        let plaintext = serde_json::to_vec(value)?;

        let mut nonce_bytes = [0u8; 12];
        rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);

        let cipher = Aes256Gcm::new_from_slice(&self.master_key)
            .map_err(|_| AppError::Vault("初始化 AES-256-GCM 密库失败".to_owned()))?;
        let ciphertext = cipher
            .encrypt(Nonce::from_slice(&nonce_bytes), plaintext.as_slice())
            .map_err(|_| AppError::Vault("加密密库条目失败".to_owned()))?;

        let envelope = SecureEnvelope {
            version: ENVELOPE_VERSION,
            kind: kind.to_owned(),
            nonce_b64: B64.encode(nonce_bytes),
            ciphertext_b64: B64.encode(ciphertext),
            encrypted_at: Utc::now().to_rfc3339(),
        };
        let encoded = serde_json::to_vec_pretty(&envelope)?;
        write_private_atomic(&self.entry_path(secret_ref), &encoded)
    }

    pub fn unseal<T: DeserializeOwned>(&self, secret_ref: &str, expected_kind: &str) -> AppResult<Option<T>> {
        validate_secret_ref(secret_ref)?;
        let path = self.entry_path(secret_ref);
        if !path.is_file() {
            return Ok(None);
        }

        let raw = fs::read(&path)?;
        let envelope: SecureEnvelope = serde_json::from_slice(&raw)?;
        if envelope.version != ENVELOPE_VERSION || envelope.kind != expected_kind {
            return Err(AppError::Vault("密库信封版本或类型不匹配".to_owned()));
        }

        let nonce_bytes = B64
            .decode(&envelope.nonce_b64)
            .map_err(|_| AppError::Vault("密库随机数格式无效".to_owned()))?;
        if nonce_bytes.len() != 12 {
            return Err(AppError::Vault("密库随机数长度无效".to_owned()));
        }
        let ciphertext = B64
            .decode(&envelope.ciphertext_b64)
            .map_err(|_| AppError::Vault("密库密文格式无效".to_owned()))?;

        let cipher = Aes256Gcm::new_from_slice(&self.master_key)
            .map_err(|_| AppError::Vault("初始化 AES-256-GCM 解密器失败".to_owned()))?;
        let plaintext = cipher
            .decrypt(Nonce::from_slice(&nonce_bytes), ciphertext.as_slice())
            .map_err(|_| AppError::Vault("密库解密校验失败，密钥不匹配或文件被篡改".to_owned()))?;

        let parsed: T = serde_json::from_slice(&plaintext)?;
        Ok(Some(parsed))
    }

    pub fn delete(&self, secret_ref: &str) -> AppResult<()> {
        validate_secret_ref(secret_ref)?;
        let path = self.entry_path(secret_ref);
        if path.is_file() {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    fn entry_path(&self, secret_ref: &str) -> PathBuf {
        self.vault_dir.join(format!("{secret_ref}.enc.json"))
    }
}

fn validate_secret_ref(secret_ref: &str) -> AppResult<()> {
    if secret_ref.is_empty()
        || secret_ref.len() > 96
        || !secret_ref
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(AppError::InvalidInput("密库引用标识格式无效".to_owned()));
    }
    Ok(())
}

fn has_existing_vault_envelopes(app_data_dir: &Path) -> bool {
    let vault_dir = app_data_dir.join("vault");
    let Ok(entries) = fs::read_dir(vault_dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        e.path()
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.ends_with(".enc.json"))
    })
}

fn load_or_create_master_key(
    app_data_dir: &Path,
    prefer_os_keyring: bool,
) -> AppResult<([u8; 32], String)> {
    let key_file_path = app_data_dir.join(MASTER_KEY_FILE);

    // 1. Always prefer local 0600 keyfile when already present (zero OS Keychain prompts
    //    across app rebuilds / updates on macOS, matching cockpit-tools & magpie).
    if key_file_path.is_file() {
        let key = read_key_file(&key_file_path)?;
        return Ok((key, "local_keyfile_0600".to_owned()));
    }

    // 2. Seamless one-time migration for upgrades from v0.1.0 that stored the master key
    //    in OS Keychain: read it once, persist to 0600 `vault.key`, and never trigger
    //    macOS Keychain prompts again on future launches/updates.
    let has_envelopes = has_existing_vault_envelopes(app_data_dir);
    let should_try_legacy_keyring =
        has_envelopes || (cfg!(not(target_os = "macos")) && prefer_os_keyring);
    if should_try_legacy_keyring {
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT) {
            match entry.get_password() {
                Ok(b64) => {
                    if let Ok(key) = decode_master_key(&b64) {
                        write_private_atomic(&key_file_path, B64.encode(key).as_bytes())?;
                        let _ = entry.delete_credential();
                        return Ok((key, "local_keyfile_0600".to_owned()));
                    }
                }
                Err(keyring::Error::NoEntry) => {}
                Err(_) if has_envelopes => {
                    return Err(AppError::Vault(
                        "检测到旧版密库主密钥位于系统钥匙串，请在系统弹窗中点击一次「允许」完成本地迁移（迁移后不再弹窗）".to_owned(),
                    ));
                }
                Err(_) => {}
            }
        }
    }

    // 3. Fresh install: create 0600 local master key directly without touching OS Keychain.
    let key = generate_key();
    let encoded = B64.encode(key);
    write_private_atomic(&key_file_path, encoded.as_bytes())?;
    Ok((key, "local_keyfile_0600".to_owned()))
}

fn generate_key() -> [u8; 32] {
    let mut key = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut key);
    key
}

fn read_key_file(path: &Path) -> AppResult<[u8; 32]> {
    let content = fs::read_to_string(path)?;
    decode_master_key(content.trim())
}

fn decode_master_key(b64: &str) -> AppResult<[u8; 32]> {
    let bytes = B64
        .decode(b64)
        .map_err(|_| AppError::Vault("主密钥编码格式无效".to_owned()))?;
    if bytes.len() != 32 {
        return Err(AppError::Vault("主密钥长度必须为 32 字节".to_owned()));
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::AccountSecretNote;

    #[test]
    fn vault_should_encrypt_and_decrypt_secret_note_without_plaintext_leak() {
        let dir = tempfile::tempdir().unwrap();
        let vault = LocalVault::open(dir.path(), false).unwrap();

        let note = AccountSecretNote {
            account_password: Some("SuperSecretPass!99".to_owned()),
            two_factor_secret: Some("JBSWY3DPEHPK3PXP".to_owned()),
            mail_url: Some("https://mail.example.test/inbox".to_owned()),
            phone_number: Some("+1-415-555-0100".to_owned()),
            aux_email: Some("recovery@example.test".to_owned()),
            updated_at: Some("2026-12-24T00:00:00Z".to_owned()),
        };

        vault.seal("acct_note_1", "account_secret_note", &note).unwrap();

        let raw_on_disk = fs::read_to_string(dir.path().join("vault/acct_note_1.enc.json")).unwrap();
        assert!(!raw_on_disk.contains("SuperSecretPass"));
        assert!(!raw_on_disk.contains("JBSWY3DPEHPK3PXP"));

        let restored: AccountSecretNote = vault
            .unseal("acct_note_1", "account_secret_note")
            .unwrap()
            .unwrap();
        assert_eq!(restored, note);
    }

    #[test]
    fn vault_should_reject_wrong_envelope_kind() {
        let dir = tempfile::tempdir().unwrap();
        let vault = LocalVault::open(dir.path(), false).unwrap();
        vault.seal("ref_1", "provider_key", &"sk-test-key").unwrap();

        let err = vault
            .unseal::<String>("ref_1", "account_secret_note")
            .unwrap_err();
        assert!(matches!(err, AppError::Vault(_)));
    }
}
