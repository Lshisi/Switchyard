//! End-to-end encrypted LAN pairing and tiered sync package.
//!
//! Sub-modules:
//! - [`network`]: LAN interface enumeration, TUN/virtual filtering, ranking, and address parsing
//! - [`crypto`]: AES-256-GCM helpers and 6-digit pairing key derivation
//! - [`bundle`]: Tiered bundle export & deduplicated merge into local DB + Vault
//! - [`transport`]: Direct HTTP/1.1 client & server handlers (bypassing proxies)

mod bundle;
mod crypto;
mod network;
mod transport;

use std::sync::Mutex;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::adapters::codex::auth_store::CodexCredentialBlob;
use crate::models::{AccountSecretNote, PlatformKind};

pub use bundle::{apply_sync_bundle, export_sync_bundle};
pub use crypto::{decrypt_with_key, encrypt_with_key, generate_6digit_code, peer_vault_key_ref};
pub use network::{
    detect_lan_ipv4, detect_lan_ipv4_candidates, is_tun_fake_ip, local_device_name,
    normalize_peer_addr,
};
pub use transport::{
    client_exchange_sync_bundle, client_pair_with_peer, handle_server_pair, handle_server_sync,
    run_lan_server,
};

pub const DEFAULT_LAN_PORT: u16 = 38_420;
pub const LAN_PEER_KEY_KIND: &str = "lan_peer_shared_key";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanAddressCandidate {
    pub address: String,
    pub interface_name: String,
    pub is_virtual: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanSyncStatus {
    pub running: bool,
    pub device_id: String,
    pub device_name: String,
    pub local_address: String,
    pub candidate_addresses: Vec<LanAddressCandidate>,
    pub port: u16,
    pub active_pairing_code: Option<String>,
    pub pairing_expires_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ActivePairingWindow {
    pub code: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Default)]
pub struct LanSyncRuntime {
    pub server_stop: Mutex<Option<watch::Sender<bool>>>,
    pub listening_port: Mutex<Option<u16>>,
    pub active_pairing: Mutex<Option<ActivePairingWindow>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanSyncBundle {
    pub sender_device_name: String,
    pub active_codex_identity: Option<String>,
    pub providers: Vec<SyncedProviderItem>,
    pub accounts: Vec<SyncedAccountItem>,
    pub generated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncedProviderItem {
    pub name: String,
    pub protocol: String,
    pub wire_api: String,
    pub base_url: String,
    pub api_key: Option<String>,
    pub models: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncedAccountItem {
    pub platform: PlatformKind,
    pub email: String,
    pub plan_type: Option<String>,
    pub note: Option<String>,
    pub secret_note: Option<AccountSecretNote>,
    /// Populated ONLY for Codex when `sync_codex_oauth` is explicitly enabled; never sent for Antigravity.
    pub codex_oauth: Option<CodexCredentialBlob>,
    pub token_generation: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanSyncApplyReport {
    pub peer_name: String,
    pub imported_providers: usize,
    pub imported_accounts: usize,
    pub updated_notes: usize,
    pub updated_codex_oauth: usize,
    pub peer_active_codex: Option<String>,
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::network::{rank_lan_interfaces, RawLanInterface};
    use super::*;
    use crate::core::db::Database;
    use crate::core::vault::LocalVault;
    use crate::models::{CreateAccountRequest, CreateProviderRequest, PairedPeerSummary};

    #[test]
    fn lan_e2e_pairing_and_tiered_sync_should_encrypt_and_exclude_antigravity_session() {
        let dir_a = tempfile::tempdir().unwrap();
        let db_a = Database::open(&dir_a.path().join("a.sqlite")).unwrap();
        let vault_a = LocalVault::open(dir_a.path(), false).unwrap();

        let dir_b = tempfile::tempdir().unwrap();
        let db_b = Database::open(&dir_b.path().join("b.sqlite")).unwrap();
        let vault_b = LocalVault::open(dir_b.path(), false).unwrap();

        let prv_ref = "prv_key_demo";
        vault_a
            .seal(prv_ref, "provider_api_key", &"sk-lan-secret")
            .unwrap();
        db_a.create_provider(
            &CreateProviderRequest {
                name: "LAN Relay".to_owned(),
                protocol: "openai".to_owned(),
                wire_api: "responses".to_owned(),
                base_url: "https://lan.example.test/v1".to_owned(),
                api_key: None,
                models: None,
                model_configs: None,
            },
            Some(prv_ref),
        )
        .unwrap();

        let acc = db_a
            .create_account(&CreateAccountRequest {
                platform: PlatformKind::AntigravityDesktop,
                email: "agy@example.test".to_owned(),
                display_name: None,
                plan_type: Some("AI Pro".to_owned()),
                note: Some("桌面号".to_owned()),
            })
            .unwrap();
        let (_, secret_ref) = db_a.get_account_note_meta(&acc.id).unwrap();
        vault_a
            .seal(
                &secret_ref,
                "account_secret_note",
                &AccountSecretNote {
                    account_password: Some("Pass123!".to_owned()),
                    two_factor_secret: Some("JBSWY3DPEHPK3PXP".to_owned()),
                    ..AccountSecretNote::default()
                },
            )
            .unwrap();
        db_a.update_account_note_summary(&acc.id, Some("桌面号"), &secret_ref, true, true, true)
            .unwrap();

        let peer = PairedPeerSummary {
            device_id: "peer-b".to_owned(),
            device_name: "MacBook-B".to_owned(),
            os: "macos".to_owned(),
            last_addr: None,
            sync_providers: true,
            sync_secret_notes: true,
            sync_codex_oauth: false,
            role: "follower".to_owned(),
            last_seen_at: None,
        };

        let bundle = export_sync_bundle(&db_a, &vault_a, &peer).unwrap();
        assert_eq!(bundle.providers.len(), 1);
        assert_eq!(bundle.accounts.len(), 1);
        assert!(bundle.accounts[0].codex_oauth.is_none());

        let report = apply_sync_bundle(&db_b, &vault_b, &peer, bundle).unwrap();
        assert_eq!(report.imported_providers, 1);
        assert_eq!(report.imported_accounts, 1);
        assert_eq!(report.updated_notes, 1);

        let b_accounts = db_b.list_accounts().unwrap();
        assert!(b_accounts[0].has_password);
        assert!(b_accounts[0].has_2fa);
    }

    #[test]
    fn rank_lan_interfaces_should_exclude_clash_tun_and_prefer_physical_lan() {
        let ranked = rank_lan_interfaces(vec![
            RawLanInterface {
                ip: Ipv4Addr::new(198, 18, 0, 1),
                interface_name: "utun4".to_owned(),
                description: "Mihomo TUN".to_owned(),
                is_point_to_point: true,
                is_virtual_type: true,
                is_physical_type: false,
                has_gateway: true,
            },
            RawLanInterface {
                ip: Ipv4Addr::new(172, 24, 160, 1),
                interface_name: "vEthernet (WSL)".to_owned(),
                description: "Hyper-V Virtual Ethernet Adapter".to_owned(),
                is_point_to_point: false,
                is_virtual_type: false,
                is_physical_type: true,
                has_gateway: false,
            },
            RawLanInterface {
                ip: Ipv4Addr::new(100, 92, 10, 5),
                interface_name: "utun5".to_owned(),
                description: "Tailscale".to_owned(),
                is_point_to_point: true,
                is_virtual_type: true,
                is_physical_type: false,
                has_gateway: false,
            },
            RawLanInterface {
                ip: Ipv4Addr::new(192, 168, 31, 88),
                interface_name: "WLAN".to_owned(),
                description: "Intel(R) Wi-Fi 6E AX211".to_owned(),
                is_point_to_point: false,
                is_virtual_type: false,
                is_physical_type: true,
                has_gateway: true,
            },
            RawLanInterface {
                ip: Ipv4Addr::new(169, 254, 10, 2),
                interface_name: "en3".to_owned(),
                description: String::new(),
                is_point_to_point: false,
                is_virtual_type: false,
                is_physical_type: true,
                has_gateway: false,
            },
        ]);

        assert!(ranked.iter().all(|c| c.address != "198.18.0.1"));
        assert!(ranked.iter().all(|c| c.address != "169.254.10.2"));
        assert_eq!(ranked[0].address, "192.168.31.88");
        assert!(!ranked[0].is_virtual);
        assert!(ranked
            .iter()
            .any(|c| c.address == "100.92.10.5" && c.is_virtual));
    }

    #[test]
    fn normalize_peer_addr_should_append_default_port_and_reject_tun_ip() {
        assert_eq!(
            normalize_peer_addr("192.168.1.10").unwrap(),
            "192.168.1.10:38420"
        );
        assert_eq!(
            normalize_peer_addr("http://192.168.1.10：38420/").unwrap(),
            "192.168.1.10:38420"
        );
        assert!(normalize_peer_addr("198.18.0.1:38420").is_err());
        assert!(normalize_peer_addr("198.19.12.3").is_err());
    }

    #[test]
    fn detect_lan_ipv4_should_never_return_tun_fake_ip() {
        let detected = detect_lan_ipv4();
        let candidates = detect_lan_ipv4_candidates();
        assert!(!detected.starts_with("198.18."));
        assert!(!detected.starts_with("198.19."));
        assert!(candidates
            .iter()
            .all(|c| !c.address.starts_with("198.18.") && !c.address.starts_with("198.19.")));
    }
}
