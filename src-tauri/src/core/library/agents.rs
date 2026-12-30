//! Target agent registry and cross-platform path resolution for the Resource Library.
//!
//! Supported agents:
//! - Primary (always visible): `codex`, `antigravity` (Desktop + `agy` CLI share `~/.gemini/config`)
//! - Secondary (visible when detected on machine or referenced by a library item):
//!   `claude` (Claude Code), `cursor` (Cursor), `gemini` (Gemini CLI)

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::core::library::LibraryAgentInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentId {
    Codex,
    Antigravity,
    Claude,
    Cursor,
    Gemini,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpFileFormat {
    CodexToml,
    AntigravityJson,
    ClaudeJson,
    CursorJson,
    GeminiJson,
}

#[derive(Debug, Clone)]
pub struct AgentTarget {
    pub id: AgentId,
    pub name: &'static str,
    pub short_label: &'static str,
    pub primary: bool,
    pub supports_sse: bool,
    /// Antigravity (`agy` & Desktop) refuses to read SKILL.md through symlinks on all platforms,
    /// so it MUST always receive real managed directory copies.
    pub requires_skill_copy: bool,
    pub mcp_format: McpFileFormat,
    pub mcp_path: PathBuf,
    pub skills_dir: PathBuf,
    pub project_mcp_rel: &'static str,
    pub project_skills_rel: &'static str,
}

impl AgentId {
    pub const ALL: [AgentId; 5] = [
        AgentId::Codex,
        AgentId::Antigravity,
        AgentId::Claude,
        AgentId::Cursor,
        AgentId::Gemini,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::Claude => "claude",
            Self::Cursor => "cursor",
            Self::Gemini => "gemini",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "codex" => Some(Self::Codex),
            "antigravity" | "agy" | "antigravity-cli" | "antigravity_desktop" => {
                Some(Self::Antigravity)
            }
            "claude" | "claude-code" => Some(Self::Claude),
            "cursor" => Some(Self::Cursor),
            "gemini" | "gemini-cli" => Some(Self::Gemini),
            _ => None,
        }
    }
}

pub fn default_home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

