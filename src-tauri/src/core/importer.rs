use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::adapters::antigravity::credential::{
    AntigravityCredentialBlob, ANTIGRAVITY_VAULT_CREDENTIAL_KIND,
};
use crate::adapters::codex::auth_store::{
    extract_credential_blob, CodexAuthFile, CodexCredentialBlob, CODEX_VAULT_CREDENTIAL_KIND,
};
use crate::core::db::Database;
use crate::core::library::agents::normalize_agent_ids;
use crate::core::library::skills::{find_skill_md, store_skill_in_library};
use crate::core::library::store::CreateSkillRecord;
use crate::core::library::{validate_resource_name, SaveMcpServerRequest};
use crate::core::vault::LocalVault;
use crate::error::{AppError, AppResult};
use crate::models::{
    AccountSecretNote, CreateAccountRequest, CreateProviderRequest, PlatformKind,
    ProviderModelInput,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreviewItem {
    pub item_key: String,
    pub kind: String,
    pub platform: String,
    pub name: String,
    pub action: String, // "add" | "update" | "skip" | "unreadable"
    pub detail: String,
    pub has_sensitive: bool,
}

fn provider_import_key(name: &str) -> String {
    format!("provider:{}", name.trim().to_ascii_lowercase())
}

fn account_import_key(platform: PlatformKind, email: &str) -> String {
    format!(
        "account:{}:{}",
        platform.as_str(),
        email.trim().to_ascii_lowercase()
    )
}

fn mcp_import_key(name: &str) -> String {
    format!("mcp:{}", name.trim().to_ascii_lowercase())
}

fn skill_import_key(name: &str) -> String {
    format!("skill:{}", name.trim().to_ascii_lowercase())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreview {
    pub source: String,
    pub source_dir: String,
    pub items: Vec<ImportPreviewItem>,
    pub add_count: usize,
    pub update_count: usize,
    pub skip_count: usize,
    pub unreadable_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportCommitResult {
    pub imported_accounts: usize,
    pub imported_providers: usize,
    pub imported_models: usize,
    pub imported_mcp_servers: usize,
    pub imported_skills: usize,
    pub skipped: usize,
    pub unreadable: usize,
}

#[derive(Debug, Clone)]
struct ParsedMcpImport {
    name: String,
    transport: String,
    command: Option<String>,
    args: Vec<String>,
    url: Option<String>,
    env: BTreeMap<String, String>,
    headers: BTreeMap<String, String>,
    enabled: bool,
    agents: Vec<String>,
    note: Option<String>,
    startup_timeout_sec: Option<i64>,
    tool_timeout_sec: Option<i64>,
}

#[derive(Debug, Clone)]
struct ParsedSkillImport {
    name: String,
    source_dir: PathBuf,
    source_url: Option<String>,
    source_ref: Option<String>,
    source_subpath: Option<String>,
    enabled: bool,
    agents: Vec<String>,
    note: Option<String>,
}

#[derive(Debug, Clone)]
struct ParsedProviderImport {
    name: String,
    base_url: String,
    wire_api: String,
    api_key: Option<String>,
    models: Vec<String>,
    contexts: HashMap<String, i64>,
}

#[derive(Debug, Clone)]
struct ParsedAccountImport {
    platform: PlatformKind,
    email: String,
    display_name: Option<String>,
    plan_type: Option<String>,
    note: Option<String>,
    secret_note: AccountSecretNote,
    codex_oauth: Option<CodexCredentialBlob>,
    antigravity_oauth: Option<AntigravityCredentialBlob>,
    source_hint: Option<String>,
}

#[derive(Debug, Default)]
struct ParsedBundle {
    providers: Vec<ParsedProviderImport>,
    accounts: Vec<ParsedAccountImport>,
    mcp_servers: Vec<ParsedMcpImport>,
    skills: Vec<ParsedSkillImport>,
    unreadable: Vec<(String, String)>,
}

/// Suggests the default local config directory for Magpie or Cockpit Tools without reading it until confirmed.
pub fn suggested_source_dir(source: &str) -> String {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    match source {
        "magpie" => {
            let candidates = [
                home.join(".config").join("magpie"),
                dirs::config_dir()
                    .map(|d| d.join("magpie"))
                    .unwrap_or_else(|| home.join(".config").join("magpie")),
            ];
            candidates
                .iter()
                .find(|p| p.exists())
                .cloned()
                .unwrap_or_else(|| home.join(".config").join("magpie"))
                .display()
                .to_string()
        }
        "cockpit_tools" => {
            let candidates = [
                home.join(".cockpit_tools"),
                home.join(".antigravity_cockpit"),
                dirs::data_dir()
                    .map(|d| d.join("cockpit-tools"))
                    .unwrap_or_else(|| home.join(".cockpit_tools")),
            ];
            candidates
                .iter()
                .find(|p| p.exists())
                .cloned()
                .unwrap_or_else(|| home.join(".cockpit_tools"))
                .display()
                .to_string()
        }
        _ => home.display().to_string(),
    }
}

/// Read-only scan of a user-specified Magpie or Cockpit Tools directory to produce an import preview.
pub fn preview_import(db: &Database, source: &str, source_dir: &Path) -> AppResult<ImportPreview> {
    if !source_dir.exists() {
        return Err(AppError::NotFound(format!(
            "指定路径不存在: {}",
            source_dir.display()
        )));
    }

    let bundle = match source {
        "magpie" => scan_magpie_dir(source_dir)?,
        "cockpit_tools" => scan_cockpit_dir(source_dir)?,
        _ => return Err(AppError::InvalidInput("不支持的导入来源".to_owned())),
    };

    let existing_accounts = db.list_accounts()?;
    let existing_providers = db.list_providers()?;
    let existing_mcps = db.list_library_mcp_records()?;
    let existing_skills = db.list_library_skills()?;

    let mut items = Vec::new();
    let mut add_count = 0;
    let mut update_count = 0;
    let mut skip_count = 0;
    let mut unreadable_count = 0;

    for prv in &bundle.providers {
        let exists = existing_providers
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(&prv.name));
        let action = if exists {
            skip_count += 1;
            "skip"
        } else {
            add_count += 1;
            "add"
        };
        items.push(ImportPreviewItem {
            item_key: provider_import_key(&prv.name),
            kind: "provider".to_owned(),
            platform: "codex".to_owned(),
            name: prv.name.clone(),
            action: action.to_owned(),
            detail: format!(
                "{} · {} 个模型{}",
                prv.base_url,
                prv.models.len(),
                if prv.api_key.is_some() { " · 含 API Key" } else { "" }
            ),
            has_sensitive: prv.api_key.is_some(),
        });
    }

    for acc in &bundle.accounts {
        let canonical = acc.email.trim().to_ascii_lowercase();
        let existing = existing_accounts
            .iter()
            .find(|a| a.platform == acc.platform && a.canonical_identity == canonical);
        let has_oauth = acc.codex_oauth.is_some() || acc.antigravity_oauth.is_some();
        let has_sensitive = acc.secret_note.has_any_sensitive() || has_oauth;
        let can_upgrade_oauth = existing
            .is_some_and(|e| !e.has_oauth_credential && has_oauth);
        let action = match existing {
            None => {
                add_count += 1;
                "add"
            }
            Some(_) if can_upgrade_oauth || acc.note.is_some() || acc.secret_note.has_any_sensitive() => {
                update_count += 1;
                "update"
            }
            Some(_) => {
                skip_count += 1;
                "skip"
            }
        };

        let mut parts = Vec::new();
        parts.push(
            acc.plan_type
                .as_deref()
                .unwrap_or(match acc.platform {
                    PlatformKind::Codex => "Codex 账号",
                    PlatformKind::AntigravityDesktop => "Antigravity 账号",
                })
                .to_owned(),
        );
        if has_oauth {
            parts.push("含官方登录态".to_owned());
        }
        if acc.secret_note.has_any_sensitive() {
            parts.push("含密码/2FA 备注".to_owned());
        }
        if let Some(ref hint) = acc.source_hint {
            parts.push(hint.clone());
        }

        items.push(ImportPreviewItem {
            item_key: account_import_key(acc.platform, &acc.email),
            kind: "account".to_owned(),
            platform: acc.platform.as_str().to_owned(),
            name: acc.email.clone(),
            action: action.to_owned(),
            detail: parts.join(" · "),
            has_sensitive,
        });
    }

    for mcp in &bundle.mcp_servers {
        let exists = existing_mcps
            .iter()
            .any(|m| m.name.eq_ignore_ascii_case(&mcp.name));
        let action = if exists {
            skip_count += 1;
            "skip"
        } else {
            add_count += 1;
            "add"
        };
        let endpoint = if mcp.transport == "stdio" {
            let cmd = mcp.command.as_deref().unwrap_or("");
            if mcp.args.is_empty() {
                cmd.to_owned()
            } else {
                format!("{cmd} {}", mcp.args.join(" "))
            }
        } else {
            mcp.url.clone().unwrap_or_default()
        };
        let has_sensitive = !mcp.env.is_empty() || !mcp.headers.is_empty();
        items.push(ImportPreviewItem {
            item_key: mcp_import_key(&mcp.name),
            kind: "mcp".to_owned(),
            platform: "library".to_owned(),
            name: mcp.name.clone(),
            action: action.to_owned(),
            detail: format!(
                "{} · {}{}",
                mcp.transport.to_uppercase(),
                endpoint,
                if has_sensitive { " · 含环境变量/请求头" } else { "" }
            ),
            has_sensitive,
        });
    }

    for skill in &bundle.skills {
        let exists = existing_skills
            .iter()
            .any(|s| s.name.eq_ignore_ascii_case(&skill.name));
        let action = if exists {
            skip_count += 1;
            "skip"
        } else {
            add_count += 1;
            "add"
        };
        items.push(ImportPreviewItem {
            item_key: skill_import_key(&skill.name),
            kind: "skill".to_owned(),
            platform: "library".to_owned(),
            name: skill.name.clone(),
            action: action.to_owned(),
            detail: format!("技能目录 · 绑定 {} 个 Agent", skill.agents.len()),
            has_sensitive: false,
        });
    }

    for (idx, (name, reason)) in bundle.unreadable.iter().enumerate() {
        unreadable_count += 1;
        items.push(ImportPreviewItem {
            item_key: format!("unreadable:{idx}:{name}"),
            kind: "unreadable".to_owned(),
            platform: source.to_owned(),
            name: name.clone(),
            action: "unreadable".to_owned(),
            detail: reason.clone(),
            has_sensitive: false,
        });
    }

    Ok(ImportPreview {
        source: source.to_owned(),
        source_dir: source_dir.display().to_string(),
        items,
        add_count,
        update_count,
        skip_count,
        unreadable_count,
    })
}

/// Executes a user-confirmed deduplicated import into SQLite, LocalVault, and managed library storage.
/// When `selected_keys` is `Some`, only items matching those preview `item_key` values are imported.
pub fn commit_import(
    db: &Database,
    vault: &LocalVault,
    app_data_dir: &Path,
    source: &str,
    source_dir: &Path,
    selected_keys: Option<&HashSet<String>>,
) -> AppResult<ImportCommitResult> {
    let is_selected = |key: &str| match selected_keys {
        None => true,
        Some(set) => set.contains(key),
    };
    let bundle = match source {
        "magpie" => scan_magpie_dir(source_dir)?,
        "cockpit_tools" => scan_cockpit_dir(source_dir)?,
        _ => return Err(AppError::InvalidInput("不支持的导入来源".to_owned())),
    };

    let existing_accounts = db.list_accounts()?;
    let existing_providers = db.list_providers()?;
    let existing_mcps = db.list_library_mcp_records()?;
    let existing_skills = db.list_library_skills()?;

    let mut imported_providers = 0;
    let mut imported_models = 0;
    let mut imported_accounts = 0;
    let mut imported_mcp_servers = 0;
    let mut imported_skills = 0;
    let mut skipped = 0;

    for prv in bundle.providers {
        if !is_selected(&provider_import_key(&prv.name)) {
            continue;
        }
        if existing_providers
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(&prv.name))
        {
            skipped += 1;
            continue;
        }
        let cred_ref = if let Some(ref key) = prv.api_key {
            let r = format!("prv_key_{}", Uuid::new_v4().simple());
            vault.seal(&r, "provider_api_key", key)?;
            Some(r)
        } else {
            None
        };
        let created = db.create_provider(
            &CreateProviderRequest {
                name: prv.name,
                protocol: "openai".to_owned(),
                wire_api: prv.wire_api,
                base_url: prv.base_url,
                api_key: None,
                models: None,
                model_configs: None,
            },
            cred_ref.as_deref(),
        )?;
        imported_providers += 1;
        if !prv.models.is_empty() {
            let cfgs: Vec<ProviderModelInput> = prv
                .models
                .iter()
                .map(|m| ProviderModelInput {
                    model_id: m.clone(),
                    context_window: prv.contexts.get(m).copied(),
                })
                .collect();
            imported_models += db.upsert_provider_models_with_configs(&created.id, &cfgs)?;
        }
    }

    for acc in bundle.accounts {
        if !is_selected(&account_import_key(acc.platform, &acc.email)) {
            continue;
        }
        let canonical = acc.email.trim().to_ascii_lowercase();
        let existing = existing_accounts
            .iter()
            .find(|a| a.platform == acc.platform && a.canonical_identity == canonical);

        let account_id = if let Some(blob) = acc.codex_oauth {
            if let Some(found) = existing.filter(|e| e.has_oauth_credential) {
                found.id.clone()
            } else {
                let (summary, cred_ref) = db.upsert_oauth_account(
                    PlatformKind::Codex,
                    &acc.email,
                    acc.plan_type.as_deref(),
                )?;
                vault.seal(&cred_ref, CODEX_VAULT_CREDENTIAL_KIND, &blob)?;
                if existing.is_none() {
                    imported_accounts += 1;
                }
                summary.id
            }
        } else if let Some(blob) = acc.antigravity_oauth {
            if let Some(found) = existing.filter(|e| e.has_oauth_credential) {
                found.id.clone()
            } else {
                let (summary, cred_ref) = db.upsert_oauth_account(
                    PlatformKind::AntigravityDesktop,
                    &acc.email,
                    acc.plan_type.as_deref(),
                )?;
                vault.seal(&cred_ref, ANTIGRAVITY_VAULT_CREDENTIAL_KIND, &blob)?;
                if existing.is_none() {
                    imported_accounts += 1;
                }
                summary.id
            }
        } else if let Some(found) = existing {
            if acc.note.is_none() && !acc.secret_note.has_any_sensitive() {
                skipped += 1;
                continue;
            }
            found.id.clone()
        } else {
            let created = db.create_account(&CreateAccountRequest {
                platform: acc.platform,
                email: acc.email,
                display_name: acc.display_name,
                plan_type: acc.plan_type,
                note: acc.note.clone(),
            })?;
            imported_accounts += 1;
            created.id
        };

        let mut clean_secret = acc.secret_note.normalized();
        if clean_secret.has_any_sensitive() || acc.note.is_some() {
            let (existing_note, secret_ref) = db.get_account_note_meta(&account_id)?;
            let prev_secret = vault
                .unseal::<AccountSecretNote>(&secret_ref, "account_secret_note")?
                .unwrap_or_default();
            clean_secret.account_password = clean_secret
                .account_password
                .or(prev_secret.account_password);
            clean_secret.two_factor_secret = clean_secret
                .two_factor_secret
                .or(prev_secret.two_factor_secret);
            clean_secret.mail_url = clean_secret.mail_url.or(prev_secret.mail_url);
            clean_secret.phone_number = clean_secret.phone_number.or(prev_secret.phone_number);
            clean_secret.aux_email = clean_secret.aux_email.or(prev_secret.aux_email);

            if clean_secret.has_any_sensitive() {
                clean_secret.updated_at = Some(Utc::now().to_rfc3339());
                vault.seal(&secret_ref, "account_secret_note", &clean_secret)?;
            }
            let merged_note = acc.note.or(existing_note);
            db.update_account_note_summary(
                &account_id,
                merged_note.as_deref(),
                &secret_ref,
                clean_secret.has_password(),
                clean_secret.has_2fa(),
                clean_secret.has_any_sensitive(),
            )?;
        }
    }

    for mcp in bundle.mcp_servers {
        if !is_selected(&mcp_import_key(&mcp.name)) {
            continue;
        }
        if existing_mcps
            .iter()
            .any(|m| m.name.eq_ignore_ascii_case(&mcp.name))
        {
            skipped += 1;
            continue;
        }
        let req = SaveMcpServerRequest {
            id: None,
            name: mcp.name,
            transport: mcp.transport,
            command: mcp.command,
            args: mcp.args,
            url: mcp.url,
            env: mcp.env,
            headers: mcp.headers,
            enabled: mcp.enabled,
            agents: mcp.agents,
            note: mcp.note,
            startup_timeout_sec: mcp.startup_timeout_sec,
            tool_timeout_sec: mcp.tool_timeout_sec,
        };
        if db.save_library_mcp_server(vault, &req).is_ok() {
            imported_mcp_servers += 1;
        }
    }

    for skill in bundle.skills {
        if !is_selected(&skill_import_key(&skill.name)) {
            continue;
        }
        if existing_skills
            .iter()
            .any(|s| s.name.eq_ignore_ascii_case(&skill.name))
        {
            skipped += 1;
            continue;
        }
        if let Ok((dest, hash, meta)) =
            store_skill_in_library(app_data_dir, &skill.name, &skill.source_dir)
        {
            let _ = db.upsert_library_skill(&CreateSkillRecord {
                name: &skill.name,
                description: meta.description.as_deref(),
                source_type: "magpie",
                source_url: skill.source_url.as_deref(),
                source_ref: skill.source_ref.as_deref(),
                source_subpath: skill.source_subpath.as_deref(),
                storage_path: &dest.display().to_string(),
                content_hash: &hash,
                enabled: skill.enabled,
                agents: &skill.agents,
                note: skill.note.as_deref(),
            });
            imported_skills += 1;
        }
    }

    Ok(ImportCommitResult {
        imported_accounts,
        imported_providers,
        imported_models,
        imported_mcp_servers,
        imported_skills,
        skipped,
        unreadable: bundle.unreadable.len(),
    })
}

fn scan_magpie_dir(dir: &Path) -> AppResult<ParsedBundle> {
    let mut bundle = ParsedBundle::default();
    let base_dir = if dir.is_file() {
        dir.parent().unwrap_or(dir)
    } else {
        dir
    };
    let files = if dir.is_file() {
        vec![dir.to_path_buf()]
    } else {
        collect_named_files(dir, &["providers.json", "logins.json", "library.json"])
    };

    for path in files {
        let label = file_label(&path);
        let Ok(raw) = fs::read_to_string(&path) else {
            bundle
                .unreadable
                .push((label, "无法读取文件权限或内容".to_owned()));
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            bundle
                .unreadable
                .push((label, "JSON 格式无效或已加密".to_owned()));
            continue;
        };

        // 1. Parse Magpie providers (`providers.json` or exported provider array)
        parse_magpie_providers(&val, &mut bundle);

        // 2. Parse Magpie official Codex logins (`logins.json`)
        parse_magpie_logins(&val, &mut bundle);

        // 3. Parse Magpie Resource Library (`library.json`: MCP servers & Skills)
        parse_magpie_library(&val, base_dir, &mut bundle);
    }

    Ok(bundle)
}

fn parse_magpie_library(val: &Value, base_dir: &Path, bundle: &mut ParsedBundle) {
    if let Some(mcps) = val.get("mcp").and_then(Value::as_array) {
        for entry in mcps {
            // Skip Magpie gateway-only virtual servers (plugin tools / remote magpie bridge).
            if str_field(entry, &["plugin", "bridge"]).is_some() {
                continue;
            }
            let Some(raw_name) = str_field(entry, &["name"]) else {
                continue;
            };
            let Ok(name) = validate_resource_name("MCP 服务器", &raw_name) else {
                continue;
            };
            if bundle
                .mcp_servers
                .iter()
                .any(|m| m.name.eq_ignore_ascii_case(&name))
            {
                continue;
            }
            let transport = str_field(entry, &["transport"])
                .unwrap_or_else(|| {
                    if str_field(entry, &["url"]).is_some() {
                        "http".to_owned()
                    } else {
                        "stdio".to_owned()
                    }
                })
                .to_ascii_lowercase();
            let command = str_field(entry, &["command"]);
            let url = str_field(entry, &["url"]);
            if transport == "stdio" && command.is_none() {
                continue;
            }
            if (transport == "http" || transport == "sse") && url.is_none() {
                continue;
            }
            let args: Vec<String> = entry
                .get("args")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let read_str_map = |key: &str| -> BTreeMap<String, String> {
                let mut m = BTreeMap::new();
                if let Some(obj) = entry.get(key).and_then(Value::as_object) {
                    for (k, v) in obj {
                        if let Some(s) = v.as_str() {
                            m.insert(k.clone(), s.to_owned());
                        }
                    }
                }
                m
            };
            let hidden = entry
                .get("hidden")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let raw_agents: Vec<String> = entry
                .get("agents")
                .and_then(Value::as_array)
                .filter(|a| !a.is_empty())
                .or_else(|| entry.get("paused").and_then(Value::as_array))
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                        .collect()
                })
                .unwrap_or_default();

            bundle.mcp_servers.push(ParsedMcpImport {
                name,
                transport,
                command,
                args,
                url,
                env: read_str_map("env"),
                headers: read_str_map("headers"),
                enabled: !hidden,
                agents: normalize_agent_ids(&raw_agents),
                note: str_field(entry, &["note"]),
                startup_timeout_sec: entry.get("startupTimeout").and_then(Value::as_i64),
                tool_timeout_sec: entry.get("callTimeout").and_then(Value::as_i64),
            });
        }
    }

    if let Some(skills) = val.get("skills").and_then(Value::as_array) {
        for entry in skills {
            let Some(raw_name) = str_field(entry, &["name"]) else {
                continue;
            };
            let Ok(name) = validate_resource_name("技能", &raw_name) else {
                continue;
            };
            if bundle
                .skills
                .iter()
                .any(|s| s.name.eq_ignore_ascii_case(&name))
            {
                continue;
            }
            let src_obj = entry.get("source");
            let linked_path = src_obj
                .and_then(|s| str_field(s, &["path", "dir"]))
                .map(PathBuf::from);
            let candidates = [
                base_dir.join("library").join("skills").join(&name),
                base_dir.join("skills").join(&name),
            ];
            let found_dir = candidates
                .into_iter()
                .chain(linked_path)
                .find(|p| p.is_dir() && find_skill_md(p).is_some());
            let Some(source_dir) = found_dir else {
                bundle.unreadable.push((
                    format!("skill:{name}"),
                    "在 Magpie 目录中未找到该技能的本地文件夹".to_owned(),
                ));
                continue;
            };

            let raw_agents: Vec<String> = entry
                .get("agents")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let off_here = entry
                .get("offHere")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let source_url = src_obj.and_then(|s| str_field(s, &["repo", "url", "git"]));
            let source_ref = src_obj.and_then(|s| str_field(s, &["ref", "branch"]));
            let source_subpath = src_obj.and_then(|s| str_field(s, &["subpath", "subdir"]));

            bundle.skills.push(ParsedSkillImport {
                name,
                source_dir,
                source_url,
                source_ref,
                source_subpath,
                enabled: !off_here,
                agents: normalize_agent_ids(&raw_agents),
                note: str_field(entry, &["note"]),
            });
        }
    }
}

