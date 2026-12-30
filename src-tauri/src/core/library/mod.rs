//! Centralized Resource Library for MCP servers and Agent Skills across
//! Codex, Antigravity (Desktop / `agy`), and optional local agents (Claude Code, Cursor, Gemini CLI).
//!
//! Preserves Switchyard's Zero-Proxy Official invariant: all sync operations write native
//! configuration files directly with pre-write backup snapshots, atomic replacement, and
//! strict ownership tracking (`library_applied`) so user-managed entries are never touched.

pub mod agents;
pub mod mcp_check;
pub mod mcp_config;
pub mod skills;
pub mod store;
pub mod sync;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::vault::LocalVault;
use crate::error::{AppError, AppResult};

pub const LIBRARY_MCP_SECRET_KIND: &str = "library_mcp_secret";

/// Sensitive key-value fields of an MCP server stored encrypted in LocalVault.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct McpServerSecrets {
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

impl McpServerSecrets {
    pub fn is_empty(&self) -> bool {
        self.env.is_empty() && self.headers.is_empty()
    }

    pub fn normalized(mut self) -> Self {
        self.env.retain(|k, _| !k.trim().is_empty());
        self.headers.retain(|k, _| !k.trim().is_empty());
        self
    }
}

/// Information about a supported target agent and its detection state on this machine.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryAgentInfo {
    pub id: String,
    pub name: String,
    pub short_label: String,
    pub primary: bool,
    pub detected: bool,
    pub supports_sse: bool,
    pub requires_skill_copy: bool,
    pub mcp_path: String,
    pub skills_dir: String,
    pub project_mcp_rel: String,
    pub project_skills_rel: String,
}

/// Summary of an MCP server stored in Switchyard's library (never exposes raw secret values).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerSummary {
    pub id: String,
    pub name: String,
    pub transport: String, // "stdio" | "http" | "sse"
    pub command: Option<String>,
    pub args: Vec<String>,
    pub url: Option<String>,
    pub env_keys: Vec<String>,
    pub header_keys: Vec<String>,
    pub has_secrets: bool,
    pub enabled: bool,
    pub agents: Vec<String>,
    pub note: Option<String>,
    pub startup_timeout_sec: Option<i64>,
    pub tool_timeout_sec: Option<i64>,
    pub sort_order: i64,
    pub created_at: String,
    pub updated_at: String,
}

/// Full editable MCP server payload including decrypted env/headers loaded on demand.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerDetail {
    pub summary: McpServerSummary,
    pub env: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
}

/// Request payload to create or update an MCP server in the library.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveMcpServerRequest {
    pub id: Option<String>,
    pub name: String,
    pub transport: String,
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    pub url: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub agents: Vec<String>,
    pub note: Option<String>,
    pub startup_timeout_sec: Option<i64>,
    pub tool_timeout_sec: Option<i64>,
}

fn default_true() -> bool {
    true
}

/// Single tool reported by an MCP server's `tools/list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolInfo {
    pub name: String,
    pub description: Option<String>,
}

/// Read-only live health & tool discovery result for an MCP server.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpHealthResult {
    pub server_id: String,
    pub server_name: String,
    pub state: String, // "ok" | "auth" | "error"
    pub tools_count: usize,
    pub tools: Vec<McpToolInfo>,
    pub why: Option<String>,
    pub detail: Option<String>,
    pub latency_ms: u64,
    pub checked_at: String,
}

/// Progressive event emitted over Tauri IPC while checking MCP servers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpHealthEvent {
    pub server_id: String,
    pub status: String, // "checking" | "done"
    pub result: Option<McpHealthResult>,
}

/// An MCP server found in one or more local agent config files that is not yet in Switchyard's library.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredAgentMcp {
    pub name: String,
    pub transport: String,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub url: Option<String>,
    pub env_keys: Vec<String>,
    pub header_keys: Vec<String>,
    pub found_in_agents: Vec<String>,
    pub source_paths: Vec<String>,
    pub already_in_library: bool,
}

/// Summary of a managed Skill stored in `<app_data_dir>/library/skills/<name>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillSummary {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub source_type: String, // "local" | "github" | "adopted" | "magpie"
    pub source_url: Option<String>,
    pub source_ref: Option<String>,
    pub source_subpath: Option<String>,
    pub storage_path: String,
    pub content_hash: String,
    pub enabled: bool,
    pub agents: Vec<String>,
    pub note: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// A Skill discovered in one or more local agent skills folders.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredAgentSkill {
    pub name: String,
    pub description: Option<String>,
    pub found_in_agents: Vec<String>,
    pub source_path: String,
    pub already_in_library: bool,
}

/// Preview candidate discovered inside a local folder or GitHub repository before importing.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillImportCandidate {
    pub name: String,
    pub description: Option<String>,
    pub relative_path: String,
    pub already_exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillImportPreview {
    pub source_type: String, // "local" | "github"
    pub source_label: String,
    pub resolved_ref: Option<String>,
    pub candidates: Vec<SkillImportCandidate>,
}

/// Project entry with per-project MCP and Skill bindings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryProjectSummary {
    pub id: String,
    pub name: String,
    pub root_path: String,
    pub exists: bool,
    pub mcp_bindings: BTreeMap<String, Vec<String>>,   // server_id -> agent_ids
    pub skill_bindings: BTreeMap<String, Vec<String>>, // skill_id -> agent_ids
    pub created_at: String,
    pub updated_at: String,
}