fn codex_home_in(home: &Path, use_env: bool) -> PathBuf {
    if use_env {
        if let Ok(custom) = std::env::var("CODEX_HOME") {
            let trimmed = custom.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
    }
    home.join(".codex")
}

fn claude_dirs_in(home: &Path, use_env: bool) -> (PathBuf, PathBuf) {
    let default_dir = home.join(".claude");
    if use_env {
        if let Ok(custom) = std::env::var("CLAUDE_CONFIG_DIR") {
            let trimmed = custom.trim();
            if !trimmed.is_empty() {
                let dir = PathBuf::from(trimmed);
                let mcp = if dir == default_dir {
                    home.join(".claude.json")
                } else {
                    dir.join(".claude.json")
                };
                return (dir, mcp);
            }
        }
    }
    (default_dir, home.join(".claude.json"))
}

/// Builds the full target spec for a given `AgentId` relative to `home`.
/// When `use_env` is false (unit tests), ignores process env overrides like `CODEX_HOME`.
pub fn target_for_in(id: AgentId, home: &Path, use_env: bool) -> AgentTarget {
    match id {
        AgentId::Codex => {
            let dir = codex_home_in(home, use_env);
            AgentTarget {
                id,
                name: "Codex",
                short_label: "Codex",
                primary: true,
                supports_sse: false,
                requires_skill_copy: cfg!(target_os = "windows"),
                mcp_format: McpFileFormat::CodexToml,
                mcp_path: dir.join("config.toml"),
                skills_dir: dir.join("skills"),
                project_mcp_rel: ".codex/config.toml",
                project_skills_rel: ".agents/skills",
            }
        }
        AgentId::Antigravity => {
            let cfg = home.join(".gemini").join("config");
            AgentTarget {
                id,
                name: "Antigravity",
                short_label: "Agy",
                primary: true,
                supports_sse: true,
                // Antigravity rejects reading skills through symlinks on macOS, Linux, and Windows.
                requires_skill_copy: true,
                mcp_format: McpFileFormat::AntigravityJson,
                mcp_path: cfg.join("mcp_config.json"),
                skills_dir: cfg.join("skills"),
                project_mcp_rel: ".agents/mcp_config.json",
                project_skills_rel: ".agents/skills",
            }
        }
        AgentId::Claude => {
            let (dir, mcp_path) = claude_dirs_in(home, use_env);
            AgentTarget {
                id,
                name: "Claude Code",
                short_label: "Claude",
                primary: false,
                supports_sse: true,
                requires_skill_copy: cfg!(target_os = "windows"),
                mcp_format: McpFileFormat::ClaudeJson,
                mcp_path,
                skills_dir: dir.join("skills"),
                project_mcp_rel: ".mcp.json",
                project_skills_rel: ".claude/skills",
            }
        }
        AgentId::Cursor => {
            let dir = home.join(".cursor");
            AgentTarget {
                id,
                name: "Cursor",
                short_label: "Cursor",
                primary: false,
                supports_sse: true,
                requires_skill_copy: cfg!(target_os = "windows"),
                mcp_format: McpFileFormat::CursorJson,
                mcp_path: dir.join("mcp.json"),
                skills_dir: dir.join("skills"),
                project_mcp_rel: ".cursor/mcp.json",
                project_skills_rel: ".agents/skills",
            }
        }
        AgentId::Gemini => {
            let dir = home.join(".gemini");
            AgentTarget {
                id,
                name: "Gemini CLI",
                short_label: "Gemini",
                primary: false,
                supports_sse: true,
                requires_skill_copy: cfg!(target_os = "windows"),
                mcp_format: McpFileFormat::GeminiJson,
                mcp_path: dir.join("settings.json"),
                skills_dir: dir.join("skills"),
                project_mcp_rel: ".gemini/settings.json",
                project_skills_rel: ".agents/skills",
            }
        }
    }
}

pub fn target_for(id: AgentId) -> AgentTarget {
    target_for_in(id, &default_home_dir(), true)
}

fn binary_in_path(name: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    #[cfg(target_os = "windows")]
    let candidates = [
        format!("{name}.exe"),
        format!("{name}.cmd"),
        format!("{name}.bat"),
        name.to_owned(),
    ];
    #[cfg(not(target_os = "windows"))]
    let candidates = [name.to_owned()];

    for dir in std::env::split_paths(&path_var) {
        for bin in &candidates {
            if dir.join(bin).is_file() {
                return true;
            }
        }
    }
    false
}

/// Detects whether an agent appears installed or configured on this machine.
pub fn is_agent_detected_in(id: AgentId, home: &Path, check_system: bool) -> bool {
    let target = target_for_in(id, home, check_system);
    match id {
        AgentId::Codex => {
            target.mcp_path.exists()
                || target.skills_dir.exists()
                || codex_home_in(home, check_system).exists()
                || (check_system && binary_in_path("codex"))
        }
        AgentId::Antigravity => {
            target.mcp_path.exists()
                || target.skills_dir.exists()
                || home.join(".gemini").join("antigravity").exists()
                || home.join(".gemini").join("antigravity-cli").exists()
                || (check_system && binary_in_path("agy"))
        }
        AgentId::Claude => {
            let (dir, mcp) = claude_dirs_in(home, check_system);
            dir.exists() || mcp.exists() || (check_system && binary_in_path("claude"))
        }
        AgentId::Cursor => {
            let cursor_dir = home.join(".cursor");
            let app_exists = check_system && {
                #[cfg(target_os = "macos")]
                {
                    Path::new("/Applications/Cursor.app").exists()
                        || home.join("Applications/Cursor.app").exists()
                }
                #[cfg(target_os = "windows")]
                {
                    dirs::data_local_dir()
                        .map(|d| d.join("Programs/cursor/Cursor.exe").exists())
                        .unwrap_or(false)
                }
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                {
                    false
                }
            };
            cursor_dir.exists()
                || app_exists
                || (check_system && (binary_in_path("cursor") || binary_in_path("cursor-agent")))
        }
        AgentId::Gemini => {
            target.mcp_path.exists()
                || target.skills_dir.exists()
                || (check_system && binary_in_path("gemini"))
        }
    }
}

/// Returns visible target agents for the UI:
/// - `codex` and `antigravity` are always included (Switchyard's primary dual platforms).
/// - `claude`, `cursor`, and `gemini` are included when detected on the machine OR already referenced
///   by any stored MCP server / skill / project binding.
pub fn visible_agents_in(
    home: &Path,
    bound_agent_ids: &HashSet<String>,
    check_system: bool,
) -> Vec<LibraryAgentInfo> {
    let mut out = Vec::new();
    for id in AgentId::ALL {
        let target = target_for_in(id, home, check_system);
        let detected = is_agent_detected_in(id, home, check_system);
        if target.primary || detected || bound_agent_ids.contains(id.as_str()) {
            out.push(LibraryAgentInfo {
                id: id.as_str().to_owned(),
                name: target.name.to_owned(),
                short_label: target.short_label.to_owned(),
                primary: target.primary,
                detected,
                supports_sse: target.supports_sse,
                requires_skill_copy: target.requires_skill_copy,
                mcp_path: target.mcp_path.display().to_string(),
                skills_dir: target.skills_dir.display().to_string(),
                project_mcp_rel: target.project_mcp_rel.to_owned(),
                project_skills_rel: target.project_skills_rel.to_owned(),
            });
        }
    }
    out
}

/// Normalizes and deduplicates a list of agent IDs into canonical known order.
pub fn normalize_agent_ids(raw: &[String]) -> Vec<String> {
    let mut set = HashSet::new();
    for item in raw {
        if let Some(parsed) = AgentId::parse(item) {
            set.insert(parsed);
        }
    }
    AgentId::ALL
        .iter()
        .filter(|id| set.contains(id))
        .map(|id| id.as_str().to_owned())
        .collect()
}