fn parse_magpie_providers(val: &Value, bundle: &mut ParsedBundle) {
    let provider_list = val
        .get("providers")
        .and_then(Value::as_array)
        .or_else(|| val.as_array());

    let Some(arr) = provider_list else {
        return;
    };

    for entry in arr {
        // Skip login records that also live in arrays (`agent` + `user`)
        if entry.get("agent").is_some() && entry.get("user").is_some() {
            continue;
        }
        let Some(name) = str_field(entry, &["name", "Name", "id"]) else {
            continue;
        };
        // Real Magpie providers store URL under `responses`, `chat`, or `baseUrl`/`url`.
        let responses_url = str_field(entry, &["responses"]);
        let chat_url = str_field(entry, &["chat"]);
        let explicit_base = str_field(entry, &["baseUrl", "base_url", "BaseURL", "url"]);
        let (base_url, inferred_wire) = if let Some(u) = explicit_base {
            (u, "responses")
        } else if let Some(u) = responses_url {
            (u, "responses")
        } else if let Some(u) = chat_url {
            (u, "chat")
        } else {
            continue;
        };
        if !base_url.starts_with("http://") && !base_url.starts_with("https://") {
            continue;
        }

        let api_key = str_field(entry, &["key", "Key", "apiKey", "api_key"]);
        let wire_api = str_field(entry, &["wireApi", "wire_api", "baseAPI"])
            .map(|w| if w == "chat" { "chat".to_owned() } else { "responses".to_owned() })
            .unwrap_or_else(|| inferred_wire.to_owned());

        let models = extract_model_slugs(entry, &["models", "Models", "modelCatalog"]);
        let mut contexts = HashMap::new();
        if let Some(ctx_obj) = entry.get("contexts").and_then(Value::as_object) {
            for (k, v) in ctx_obj {
                if let Some(n) = v.as_i64().filter(|&n| n > 0) {
                    contexts.insert(k.clone(), n);
                }
            }
        }

        if !bundle
            .providers
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(&name))
        {
            bundle.providers.push(ParsedProviderImport {
                name,
                base_url,
                wire_api,
                api_key,
                models,
                contexts,
            });
        }
    }
}

