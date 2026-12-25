//! Tiered export and deduplicated merge of LAN sync bundles.

use chrono::Utc;
use uuid::Uuid;

use crate::adapters::codex::auth_store::{
    default_codex_home, detect_codex_active_mode, CodexActiveMode, CodexCredentialBlob,
    CODEX_VAULT_CREDENTIAL_KIND,
};
use crate::core::db::Database;
use crate::core::vault::LocalVault;
use crate::error::AppResult;
use crate::models::{
    AccountSecretNote, CreateAccountRequest, CreateProviderRequest, PairedPeerSummary,
    PlatformKind,
};

use super::network::local_device_name;
use super::{LanSyncApplyReport, LanSyncBundle, SyncedAccountItem, SyncedProviderItem};

/// Exports a tiered local sync bundle according to the peer's policy flags.
pub fn export_sync_bundle(
    db: &Database,
    vault: &LocalVault,
    peer: &PairedPeerSummary,
) -> AppResult<LanSyncBundle> {
    let mut bundle = LanSyncBundle {
        sender_device_name: local_device_name(),
        active_codex_identity: match detect_codex_active_mode(&default_codex_home()) {
            CodexActiveMode::Official {
                canonical_identity, ..
            } => canonical_identity,
            _ => None,
        },
        providers: Vec::new(),
        accounts: Vec::new(),
        generated_at: Utc::now().to_rfc3339(),
    };

    if peer.sync_providers {
        let all_models = db.list_models()?;
        for p in db.list_providers()? {
            let (_, cred_ref) = db.get_provider_with_cred_ref(&p.id)?;
            let api_key = match cred_ref {
                Some(ref r) => vault.unseal::<String>(r, "provider_api_key")?,
                None => None,
            };
            let models: Vec<String> = all_models
                .iter()
                .filter(|m| m.source_type == "provider" && m.source_id == p.id)
                .map(|m| m.model_id.clone())
                .collect();
            bundle.providers.push(SyncedProviderItem {
                name: p.name,
                protocol: p.protocol,
                wire_api: p.wire_api,
                base_url: p.base_url,
                api_key,
                models,
            });
        }
    }

    if peer.sync_secret_notes || peer.sync_codex_oauth {
        for acc in db.list_accounts()? {
            let secret_note = if peer.sync_secret_notes {
                let (_, secret_ref) = db.get_account_note_meta(&acc.id)?;
                vault.unseal::<AccountSecretNote>(&secret_ref, "account_secret_note")?
            } else {
                None
            };

            // Antigravity Desktop native sessions are NEVER copied cross-machine to protect against Google risk controls.
            let codex_oauth = if peer.sync_codex_oauth && acc.platform == PlatformKind::Codex {
                let (_, cred_ref) = db.get_account_credential_meta(&acc.id)?;
                match cred_ref {
                    Some(ref r) => {
                        vault.unseal::<CodexCredentialBlob>(r, CODEX_VAULT_CREDENTIAL_KIND)?
                    }
                    None => None,
                }
            } else {
                None
            };

            bundle.accounts.push(SyncedAccountItem {
                platform: acc.platform,
                email: acc.email,
                plan_type: acc.plan_type,
                note: acc.note,
                secret_note,
                codex_oauth,
                token_generation: acc.token_generation,
            });
        }
    }

    Ok(bundle)
}

/// Applies a verified, decrypted LAN sync bundle into local SQLite & Vault with deduplication
/// and token-generation monotonicity protection.
pub fn apply_sync_bundle(
    db: &Database,
    vault: &LocalVault,
    peer: &PairedPeerSummary,
    bundle: LanSyncBundle,
) -> AppResult<LanSyncApplyReport> {
    let mut imported_providers = 0;
    let mut imported_accounts = 0;
    let mut updated_notes = 0;
    let mut updated_codex_oauth = 0;

    if peer.sync_providers {
        let existing_providers = db.list_providers()?;
        for item in bundle.providers {
            if let Some(found) = existing_providers
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(&item.name))
            {
                if !item.models.is_empty() {
                    let _ = db.upsert_provider_models(&found.id, &item.models);
                }
                continue;
            }
            let cred_ref = if let Some(ref key) = item.api_key {
                let r = format!("prv_key_{}", Uuid::new_v4().simple());
                vault.seal(&r, "provider_api_key", key)?;
                Some(r)
            } else {
                None
            };
            let created = db.create_provider(
                &CreateProviderRequest {
                    name: item.name,
                    protocol: item.protocol,
                    wire_api: item.wire_api,
                    base_url: item.base_url,
                    api_key: None,
                    models: None,
                    model_configs: None,
                },
                cred_ref.as_deref(),
            )?;
            if !item.models.is_empty() {
                let _ = db.upsert_provider_models(&created.id, &item.models);
            }
            imported_providers += 1;
        }
    }

    if peer.sync_secret_notes || peer.sync_codex_oauth {
        let existing_accounts = db.list_accounts()?;
        for item in bundle.accounts {
            let canonical = item.email.trim().to_ascii_lowercase();
            let existing = existing_accounts
                .iter()
                .find(|a| a.platform == item.platform && a.canonical_identity == canonical);

            let (account_id, local_gen) = if let Some(found) = existing {
                (found.id.clone(), found.token_generation)
            } else {
                let created = db.create_account(&CreateAccountRequest {
                    platform: item.platform,
                    email: item.email.clone(),
                    display_name: None,
                    plan_type: item.plan_type.clone(),
                    note: item.note.clone(),
                })?;
                imported_accounts += 1;
                (created.id, 0)
            };

            if peer.sync_secret_notes {
                if let Some(secret) = item.secret_note {
                    let mut clean = secret.normalized();
                    if clean.has_any_sensitive() {
                        let (existing_note, secret_ref) = db.get_account_note_meta(&account_id)?;
                        clean.updated_at = Some(Utc::now().to_rfc3339());
                        vault.seal(&secret_ref, "account_secret_note", &clean)?;
                        let merged_note = item.note.clone().or(existing_note);
                        db.update_account_note_summary(
                            &account_id,
                            merged_note.as_deref(),
                            &secret_ref,
                            clean.has_password(),
                            clean.has_2fa(),
                            clean.has_any_sensitive(),
                        )?;
                        updated_notes += 1;
                    }
                }
            }

            if peer.sync_codex_oauth && item.platform == PlatformKind::Codex {
                if let Some(blob) = item.codex_oauth {
                    if item.token_generation >= local_gen {
                        let (_, cred_ref) = db.upsert_oauth_account(
                            PlatformKind::Codex,
                            &item.email,
                            item.plan_type.as_deref(),
                        )?;
                        vault.seal(&cred_ref, CODEX_VAULT_CREDENTIAL_KIND, &blob)?;
                        updated_codex_oauth += 1;
                    }
                }
            }
        }
    }

    Ok(LanSyncApplyReport {
        peer_name: peer.device_name.clone(),
        imported_providers,
        imported_accounts,
        updated_notes,
        updated_codex_oauth,
        peer_active_codex: bundle.active_codex_identity,
    })
}
