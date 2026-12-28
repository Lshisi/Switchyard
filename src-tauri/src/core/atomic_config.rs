use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::Utc;
use sha2::{Digest, Sha256};
use toml_edit::{value, DocumentMut, Item, Table};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::models::ConfigBackupRecord;

/// Writes bytes atomically via a same-directory temp file + fsync + rename,
/// applying 0600 permissions on Unix for private files (vault envelopes, keys, backups).
pub fn write_private_atomic(target: &Path, data: &[u8]) -> AppResult<()> {
    write_atomic_impl(target, data, true)
}

/// Writes configuration bytes atomically via a same-directory temp file + fsync + rename.
pub fn write_config_atomic(target: &Path, data: &[u8]) -> AppResult<()> {
    write_atomic_impl(target, data, false)
}

fn write_atomic_impl(target: &Path, data: &[u8], private_mode: bool) -> AppResult<()> {
    let parent = target
        .parent()
        .ok_or_else(|| AppError::InvalidInput("目标路径缺少父目录".to_owned()))?;
    fs::create_dir_all(parent)?;

    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| AppError::InvalidInput("目标文件名无效".to_owned()))?;
    let tmp_path = parent.join(format!(".{file_name}.{}.tmp", Uuid::new_v4()));

    let write_result = (|| -> AppResult<()> {
        let mut opts = OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        if private_mode {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }

        let mut file = opts.open(&tmp_path)?;
        file.write_all(data)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    #[cfg(unix)]
    if private_mode {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(target, fs::Permissions::from_mode(0o600));
    }

    Ok(())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Snapshots an existing external config file into `<app_data>/backups/` before mutation.
pub fn create_config_backup(
    app_data_dir: &Path,
    platform: &str,
    instance_id: &str,
    target_path: &Path,
    reason: &str,
) -> AppResult<ConfigBackupRecord> {
    let backups_dir = app_data_dir.join("backups");
    fs::create_dir_all(&backups_dir)?;

    let original_bytes = if target_path.is_file() {
        fs::read(target_path)?
    } else {
        Vec::new()
    };

    let id = Uuid::new_v4().to_string();
    let backup_path: PathBuf = backups_dir.join(format!("{id}.bak"));
    write_private_atomic(&backup_path, &original_bytes)?;

    Ok(ConfigBackupRecord {
        id,
        platform: platform.to_owned(),
        instance_id: instance_id.to_owned(),
        target_path: target_path.display().to_string(),
        backup_path: backup_path.display().to_string(),
        before_sha256: sha256_hex(&original_bytes),
        reason: reason.to_owned(),
        restored_at: None,
        created_at: Utc::now().to_rfc3339(),
    })
}

/// Atomically restores a previously captured backup snapshot back onto its target path.
pub fn restore_config_backup(record: &ConfigBackupRecord) -> AppResult<()> {
    let backup_path = Path::new(&record.backup_path);
    if !backup_path.is_file() {
        return Err(AppError::NotFound("备份文件不存在".to_owned()));
    }
    let bytes = fs::read(backup_path)?;
    write_config_atomic(Path::new(&record.target_path), &bytes)
}

/// Losslessly edits a Codex `config.toml` document to switch back to official ChatGPT direct mode.
/// Preserves all comments, formatting, and unmanaged tables/keys.
pub fn render_codex_official_toml(existing_toml: &str) -> AppResult<String> {
    let mut doc = existing_toml.parse::<DocumentMut>()?;
    let root = doc.as_table_mut();
    root.remove("model_provider");
    root.remove("openai_base_url");
    root.remove("forced_login_method");
    root.remove("model_catalog_json");
    // Strip routed relay model slugs (e.g. `sadai/gpt-6.3-astra`) so official ChatGPT mode
    // never sends an invalid prefixed slug to OpenAI.
    if root
        .get("model")
        .and_then(Item::as_str)
        .is_some_and(|m| m.contains('/'))
    {
        root.remove("model");
    }
    Ok(doc.to_string())
}

/// Losslessly updates `model_catalog_json` (and optional default `model`) in Codex `config.toml`
/// without altering active `model_provider` or unrelated user tables.
pub fn render_codex_catalog_patch(
    existing_toml: &str,
    catalog_json_path: &str,
    default_model: Option<&str>,
) -> AppResult<String> {
    let mut doc = existing_toml.parse::<DocumentMut>()?;
    let root = doc.as_table_mut();
    root.insert("model_catalog_json", value(catalog_json_path));
    if let Some(m) = default_model.map(str::trim).filter(|s| !s.is_empty()) {
        root.insert("model", value(m));
    }
    Ok(doc.to_string())
}

/// Parameters for applying a single relay provider direct configuration onto Codex `config.toml`.
pub struct CodexProviderPatch<'a> {
    pub provider_slug: &'a str,
    pub provider_name: &'a str,
    pub base_url: &'a str,
    pub wire_api: &'a str,
    pub model_id: &'a str,
    pub catalog_json_path: Option<&'a str>,
    pub bearer_token: Option<&'a str>,
}

/// Losslessly edits a Codex `config.toml` document to switch to a single relay provider direct mode.
/// Preserves user comments and unrelated configuration tables.
pub fn render_codex_provider_toml(
    existing_toml: &str,
    patch: &CodexProviderPatch<'_>,
) -> AppResult<String> {
    let mut doc = existing_toml.parse::<DocumentMut>()?;
    let root = doc.as_table_mut();

    root.insert("model_provider", value(patch.provider_slug));
    root.insert("model", value(patch.model_id));
    root.remove("openai_base_url");
    root.remove("forced_login_method");

    if let Some(catalog) = patch.catalog_json_path {
        root.insert("model_catalog_json", value(catalog));
    } else {
        root.remove("model_catalog_json");
    }

    if !root.contains_key("model_providers") {
        let mut providers_tbl = Table::new();
        providers_tbl.set_implicit(true);
        root.insert("model_providers", Item::Table(providers_tbl));
    }

    if let Some(providers_table) = root
        .get_mut("model_providers")
        .and_then(Item::as_table_mut)
    {
        let mut entry = Table::new();
        entry.insert("name", value(patch.provider_name));
        entry.insert("base_url", value(patch.base_url));
        entry.insert("wire_api", value(patch.wire_api));
        entry.insert("requires_openai_auth", value(false));
        if let Some(token) = patch.bearer_token.filter(|t| !t.trim().is_empty()) {
            entry.insert("experimental_bearer_token", value(token));
        }
        providers_table.insert(patch.provider_slug, Item::Table(entry));

        // Keep legacy `[model_providers.switchyard_gateway]` in sync if present from v0.1.x so
        // any unmigrated/locked legacy thread still points at the active local gateway port/token.
        if patch.provider_slug == "swyard" {
            if let Some(legacy_tbl) = providers_table
                .get_mut("switchyard_gateway")
                .and_then(Item::as_table_mut)
            {
                legacy_tbl.insert("base_url", value(patch.base_url));
                legacy_tbl.insert("wire_api", value(patch.wire_api));
                legacy_tbl.insert("requires_openai_auth", value(false));
                if let Some(token) = patch.bearer_token.filter(|t| !t.trim().is_empty()) {
                    legacy_tbl.insert("experimental_bearer_token", value(token));
                }
            }
        }
    }

    Ok(doc.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_switch_should_preserve_comments_and_unmanaged_tables() {
        let original = r#"# User personal Codex config
approval_policy = "on-request"

[mcp_servers.local]
command = "npx"
args = ["-y", "example-mcp"]
"#;

        let relay_toml = render_codex_provider_toml(
            original,
            &CodexProviderPatch {
                provider_slug: "switchyard_relay",
                provider_name: "My Relay",
                base_url: "https://relay.example.test/v1",
                wire_api: "responses",
                model_id: "sadai/gpt-5.3-codex",
                catalog_json_path: Some("/tmp/catalog.json"),
                bearer_token: None,
            },
        )
        .unwrap();

        assert!(relay_toml.contains("# User personal Codex config"));
        assert!(relay_toml.contains("approval_policy = \"on-request\""));
        assert!(relay_toml.contains("[mcp_servers.local]"));
        assert!(relay_toml.contains("model_provider = \"switchyard_relay\""));

        let restored_official = render_codex_official_toml(&relay_toml).unwrap();
        assert!(restored_official.contains("# User personal Codex config"));
        assert!(restored_official.contains("[mcp_servers.local]"));
        assert!(!restored_official.contains("model_provider = \"switchyard_relay\""));
        assert!(!restored_official.contains("model_catalog_json"));
        assert!(!restored_official.contains("sadai/gpt-5.3-codex"));
    }

    #[test]
    fn backup_and_restore_should_recover_exact_original_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.toml");
        let original = b"# keep me\nmodel = \"gpt-5\"\n";
        write_config_atomic(&target, original).unwrap();

        let backup =
            create_config_backup(dir.path(), "codex", "default", &target, "test switch").unwrap();
        write_config_atomic(&target, b"mutated = true\n").unwrap();
        assert_ne!(fs::read(&target).unwrap(), original);

        restore_config_backup(&backup).unwrap();
        assert_eq!(fs::read(&target).unwrap(), original);
    }
}