fn parse_magpie_logins(val: &Value, bundle: &mut ParsedBundle) {
    let login_list = val
        .as_array()
        .or_else(|| val.get("logins").and_then(Value::as_array));
    let Some(arr) = login_list else {
        return;
    };

    for entry in arr {
        let Some(agent) = str_field(entry, &["agent"]) else {
            continue;
        };
        if !agent.eq_ignore_ascii_case("codex") {
            continue;
        }

        let plan_type = str_field(entry, &["plan", "planType", "plan_type"]);
        let raw_user = str_field(entry, &["user", "email"]);

        let codex_oauth = entry.get("auth").and_then(|auth_val| {
            serde_json::from_value::<CodexAuthFile>(auth_val.clone())
                .ok()
                .and_then(|af| extract_credential_blob(&af).ok())
        });

        let email = codex_oauth
            .as_ref()
            .map(|b| b.email.clone())
            .or_else(|| {
                raw_user.map(|u| {
                    // Magpie formats team accounts like "user@example.com · team"
                    u.split('·').next().unwrap_or(&u).trim().to_owned()
                })
            });

        let Some(email) = email.filter(|e| e.contains('@')) else {
            continue;
        };
        let canonical = email.trim().to_ascii_lowercase();
        if bundle
            .accounts
            .iter()
            .any(|a| a.platform == PlatformKind::Codex && a.email.trim().to_ascii_lowercase() == canonical)
        {
            continue;
        }

        bundle.accounts.push(ParsedAccountImport {
            platform: PlatformKind::Codex,
            email,
            display_name: None,
            plan_type: plan_type.or_else(|| codex_oauth.as_ref().and_then(|b| b.plan_type.clone())),
            note: None,
            secret_note: AccountSecretNote::default(),
            codex_oauth,
            antigravity_oauth: None,
            source_hint: Some("来自 Magpie".to_owned()),
        });
    }
}