/// Summary report returned after reconciling native agent files.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibrarySyncReport {
    pub written_files: Vec<String>,
    pub backups_created: usize,
    pub skipped: Vec<String>,
    pub warnings: Vec<String>,
}

/// Complete snapshot payload for the Resource Library tab.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryOverview {
    pub library_dir: String,
    pub agents: Vec<LibraryAgentInfo>,
    pub mcp_servers: Vec<McpServerSummary>,
    #[serde(default)]
    pub mcp_health: BTreeMap<String, McpHealthResult>,
    #[serde(default)]
    pub mcp_checking_ids: Vec<String>,
    pub skills: Vec<SkillSummary>,
    pub projects: Vec<LibraryProjectSummary>,
}

/// Result wrapper returned by library mutations so the frontend stays atomically in sync.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryMutationResult {
    pub overview: LibraryOverview,
    pub sync_report: LibrarySyncReport,
}

/// Internal record tracking a Switchyard-owned entry written to an external agent config or folder.
#[derive(Debug, Clone)]
pub struct AppliedRecord {
    pub scope_key: String,
    pub kind: String, // "mcp" | "skill"
    pub target_path: String,
    pub item_name: String,
    pub content_hash: String,
    pub install_mode: String, // "toml" | "json" | "symlink" | "copy"
    pub updated_at: String,
}

/// Directory root where Switchyard persists managed skills and library assets.
pub fn library_root_dir(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("library")
}

/// Directory where Switchyard stores managed skill folders (`<app_data_dir>/library/skills/`).
pub fn library_skills_dir(app_data_dir: &Path) -> PathBuf {
    library_root_dir(app_data_dir).join("skills")
}

/// Validates an MCP server or Skill identifier so it is safe across TOML keys, JSON keys, and filesystems.
pub fn validate_resource_name(kind: &str, raw: &str) -> AppResult<String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(AppError::InvalidInput(format!("{kind}名称不能为空")));
    }
    if name.len() > 80 {
        return Err(AppError::InvalidInput(format!(
            "{kind}名称长度不能超过 80 个字符"
        )));
    }
    if name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.contains("..")
    {
        return Err(AppError::InvalidInput(format!(
            "{kind}名称不能包含路径分隔符或非法字符"
        )));
    }
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "con" | "prn" | "aux" | "nul"
            | "com1" | "com2" | "com3" | "com4" | "com5" | "com6" | "com7" | "com8" | "com9"
            | "lpt1" | "lpt2" | "lpt3" | "lpt4" | "lpt5" | "lpt6" | "lpt7" | "lpt8" | "lpt9"
    ) {
        return Err(AppError::InvalidInput(format!(
            "{kind}名称不能使用系统保留名: {name}"
        )));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(AppError::InvalidInput(format!(
            "{kind}名称仅支持字母、数字、连字符(-)、下划线(_)和点(.)"
        )));
    }
    Ok(name.to_owned())
}

/// Validates an MCP server save request and normalizes fields.
pub fn validate_mcp_request(req: &SaveMcpServerRequest) -> AppResult<(String, String)> {
    let name = validate_resource_name("MCP 服务器", &req.name)?;
    let transport = req.transport.trim().to_ascii_lowercase();
    match transport.as_str() {
        "stdio" => {
            if req.command.as_deref().map(str::trim).unwrap_or("").is_empty() {
                return Err(AppError::InvalidInput(
                    "stdio 类型 MCP 服务器必须填写启动命令".to_owned(),
                ));
            }
        }
        "http" | "sse" => {
            let url = req.url.as_deref().map(str::trim).unwrap_or("");
            if !url.starts_with("http://") && !url.starts_with("https://") {
                return Err(AppError::InvalidInput(
                    "远程 MCP 服务器地址必须以 http:// 或 https:// 开头".to_owned(),
                ));
            }
        }
        _ => {
            return Err(AppError::InvalidInput(format!(
                "不支持的 MCP 传输类型: {}",
                req.transport
            )));
        }
    }
    Ok((name, transport))
}

/// Helper to unseal MCP server secrets from LocalVault (returns empty secrets when unset).
pub fn load_mcp_secrets(vault: &LocalVault, secret_ref: Option<&str>) -> AppResult<McpServerSecrets> {
    let Some(r) = secret_ref else {
        return Ok(McpServerSecrets::default());
    };
    Ok(vault
        .unseal::<McpServerSecrets>(r, LIBRARY_MCP_SECRET_KIND)?
        .unwrap_or_default())
}

/// Seals or deletes MCP server secrets in LocalVault, returning the updated secret_ref.
pub fn save_mcp_secrets(
    vault: &LocalVault,
    existing_ref: Option<&str>,
    secrets: &McpServerSecrets,
) -> AppResult<Option<String>> {
    if secrets.is_empty() {
        if let Some(r) = existing_ref {
            let _ = vault.delete(r);
        }
        return Ok(None);
    }
    let key_ref = existing_ref
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("lib_mcp_{}", uuid::Uuid::new_v4().simple()));
    vault.seal(&key_ref, LIBRARY_MCP_SECRET_KIND, secrets)?;
    Ok(Some(key_ref))
}