fn scan_cockpit_dir(dir: &Path) -> AppResult<ParsedBundle> {
    let mut bundle = ParsedBundle::default();

    if dir.is_file() {
        scan_cockpit_json_file(dir, &mut bundle);
        return Ok(bundle);
    }

    // 1. Codex model providers (`codex_model_providers.json`)
    let providers_path = dir.join("codex_model_providers.json");
    if providers_path.is_file() {
        scan_cockpit_providers_file(&providers_path, &mut bundle);
    }

    // 2. Latest Cockpit Tools full backup JSON inside `backups/` (contains plaintext exported tokens & password/2FA)
    let backups_dir = dir.join("backups");
    let mut found_full_backup = false;
    if backups_dir.is_dir() {
        let mut full_backups: Vec<PathBuf> = fs::read_dir(&backups_dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("cockpit_auto_backup_full_") && n.ends_with(".json"))
            })
            .collect();
        full_backups.sort();
        if let Some(latest_backup) = full_backups.last() {
            let before_acc = bundle.accounts.len();
            scan_cockpit_json_file(latest_backup, &mut bundle);
            if bundle.accounts.len() > before_acc {
                found_full_backup = true;
            }
        }
    }

    // 3. Read-only SQLite account indices (`antigravity_accounts.sqlite`, `codex_accounts.sqlite`)
    scan_cockpit_sqlite_summaries(
        &dir.join("antigravity_accounts.sqlite"),
        PlatformKind::AntigravityDesktop,
        &mut bundle,
    );
    scan_cockpit_sqlite_summaries(
        &dir.join("codex_accounts.sqlite"),
        PlatformKind::Codex,
        &mut bundle,
    );

    // 4. Plaintext JSON files (or user-exported backups)
    for name in [
        "codex_accounts.json",
        "gemini_desktop_accounts.json",
        "accounts.json",
    ] {
        let p = dir.join(name);
        if p.is_file() {
            scan_cockpit_json_file(&p, &mut bundle);
        }
    }

    // 5. Inspect encrypted per-account directories (`accounts/`, `codex_accounts/`) and report cleanly
    let mut encrypted_account_files = 0usize;
    for subdir in ["accounts", "codex_accounts"] {
        let sub = dir.join(subdir);
        if !sub.is_dir() {
            continue;
        }
        if let Ok(entries) = fs::read_dir(&sub) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("json") {
                    if let Ok(raw) = fs::read_to_string(&p) {
                        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                            if val.get("ciphertext").is_some() && val.get("nonce").is_some() {
                                encrypted_account_files += 1;
                            } else {
                                scan_cockpit_json_file(&p, &mut bundle);
                            }
                        }
                    }
                }
            }
        }
    }
    if encrypted_account_files > 0 && !found_full_backup {
        bundle.unreadable.push((
            format!("账号加密凭据（{encrypted_account_files} 个文件）"),
            "受 Cockpit Tools 独立加密保护，无法跨工具解密；账号清单已读取，导入后请在 Switchyard 重新授权或导入本机登录".to_owned(),
        ));
    }

    // 6. Detect encrypted MFA/password vault (`mfa_vault.sqlite`)
    let mfa_db = dir.join("mfa_vault.sqlite");
    if mfa_db.is_file() && !found_full_backup {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        if let Ok(conn) = Connection::open_with_flags(&mfa_db, flags) {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM vault_records WHERE removed = 0",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if count > 0 {
                bundle.unreadable.push((
                    format!("密码与 2FA 加密库（{count} 条记录）"),
                    "受 Cockpit Tools 独立加密保护，无法直接解密迁移，请在账号「备注 / 2FA」中补录".to_owned(),
                ));
            }
        }
    }

    Ok(bundle)
}

fn scan_cockpit_providers_file(path: &Path, bundle: &mut ParsedBundle) {
    let label = file_label(path);
    let Ok(raw) = fs::read_to_string(path) else {
        bundle
            .unreadable
            .push((label, "无法读取中转站配置文件".to_owned()));
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        bundle
            .unreadable
            .push((label, "中转站 JSON 解析失败".to_owned()));
        return;
    };
    parse_cockpit_providers_value(&val, bundle);
}

fn parse_cockpit_providers_value(val: &Value, bundle: &mut ParsedBundle) {

    let list = val
        .as_array()
        .or_else(|| val.get("providers").and_then(Value::as_array));
    let Some(arr) = list else {
        return;
    };

    for entry in arr {
        let Some(name) = str_field(entry, &["name", "Name", "id"]) else {
            continue;
        };
        let Some(base_url) = str_field(entry, &["baseUrl", "base_url", "url"]) else {
            continue;
        };
        if !base_url.starts_with("http://") && !base_url.starts_with("https://") {
            continue;
        }
        let wire_api = str_field(entry, &["wireApi", "wire_api"])
            .unwrap_or_else(|| "responses".to_owned());

        // Cockpit Tools stores keys inside `apiKeys: [{ apiKey, modelCatalog }]`
        let mut api_key = str_field(entry, &["apiKey", "api_key", "key"]);
        let mut models = extract_model_slugs(entry, &["modelCatalog", "models"]);
        let mut seen: HashSet<String> = models.iter().cloned().collect();

        if let Some(keys_arr) = entry.get("apiKeys").and_then(Value::as_array) {
            for k in keys_arr {
                if api_key.is_none() {
                    api_key = str_field(k, &["apiKey", "api_key", "key"]);
                }
                for m in extract_model_slugs(k, &["modelCatalog", "models"]) {
                    if seen.insert(m.clone()) {
                        models.push(m);
                    }
                }
            }
        }

        if !bundle
            .providers
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(&name))
        {
            bundle.providers.push(ParsedProviderImport {
                name,
                base_url,
                wire_api,
                api_key,
                models,
                contexts: HashMap::new(),
            });
        }
    }
}

fn scan_cockpit_sqlite_summaries(
    db_path: &Path,
    platform: PlatformKind,
    bundle: &mut ParsedBundle,
) {
    if !db_path.is_file() {
        return;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = Connection::open_with_flags(db_path, flags) else {
        return;
    };
    let Ok(mut stmt) = conn.prepare("SELECT email, name, plan_type FROM summaries") else {
        return;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
        ))
    }) else {
        return;
    };

    for row in rows.flatten() {
        let (email, display_name, plan_type) = row;
        let clean_email = email.trim().to_owned();
        if !clean_email.contains('@') {
            continue;
        }
        let canonical = clean_email.to_ascii_lowercase();
        if bundle
            .accounts
            .iter()
            .any(|a| a.platform == platform && a.email.trim().to_ascii_lowercase() == canonical)
        {
            continue;
        }
        bundle.accounts.push(ParsedAccountImport {
            platform,
            email: clean_email,
            display_name: display_name.filter(|s| !s.trim().is_empty()),
            plan_type: plan_type.filter(|s| !s.trim().is_empty()),
            note: None,
            secret_note: AccountSecretNote::default(),
            codex_oauth: None,
            antigravity_oauth: None,
            source_hint: Some("仅索引元数据，需在源工具导出 JSON 或重新导入本机登录".to_owned()),
        });
    }
}

fn scan_cockpit_json_file(path: &Path, bundle: &mut ParsedBundle) {
    let label = file_label(path);
    let Ok(raw) = fs::read_to_string(path) else {
        bundle
            .unreadable
            .push((label, "无法读取文件权限或内容".to_owned()));
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        bundle
            .unreadable
            .push((label, "JSON 解析失败".to_owned()));
        return;
    };

    if val.get("ciphertext").is_some() && val.get("nonce").is_some() {
        bundle.unreadable.push((
            label,
            "受源工具独立加密保护，无法直接迁移凭据，请重新授权或手动补充".to_owned(),
        ));
        return;
    }

    // Cockpit Tools full backup format: `{ accounts: { platforms: { antigravity: { exported_data: [...] }, codex: { exported_data: [...] } } }, config: { codex_model_providers: [...], verification_records: [...] } }`
    if let Some(platforms) = val.pointer("/accounts/platforms").and_then(Value::as_object) {
        if let Some(agy_entry) = platforms
            .get("antigravity")
            .or_else(|| platforms.get("antigravity_ide"))
        {
            parse_cockpit_exported_platform(agy_entry, PlatformKind::AntigravityDesktop, bundle);
        }
        if let Some(codex_entry) = platforms.get("codex") {
            parse_cockpit_exported_platform(codex_entry, PlatformKind::Codex, bundle);
        }
        if let Some(prvs) = val.pointer("/config/codex_model_providers").and_then(Value::as_array) {
            let wrapped = Value::Array(prvs.clone());
            parse_cockpit_providers_value(&wrapped, bundle);
        }
        // Merge 2FA secrets from `config.verification_records` if any account lacks 2FA
        if let Some(recs) = val.pointer("/config/verification_records").and_then(Value::as_array) {
            for rec in recs {
                let Some(acc_name) = str_field(rec, &["accountName", "email"]) else {
                    continue;
                };
                let Some(secret) = str_field(rec, &["secret", "two_factor_secret"]) else {
                    continue;
                };
                let target_lower = acc_name.to_ascii_lowercase();
                for acc in &mut bundle.accounts {
                    if acc.email.to_ascii_lowercase() == target_lower
                        && acc.secret_note.two_factor_secret.is_none()
                    {
                        acc.secret_note.two_factor_secret = Some(secret.clone());
                    }
                }
            }
        }
        return;
    }

    // Also allow passing `codex_model_providers.json` directly as a file
    if label.contains("provider") {
        scan_cockpit_providers_file(path, bundle);
    }

    let default_platform = if label.to_ascii_lowercase().contains("codex") {
        PlatformKind::Codex
    } else {
        PlatformKind::AntigravityDesktop
    };

    let entries = val
        .as_array()
        .or_else(|| val.get("accounts").and_then(Value::as_array));

    if let Some(arr) = entries {
        ingest_cockpit_account_array(arr, default_platform, bundle);
    }
}

fn parse_cockpit_exported_platform(
    platform_entry: &Value,
    platform: PlatformKind,
    bundle: &mut ParsedBundle,
) {
    let Some(exported) = platform_entry.get("exported_data") else {
        return;
    };
    if let Some(arr) = exported.as_array() {
        ingest_cockpit_account_array(arr, platform, bundle);
    } else if let Some(s) = exported.as_str() {
        if let Ok(parsed) = serde_json::from_str::<Value>(s) {
            if let Some(arr) = parsed.as_array() {
                ingest_cockpit_account_array(arr, platform, bundle);
            }
        }
    }
}

fn ingest_cockpit_account_array(
    arr: &[Value],
    platform: PlatformKind,
    bundle: &mut ParsedBundle,
) {
    for item in arr {
        let Some(email) = str_field(item, &["email", "account_email"]) else {
            continue;
        };
        if !email.contains('@') {
            continue;
        }
        let plan_type = str_field(item, &["plan_type", "planType", "tier"]);
        let note = str_field(item, &["note", "notes", "remark"]);
        let details = item.get("note_details").unwrap_or(item);
        let secret_note = AccountSecretNote {
            account_password: str_field(
                details,
                &["account_password", "accountPassword", "password"],
            ),
            two_factor_secret: str_field(
                details,
                &["two_factor_secret", "twoFactorSecret", "totp"],
            ),
            mail_url: str_field(details, &["mail_url", "mailUrl"]),
            phone_number: str_field(details, &["phone_number", "phoneNumber", "phone"]),
            aux_email: str_field(details, &["aux_email", "auxEmail"]),
            updated_at: None,
        };

        let canonical = email.trim().to_ascii_lowercase();
        if bundle
            .accounts
            .iter()
            .any(|a| a.platform == platform && a.email.trim().to_ascii_lowercase() == canonical)
        {
            continue;
        }

        let token_obj = item.get("token").unwrap_or(item);
        let antigravity_oauth = if platform == PlatformKind::AntigravityDesktop {
            let access = str_field(token_obj, &["access_token", "accessToken"]);
            let refresh = str_field(token_obj, &["refresh_token", "refreshToken"]);
            if access.is_some() || refresh.is_some() {
                let raw_payload = serde_json::json!({
                    "id_token_email": email,
                    "token": {
                        "access_token": access.clone().unwrap_or_default(),
                        "refresh_token": refresh.clone().unwrap_or_default(),
                        "token_type": "Bearer"
                    },
                    "unified": true
                })
                .to_string();
                Some(AntigravityCredentialBlob {
                    email: email.clone(),
                    access_token: access,
                    refresh_token: refresh,
                    id_token: str_field(token_obj, &["id_token", "idToken"]),
                    unified: true,
                    raw_payload_json: raw_payload,
                    saved_at: Utc::now().to_rfc3339(),
                })
            } else {
                None
            }
        } else {
            None
        };

        let codex_oauth = if platform == PlatformKind::Codex {
            item.get("auth")
                .or(Some(item))
                .and_then(|v| serde_json::from_value::<CodexAuthFile>(v.clone()).ok())
                .and_then(|af| extract_credential_blob(&af).ok())
        } else {
            None
        };

        bundle.accounts.push(ParsedAccountImport {
            platform,
            email,
            display_name: None,
            plan_type,
            note,
            secret_note,
            codex_oauth,
            antigravity_oauth,
            source_hint: Some("来自 Cockpit Tools 备份".to_owned()),
        });
    }
}

fn collect_named_files(root: &Path, known_names: &[&str]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for name in known_names {
        let p = root.join(name);
        if p.is_file() {
            out.push(p);
        }
    }
    if out.is_empty() {
        if let Ok(entries) = fs::read_dir(root) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("json") {
                    out.push(p);
                }
            }
        }
    }
    out
}

fn extract_model_slugs(entry: &Value, keys: &[&str]) -> Vec<String> {
    for k in keys {
        if let Some(arr) = entry.get(*k).and_then(Value::as_array) {
            let slugs: Vec<String> = arr
                .iter()
                .filter_map(|m| {
                    m.as_str()
                        .map(|s| s.trim().to_owned())
                        .or_else(|| str_field(m, &["id", "slug", "name"]))
                })
                .filter(|s| !s.is_empty())
                .collect();
            if !slugs.is_empty() {
                return slugs;
            }
        }
    }
    Vec::new()
}

fn str_field(val: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = val.get(*k).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn file_label(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown.json")
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magpie_import_should_parse_real_providers_and_codex_logins_and_deduplicate() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("db.sqlite")).unwrap();
        let vault = LocalVault::open(dir.path(), false).unwrap();

        let src = dir.path().join("magpie");
        fs::create_dir_all(&src).unwrap();
        fs::write(
            src.join("providers.json"),
            r#"{"providers":[
                {"id":"openai","name":"","key":"","off":true},
                {"id":"custom1","name":"Relay One","baseAPI":"responses","responses":"https://relay1.test/v1","key":"sk-123","models":["gpt-5.3-codex","claude-4"]}
            ]}"#,
        )
        .unwrap();
        fs::write(
            src.join("logins.json"),
            r#"[
                {"id":"1","agent":"codex","user":"alice@example.test · team","plan":"team","auth":{"auth_mode":"chatgpt","tokens":{"access_token":"eyJhbGciOiJub25lIn0.eyJlbWFpbCI6ImFsaWNlQGV4YW1wbGUudGVzdCJ9.sig","refresh_token":"rt_abc","account_id":"acc_1"}}},
                {"id":"2","agent":"copilot","user":"ignored@example.test","plan":"Pro"}
            ]"#,
        )
        .unwrap();

        let preview1 = preview_import(&db, "magpie", &src).unwrap();
        assert_eq!(preview1.add_count, 2);

        let res1 = commit_import(&db, &vault, dir.path(), "magpie", &src, None).unwrap();
        assert_eq!(res1.imported_providers, 1);
        assert_eq!(res1.imported_models, 2);
        assert_eq!(res1.imported_accounts, 1);

        let accounts = db.list_accounts().unwrap();
        assert_eq!(accounts.len(), 1);
        assert!(accounts[0].has_oauth_credential);

        // Repeat import must skip duplicates cleanly
        let preview2 = preview_import(&db, "magpie", &src).unwrap();
        assert_eq!(preview2.add_count, 0);
        assert_eq!(preview2.skip_count, 2);
    }

    #[test]
    fn magpie_import_should_import_library_mcp_servers_and_skills() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("db.sqlite")).unwrap();
        let vault = LocalVault::open(dir.path(), false).unwrap();

        let src = dir.path().join("magpie");
        let skill_dir = src.join("library").join("skills").join("rust-helper");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: rust-helper\ndescription: Idiomatic Rust\n---\n# Body\n",
        )
        .unwrap();
        fs::write(
            src.join("library.json"),
            r#"{
                "mcp": [
                    {
                        "name": "dbx",
                        "transport": "stdio",
                        "command": "npx",
                        "args": ["-y", "@dbx-app/mcp-server"],
                        "env": {"TOKEN": "secret"},
                        "agents": ["codex", "agy", "opencode"],
                        "note": "DB tool"
                    },
                    {
                        "name": "virtual-plugin",
                        "transport": "http",
                        "url": "http://127.0.0.1:9999/mcp",
                        "plugin": "some-plugin"
                    }
                ],
                "skills": [
                    {
                        "name": "rust-helper",
                        "agents": ["codex", "antigravity"],
                        "note": "From Magpie"
                    }
                ]
            }"#,
        )
        .unwrap();

        let preview = preview_import(&db, "magpie", &src).unwrap();
        assert_eq!(preview.add_count, 2);

        // Selective import of ONLY the skill should skip the MCP server.
        let skill_key = preview
            .items
            .iter()
            .find(|i| i.kind == "skill")
            .unwrap()
            .item_key
            .clone();
        let mut only_skill = HashSet::new();
        only_skill.insert(skill_key);
        let res_partial =
            commit_import(&db, &vault, dir.path(), "magpie", &src, Some(&only_skill)).unwrap();
        assert_eq!(res_partial.imported_mcp_servers, 0);
        assert_eq!(res_partial.imported_skills, 1);

        let res = commit_import(&db, &vault, dir.path(), "magpie", &src, None).unwrap();
        assert_eq!(res.imported_mcp_servers, 1);
        assert_eq!(res.imported_skills, 0);

        let mcps = db.list_library_mcp_summaries(&vault).unwrap();
        assert_eq!(mcps.len(), 1);
        assert_eq!(mcps[0].name, "dbx");
        assert_eq!(mcps[0].agents, vec!["codex", "antigravity"]);
        assert!(mcps[0].has_secrets);

        let skills = db.list_library_skills().unwrap();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "rust-helper");
        assert_eq!(skills[0].agents, vec!["codex", "antigravity"]);
    }

    #[test]
    fn cockpit_import_should_parse_providers_sqlite_and_flag_encrypted_files() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("db.sqlite")).unwrap();
        let vault = LocalVault::open(dir.path(), false).unwrap();

        let src = dir.path().join("cockpit_tools");
        fs::create_dir_all(src.join("accounts")).unwrap();
        fs::write(
            src.join("codex_model_providers.json"),
            r#"[{"id":"p1","name":"CT Relay","baseUrl":"https://ct.test/v1","wireApi":"responses","modelCatalog":["m1","m2"],"apiKeys":[{"id":"k1","apiKey":"sk-ct","modelCatalog":["m2","m3"]}]}]"#,
        )
        .unwrap();
        fs::write(
            src.join("accounts").join("antigravity_1.json"),
            r#"{"version":1,"nonce":"abc","ciphertext":"def"}"#,
        )
        .unwrap();

        // Seed a realistic antigravity_accounts.sqlite summaries table
        let agy_conn = Connection::open(src.join("antigravity_accounts.sqlite")).unwrap();
        agy_conn
            .execute_batch(
                "CREATE TABLE summaries (source INTEGER, position INTEGER, account_id TEXT, email TEXT, name TEXT, plan_type TEXT);
                 INSERT INTO summaries VALUES (0, 0, 'id1', 'agy@example.test', 'AGY User', 'AI Pro');",
            )
            .unwrap();
        drop(agy_conn);

        let preview = preview_import(&db, "cockpit_tools", &src).unwrap();
        assert_eq!(preview.add_count, 2);
        assert_eq!(preview.unreadable_count, 1);

        let commit = commit_import(&db, &vault, dir.path(), "cockpit_tools", &src, None).unwrap();
        assert_eq!(commit.imported_providers, 1);
        assert_eq!(commit.imported_models, 3);
        assert_eq!(commit.imported_accounts, 1);
        assert_eq!(commit.unreadable, 1);
    }

    #[test]
    fn cockpit_full_backup_should_import_antigravity_tokens_password_and_2fa() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("db.sqlite")).unwrap();
        let vault = LocalVault::open(dir.path(), false).unwrap();

        let src = dir.path().join("cockpit_tools");
        fs::create_dir_all(src.join("backups")).unwrap();
        fs::write(
            src.join("backups")
                .join("cockpit_auto_backup_full_2026-12-23_08-55-41.json"),
            r#"{
                "schema": "cockpit_full",
                "accounts": {
                    "platforms": {
                        "antigravity": {
                            "account_count": 1,
                            "exported_data": [
                                {
                                    "email": "full@example.test",
                                    "refresh_token": "1//rt_test_token",
                                    "account_password": "secret-pw",
                                    "two_factor_secret": "JBSWY3DPEHPK3PXP"
                                }
                            ]
                        }
                    }
                }
            }"#,
        )
        .unwrap();

        let preview = preview_import(&db, "cockpit_tools", &src).unwrap();
        assert_eq!(preview.add_count, 1);
        assert_eq!(preview.unreadable_count, 0);

        let commit = commit_import(&db, &vault, dir.path(), "cockpit_tools", &src, None).unwrap();
        assert_eq!(commit.imported_accounts, 1);

        let accounts = db.list_accounts().unwrap();
        assert_eq!(accounts.len(), 1);
        assert!(accounts[0].has_oauth_credential);
        assert!(accounts[0].has_password);
        assert!(accounts[0].has_2fa);
    }
}
