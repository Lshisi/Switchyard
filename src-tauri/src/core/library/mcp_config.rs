//! Format-accurate, ownership-tracked MCP configuration reader/writer for all 5 target agents:
//! - Codex: `~/.codex/config.toml` / `.codex/config.toml` (`[mcp_servers.<name>]` via `toml_edit`)
//! - Antigravity: `~/.gemini/config/mcp_config.json` / `.agents/mcp_config.json` (`serverUrl`)
//! - Claude Code: `~/.claude.json` / `.mcp.json` (explicit `type`)
//! - Cursor: `~/.cursor/mcp.json` / `.cursor/mcp.json`
//! - Gemini CLI: `~/.gemini/settings.json` / `.gemini/settings.json` (`httpUrl` / `url`)

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;

use serde_json::{Map, Value};
use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, Value as TomlValue};

use crate::core::atomic_config::{create_config_backup, sha256_hex, write_config_atomic};
use crate::core::db::Database;
use crate::core::library::agents::{target_for_in, visible_agents_in, AgentId, McpFileFormat};
use crate::core::library::{
    load_mcp_secrets, AppliedRecord, DiscoveredAgentMcp, LibrarySyncReport, McpServerSecrets,
};
use crate::core::vault::LocalVault;
use crate::error::{AppError, AppResult};

/// Fully resolved MCP server configuration (including decrypted env/headers) ready for serialization or probing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedMcpServer {
    pub name: String,
    pub transport: String, // "stdio" | "http" | "sse"
    pub command: Option<String>,
    pub args: Vec<String>,
    pub url: Option<String>,
    pub env: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
    pub startup_timeout_sec: Option<i64>,
    pub tool_timeout_sec: Option<i64>,
}

impl ResolvedMcpServer {
    pub fn is_remote(&self) -> bool {
        self.transport == "http" || self.transport == "sse"
    }

    pub fn semantic_hash(&self) -> String {
        let canonical = serde_json::json!({
            "name": self.name,
            "transport": self.transport,
            "command": self.command,
            "args": self.args,
            "url": self.url,
            "env": self.env,
            "headers": self.headers,
            "startupTimeoutSec": self.startup_timeout_sec,
            "toolTimeoutSec": self.tool_timeout_sec,
        });
        sha256_hex(canonical.to_string().as_bytes())
    }

    /// Compares transport & connection details (ignoring optional timeouts that agents may omit).
    pub fn same_endpoint(&self, other: &Self) -> bool {
        if self.transport != other.transport {
            return false;
        }
        if self.is_remote() {
            self.url == other.url && self.headers == other.headers
        } else {
            self.command == other.command && self.args == other.args && self.env == other.env
        }
    }
}

fn is_valid_env_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn extract_whole_env_ref(val: &str) -> Option<&str> {
    let inner = val.strip_prefix("${")?.strip_suffix('}')?;
    is_valid_env_ident(inner).then_some(inner)
}

fn extract_bearer_env_ref(val: &str) -> Option<&str> {
    let rest = val
        .strip_prefix("Bearer ")
        .or_else(|| val.strip_prefix("bearer "))?;
    extract_whole_env_ref(rest.trim())
}

/// Splits headers into Codex's `http_headers`, `bearer_token_env_var`, and `env_http_headers`.
fn split_codex_headers(
    headers: &BTreeMap<String, String>,
) -> (BTreeMap<String, String>, Option<String>, BTreeMap<String, String>) {
    let mut plain = BTreeMap::new();
    let mut bearer_env = None;
    let mut env_headers = BTreeMap::new();

    for (k, v) in headers {
        if k.eq_ignore_ascii_case("authorization") && bearer_env.is_none() {
            if let Some(env_name) = extract_bearer_env_ref(v) {
                bearer_env = Some(env_name.to_owned());
                continue;
            }
        }
        if let Some(env_name) = extract_whole_env_ref(v.trim()) {
            env_headers.insert(k.clone(), env_name.to_owned());
        } else {
            plain.insert(k.clone(), v.clone());
        }
    }
    (plain, bearer_env, env_headers)
}

/// Splits env map into Codex's literal `env` and passthrough `env_vars`.
fn split_codex_env(env: &BTreeMap<String, String>) -> (BTreeMap<String, String>, Vec<String>) {
    let mut plain = BTreeMap::new();
    let mut pass = Vec::new();
    for (k, v) in env {
        if extract_whole_env_ref(v.trim()).is_some_and(|ref_name| ref_name == k) {
            pass.push(k.clone());
        } else {
            plain.insert(k.clone(), v.clone());
        }
    }
    (plain, pass)
}

fn toml_string_map(item: Option<&Item>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(item) = item else {
        return out;
    };
    if let Some(tbl) = item.as_table() {
        for (k, v) in tbl.iter() {
            if let Some(s) = v.as_str() {
                out.insert(k.to_owned(), s.to_owned());
            }
        }
    } else if let Some(inline) = item.as_inline_table() {
        for (k, v) in inline.iter() {
            if let Some(s) = v.as_str() {
                out.insert(k.to_owned(), s.to_owned());
            }
        }
    }
    out
}

fn toml_string_list(item: Option<&Item>) -> Vec<String> {
    let Some(arr) = item.and_then(|i| i.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
        .collect()
}

fn json_string_map(val: Option<&Value>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(obj) = val.and_then(Value::as_object) else {
        return out;
    };
    for (k, v) in obj {
        if let Some(s) = v.as_str() {
            out.insert(k.clone(), s.to_owned());
        } else if !v.is_null() {
            out.insert(k.clone(), v.to_string());
        }
    }
    out
}

fn json_string_list(val: Option<&Value>) -> Vec<String> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
        .collect()
}

fn build_toml_inline_map(map: &BTreeMap<String, String>) -> InlineTable {
    let mut tbl = InlineTable::new();
    for (k, v) in map {
        tbl.insert(k, TomlValue::from(v.as_str()));
    }
    tbl
}

fn build_toml_array(items: &[String]) -> Array {
    let mut arr = Array::new();
    for item in items {
        arr.push(item.as_str());
    }
    arr
}

fn decode_codex_table(name: &str, tbl: &Table) -> Option<ResolvedMcpServer> {
    let startup_timeout_sec = tbl.get("startup_timeout_sec").and_then(|i| i.as_integer());
    let tool_timeout_sec = tbl.get("tool_timeout_sec").and_then(|i| i.as_integer());

    if let Some(url) = tbl.get("url").and_then(|i| i.as_str()) {
        let mut headers = toml_string_map(tbl.get("http_headers"));
        if let Some(bearer_var) = tbl.get("bearer_token_env_var").and_then(|i| i.as_str()) {
            let trimmed = bearer_var.trim();
            if !trimmed.is_empty() {
                headers.insert("Authorization".to_owned(), format!("Bearer ${{{trimmed}}}"));
            }
        }
        for (k, env_var) in toml_string_map(tbl.get("env_http_headers")) {
            if !env_var.trim().is_empty() {
                headers.insert(k, format!("${{{}}}", env_var.trim()));
            }
        }
        return Some(ResolvedMcpServer {
            name: name.to_owned(),
            transport: "http".to_owned(),
            command: None,
            args: Vec::new(),
            url: Some(url.to_owned()),
            env: BTreeMap::new(),
            headers,
            startup_timeout_sec,
            tool_timeout_sec,
        });
    }

    let command = tbl.get("command").and_then(|i| i.as_str())?;
    let args = toml_string_list(tbl.get("args"));
    let mut env = toml_string_map(tbl.get("env"));
    for var_name in toml_string_list(tbl.get("env_vars")) {
        if !var_name.trim().is_empty() {
            env.insert(var_name.clone(), format!("${{{var_name}}}"));
        }
    }
    Some(ResolvedMcpServer {
        name: name.to_owned(),
        transport: "stdio".to_owned(),
        command: Some(command.to_owned()),
        args,
        url: None,
        env,
        headers: BTreeMap::new(),
        startup_timeout_sec,
        tool_timeout_sec,
    })
}

fn decode_json_entry(
    name: &str,
    obj: &Map<String, Value>,
    format: McpFileFormat,
) -> Option<ResolvedMcpServer> {
    let get_str = |k: &str| obj.get(k).and_then(Value::as_str).map(str::trim);
    match format {
        McpFileFormat::AntigravityJson => {
            let url = get_str("serverUrl").or_else(|| get_str("url"));
            if let Some(u) = url.filter(|s| !s.is_empty()) {
                let transport = if get_str("type") == Some("sse") {
                    "sse"
                } else {
                    "http"
                };
                Some(ResolvedMcpServer {
                    name: name.to_owned(),
                    transport: transport.to_owned(),
                    command: None,
                    args: Vec::new(),
                    url: Some(u.to_owned()),
                    env: BTreeMap::new(),
                    headers: json_string_map(obj.get("headers")),
                    startup_timeout_sec: None,
                    tool_timeout_sec: None,
                })
            } else {
                let cmd = get_str("command").filter(|s| !s.is_empty())?;
                Some(ResolvedMcpServer {
                    name: name.to_owned(),
                    transport: "stdio".to_owned(),
                    command: Some(cmd.to_owned()),
                    args: json_string_list(obj.get("args")),
                    url: None,
                    env: json_string_map(obj.get("env")),
                    headers: BTreeMap::new(),
                    startup_timeout_sec: None,
                    tool_timeout_sec: None,
                })
            }
        }
        McpFileFormat::GeminiJson => {
            if let Some(u) = get_str("httpUrl").filter(|s| !s.is_empty()) {
                Some(ResolvedMcpServer {
                    name: name.to_owned(),
                    transport: "http".to_owned(),
                    command: None,
                    args: Vec::new(),
                    url: Some(u.to_owned()),
                    env: BTreeMap::new(),
                    headers: json_string_map(obj.get("headers")),
                    startup_timeout_sec: None,
                    tool_timeout_sec: None,
                })
            } else if let Some(u) = get_str("url").filter(|s| !s.is_empty()) {
                let transport = if get_str("type") == Some("http") {
                    "http"
                } else {
                    "sse"
                };
                Some(ResolvedMcpServer {
                    name: name.to_owned(),
                    transport: transport.to_owned(),
                    command: None,
                    args: Vec::new(),
                    url: Some(u.to_owned()),
                    env: BTreeMap::new(),
                    headers: json_string_map(obj.get("headers")),
                    startup_timeout_sec: None,
                    tool_timeout_sec: None,
                })
            } else {
                let cmd = get_str("command").filter(|s| !s.is_empty())?;
                Some(ResolvedMcpServer {
                    name: name.to_owned(),
                    transport: "stdio".to_owned(),
                    command: Some(cmd.to_owned()),
                    args: json_string_list(obj.get("args")),
                    url: None,
                    env: json_string_map(obj.get("env")),
                    headers: BTreeMap::new(),
                    startup_timeout_sec: None,
                    tool_timeout_sec: None,
                })
            }
        }
        McpFileFormat::ClaudeJson | McpFileFormat::CursorJson => {
            let explicit_type = get_str("type")
                .or_else(|| get_str("transport"))
                .map(str::to_ascii_lowercase);
            let url = get_str("url")
                .or_else(|| get_str("serverUrl"))
                .or_else(|| get_str("httpUrl"));
            if let Some(u) = url.filter(|s| !s.is_empty()) {
                let transport = match explicit_type.as_deref() {
                    Some("sse") => "sse",
                    _ => "http",
                };
                Some(ResolvedMcpServer {
                    name: name.to_owned(),
                    transport: transport.to_owned(),
                    command: None,
                    args: Vec::new(),
                    url: Some(u.to_owned()),
                    env: BTreeMap::new(),
                    headers: json_string_map(obj.get("headers")),
                    startup_timeout_sec: None,
                    tool_timeout_sec: None,
                })
            } else {
                let cmd = get_str("command").filter(|s| !s.is_empty())?;
                Some(ResolvedMcpServer {
                    name: name.to_owned(),
                    transport: "stdio".to_owned(),
                    command: Some(cmd.to_owned()),
                    args: json_string_list(obj.get("args")),
                    url: None,
                    env: json_string_map(obj.get("env")),
                    headers: BTreeMap::new(),
                    startup_timeout_sec: None,
                    tool_timeout_sec: None,
                })
            }
        }
        McpFileFormat::CodexToml => None,
    }
}

/// Reads all recognizable MCP server entries from a single agent config file.
pub fn read_mcp_file(path: &Path, format: McpFileFormat) -> AppResult<BTreeMap<String, ResolvedMcpServer>> {
    let mut out = BTreeMap::new();
    if !path.is_file() {
        return Ok(out);
    }
    let raw = fs::read_to_string(path)?;
    let trimmed = raw.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Ok(out);
    }

    match format {
        McpFileFormat::CodexToml => {
            let doc = trimmed.parse::<DocumentMut>().map_err(|e| {
                AppError::InvalidInput(format!("解析 {} 失败: {e}", path.display()))
            })?;
            if let Some(mcp_table) = doc.get("mcp_servers").and_then(|i| i.as_table()) {
                for (name, item) in mcp_table.iter() {
                    if let Some(tbl) = item.as_table() {
                        if let Some(server) = decode_codex_table(name, tbl) {
                            out.insert(name.to_owned(), server);
                        }
                    }
                }
            }
        }
        _ => {
            let root: Value = serde_json::from_str(trimmed).map_err(|e| {
                AppError::InvalidInput(format!("解析 {} 失败: {e}", path.display()))
            })?;
            if let Some(servers) = root.get("mcpServers").and_then(Value::as_object) {
                for (name, val) in servers {
                    if let Some(obj) = val.as_object() {
                        if let Some(server) = decode_json_entry(name, obj, format) {
                            out.insert(name.to_owned(), server);
                        }
                    }
                }
            }
        }
    }
    Ok(out)
}

/// Mutates an existing or new Codex TOML server table in-place, preserving unknown keys.
fn apply_codex_table_entry(tbl: &mut Table, server: &ResolvedMcpServer) {
    // Clear Switchyard-owned transport fields before writing the active transport shape.
    for key in [
        "command",
        "args",
        "env",
        "env_vars",
        "url",
        "http_headers",
        "bearer_token_env_var",
        "env_http_headers",
        "startup_timeout_sec",
        "tool_timeout_sec",
    ] {
        tbl.remove(key);
    }

    if server.is_remote() {
        if let Some(ref url) = server.url {
            tbl.insert("url", toml_edit::value(url.as_str()));
        }
        let (plain, bearer_env, env_headers) = split_codex_headers(&server.headers);
        if !plain.is_empty() {
            tbl.insert("http_headers", Item::Value(TomlValue::InlineTable(build_toml_inline_map(&plain))));
        }
        if let Some(bearer) = bearer_env {
            tbl.insert("bearer_token_env_var", toml_edit::value(bearer));
        }
        if !env_headers.is_empty() {
            tbl.insert(
                "env_http_headers",
                Item::Value(TomlValue::InlineTable(build_toml_inline_map(&env_headers))),
            );
        }
    } else {
        if let Some(ref cmd) = server.command {
            tbl.insert("command", toml_edit::value(cmd.as_str()));
        }
        tbl.insert("args", Item::Value(TomlValue::Array(build_toml_array(&server.args))));
        let (plain, pass) = split_codex_env(&server.env);
        if !plain.is_empty() {
            tbl.insert("env", Item::Value(TomlValue::InlineTable(build_toml_inline_map(&plain))));
        }
        if !pass.is_empty() {
            tbl.insert("env_vars", Item::Value(TomlValue::Array(build_toml_array(&pass))));
        }
    }

    if let Some(startup) = server.startup_timeout_sec.filter(|&v| v > 0) {
        tbl.insert("startup_timeout_sec", toml_edit::value(startup));
    }
    if let Some(tool) = server.tool_timeout_sec.filter(|&v| v > 0) {
        tbl.insert("tool_timeout_sec", toml_edit::value(tool));
    }
}

/// Mutates an existing or new JSON MCP server object in-place, preserving unknown keys (e.g. `disabled`).
fn apply_json_entry(obj: &mut Map<String, Value>, server: &ResolvedMcpServer, format: McpFileFormat) {
    for key in [
        "type",
        "transport",
        "command",
        "args",
        "env",
        "url",
        "serverUrl",
        "httpUrl",
        "headers",
    ] {
        obj.remove(key);
    }

    let map_to_val = |m: &BTreeMap<String, String>| -> Value {
        let mut out = Map::new();
        for (k, v) in m {
            out.insert(k.clone(), Value::String(v.clone()));
        }
        Value::Object(out)
    };
    let args_val = Value::Array(server.args.iter().cloned().map(Value::String).collect());

    match format {
        McpFileFormat::AntigravityJson => {
            if server.is_remote() {
                if server.transport == "sse" {
                    obj.insert("type".to_owned(), Value::String("sse".to_owned()));
                }
                if let Some(ref u) = server.url {
                    obj.insert("serverUrl".to_owned(), Value::String(u.clone()));
                }
                if !server.headers.is_empty() {
                    obj.insert("headers".to_owned(), map_to_val(&server.headers));
                }
            } else {
                if let Some(ref c) = server.command {
                    obj.insert("command".to_owned(), Value::String(c.clone()));
                }
                obj.insert("args".to_owned(), args_val);
                if !server.env.is_empty() {
                    obj.insert("env".to_owned(), map_to_val(&server.env));
                }
            }
        }
        McpFileFormat::ClaudeJson => {
            obj.insert("type".to_owned(), Value::String(server.transport.clone()));
            if server.is_remote() {
                if let Some(ref u) = server.url {
                    obj.insert("url".to_owned(), Value::String(u.clone()));
                }
                if !server.headers.is_empty() {
                    obj.insert("headers".to_owned(), map_to_val(&server.headers));
                }
            } else {
                if let Some(ref c) = server.command {
                    obj.insert("command".to_owned(), Value::String(c.clone()));
                }
                obj.insert("args".to_owned(), args_val);
                obj.insert("env".to_owned(), map_to_val(&server.env));
            }
        }
        McpFileFormat::CursorJson => {
            if server.is_remote() {
                if let Some(ref u) = server.url {
                    obj.insert("url".to_owned(), Value::String(u.clone()));
                }
                if !server.headers.is_empty() {
                    obj.insert("headers".to_owned(), map_to_val(&server.headers));
                }
            } else {
                if let Some(ref c) = server.command {
                    obj.insert("command".to_owned(), Value::String(c.clone()));
                }
                obj.insert("args".to_owned(), args_val);
                if !server.env.is_empty() {
                    obj.insert("env".to_owned(), map_to_val(&server.env));
                }
            }
        }
        McpFileFormat::GeminiJson => {
            if server.transport == "http" {
                if let Some(ref u) = server.url {
                    obj.insert("httpUrl".to_owned(), Value::String(u.clone()));
                }
                if !server.headers.is_empty() {
                    obj.insert("headers".to_owned(), map_to_val(&server.headers));
                }
            } else if server.transport == "sse" {
                if let Some(ref u) = server.url {
                    obj.insert("url".to_owned(), Value::String(u.clone()));
                }
                if !server.headers.is_empty() {
                    obj.insert("headers".to_owned(), map_to_val(&server.headers));
                }
            } else {
                if let Some(ref c) = server.command {
                    obj.insert("command".to_owned(), Value::String(c.clone()));
                }
                obj.insert("args".to_owned(), args_val);
                if !server.env.is_empty() {
                    obj.insert("env".to_owned(), map_to_val(&server.env));
                }
            }
        }
        McpFileFormat::CodexToml => {}
    }
}

/// Reconciles one native MCP config file (global or project) against the desired server list,
/// using strict ownership records so non-Switchyard entries are never overwritten or deleted.
#[allow(clippy::too_many_arguments)]
pub fn reconcile_mcp_file(
    db: &Database,
    app_data_dir: &Path,
    scope_key: &str,
    agent_label: &str,
    target_path: &Path,
    format: McpFileFormat,
    desired: &[ResolvedMcpServer],
    report: &mut LibrarySyncReport,
) -> AppResult<()> {
    let target_str = target_path.display().to_string();
    let applied_all = db.list_library_applied(scope_key, "mcp")?;
    let applied_here: HashMap<String, AppliedRecord> = applied_all
        .into_iter()
        .filter(|r| r.target_path == target_str)
        .map(|r| (r.item_name.clone(), r))
        .collect();

    // Filter unsupported transports (e.g., Codex does not support legacy SSE).
    let mut active_desired: Vec<&ResolvedMcpServer> = Vec::new();
    for srv in desired {
        if format == McpFileFormat::CodexToml && srv.transport == "sse" {
            report.warnings.push(format!(
                "{agent_label} 不支持 SSE 协议，已跳过 MCP 服务器「{}」",
                srv.name
            ));
            continue;
        }
        active_desired.push(srv);
    }

    // Nothing desired and nothing previously applied -> never touch or create the file.
    if active_desired.is_empty() && applied_here.is_empty() {
        return Ok(());
    }

    let existed = target_path.is_file();
    let before_bytes = if existed {
        fs::read(target_path)?
    } else {
        Vec::new()
    };
    let existing_parsed = match read_mcp_file(target_path, format) {
        Ok(map) => map,
        Err(err) => {
            report.warnings.push(format!(
                "无法解析 {agent_label} 配置文件 ({})，已保持原样：{err}",
                target_path.display()
            ));
            return Ok(());
        }
    };

    let desired_names: HashSet<&str> = active_desired.iter().map(|s| s.name.as_str()).collect();
    let to_remove: Vec<String> = applied_here
        .keys()
        .filter(|name| !desired_names.contains(name.as_str()))
        .cloned()
        .collect();

    let mut to_write: Vec<&ResolvedMcpServer> = Vec::new();
    for srv in &active_desired {
        let is_owned = applied_here.contains_key(&srv.name);
        if !is_owned {
            if let Some(existing_entry) = existing_parsed.get(&srv.name) {
                if !existing_entry.same_endpoint(srv) {
                    report.skipped.push(format!(
                        "{agent_label} 已存在同名手动 MCP「{}」，已保留原配置未覆盖",
                        srv.name
                    ));
                    continue;
                }
            }
        }
        to_write.push(srv);
    }

    let after_bytes = match format {
        McpFileFormat::CodexToml => {
            let before_str = String::from_utf8_lossy(&before_bytes);
            let mut doc = if before_str.trim().is_empty() {
                DocumentMut::new()
            } else {
                before_str
                    .trim_start_matches('\u{feff}')
                    .parse::<DocumentMut>()
                    .map_err(|e| AppError::InvalidInput(format!("解析 TOML 失败: {e}")))?
            };

            if !to_write.is_empty() && doc.get("mcp_servers").is_none() {
                let mut t = Table::new();
                t.set_implicit(true);
                doc.insert("mcp_servers", Item::Table(t));
            }
            if let Some(mcp_table) = doc.get_mut("mcp_servers").and_then(|i| i.as_table_mut()) {
                for name in &to_remove {
                    mcp_table.remove(name);
                }
                for srv in &to_write {
                    if !mcp_table.contains_key(&srv.name) {
                        mcp_table.insert(&srv.name, Item::Table(Table::new()));
                    }
                    if let Some(entry_tbl) = mcp_table.get_mut(&srv.name).and_then(|i| i.as_table_mut())
                    {
                        apply_codex_table_entry(entry_tbl, srv);
                    }
                }
            }
            doc.to_string().into_bytes()
        }
        _ => {
            let before_str = String::from_utf8_lossy(&before_bytes);
            let trimmed = before_str.trim_start_matches('\u{feff}').trim();
            let mut root: Value = if trimmed.is_empty() {
                Value::Object(Map::new())
            } else {
                serde_json::from_str(trimmed)
                    .map_err(|e| AppError::InvalidInput(format!("解析 JSON 失败: {e}")))?
            };
            let root_obj = root.as_object_mut().ok_or_else(|| {
                AppError::InvalidInput(format!("{} 顶层不是 JSON 对象", target_path.display()))
            })?;
            if !root_obj.contains_key("mcpServers") {
                if to_write.is_empty() {
                    // Nothing to add and no mcpServers section exists.
                    for name in &to_remove {
                        db.remove_library_applied(scope_key, "mcp", &target_str, name)?;
                    }
                    return Ok(());
                }
                root_obj.insert("mcpServers".to_owned(), Value::Object(Map::new()));
            }
            let servers_obj = root_obj
                .get_mut("mcpServers")
                .and_then(Value::as_object_mut)
                .ok_or_else(|| {
                    AppError::InvalidInput(format!("{} 的 mcpServers 不是对象", target_path.display()))
                })?;

            for name in &to_remove {
                servers_obj.remove(name);
            }
            for srv in &to_write {
                let entry = servers_obj
                    .entry(srv.name.clone())
                    .or_insert_with(|| Value::Object(Map::new()));
                if !entry.is_object() {
                    *entry = Value::Object(Map::new());
                }
                if let Some(obj) = entry.as_object_mut() {
                    apply_json_entry(obj, srv, format);
                }
            }
            let mut rendered = serde_json::to_string_pretty(&root)?;
            rendered.push('\n');
            rendered.into_bytes()
        }
    };

    let bytes_changed = !existed || before_bytes != after_bytes;
    if bytes_changed {
        if existed {
            let backup = create_config_backup(
                app_data_dir,
                agent_label,
                scope_key,
                target_path,
                &format!("library_mcp_sync:{agent_label}"),
            )?;
            let _ = db.record_backup(&backup);
            report.backups_created += 1;
        }
        write_config_atomic(target_path, &after_bytes)?;
        report.written_files.push(target_str.clone());
    }

    let mode = if format == McpFileFormat::CodexToml {
        "toml"
    } else {
        "json"
    };
    for name in &to_remove {
        db.remove_library_applied(scope_key, "mcp", &target_str, name)?;
    }
    for srv in &to_write {
        db.upsert_library_applied(
            scope_key,
            "mcp",
            &target_str,
            &srv.name,
            &srv.semantic_hash(),
            mode,
        )?;
    }

    Ok(())
}

/// Scans all detected agents' global MCP config files to discover existing servers.
pub fn scan_agent_mcp_servers_in(
    db: &Database,
    home: &Path,
    check_system: bool,
) -> AppResult<Vec<DiscoveredAgentMcp>> {
    let bound = db.collect_bound_library_agent_ids()?;
    let agents = visible_agents_in(home, &bound, check_system);
    let existing_lib: HashSet<String> = db
        .list_library_mcp_records()?
        .into_iter()
        .map(|s| s.name.to_ascii_lowercase())
        .collect();

    let mut grouped: BTreeMap<String, (ResolvedMcpServer, Vec<String>, Vec<String>)> =
        BTreeMap::new();

    for info in &agents {
        let Some(id) = AgentId::parse(&info.id) else {
            continue;
        };
        let target = target_for_in(id, home, check_system);
        let Ok(found) = read_mcp_file(&target.mcp_path, target.mcp_format) else {
            continue;
        };
        let path_str = target.mcp_path.display().to_string();
        for (name, srv) in found {
            // Skip Magpie's internal hub stub if user previously used Magpie MCP router.
            if name == "magpie" {
                continue;
            }
            let key = name.to_ascii_lowercase();
            grouped
                .entry(key)
                .and_modify(|(_, agent_ids, paths)| {
                    if !agent_ids.contains(&info.id) {
                        agent_ids.push(info.id.clone());
                    }
                    if !paths.contains(&path_str) {
                        paths.push(path_str.clone());
                    }
                })
                .or_insert_with(|| (srv, vec![info.id.clone()], vec![path_str.clone()]));
        }
    }

    let mut out = Vec::with_capacity(grouped.len());
    for (key, (srv, found_in_agents, source_paths)) in grouped {
        out.push(DiscoveredAgentMcp {
            name: srv.name,
            transport: srv.transport,
            command: srv.command,
            args: srv.args,
            url: srv.url,
            env_keys: srv.env.keys().cloned().collect(),
            header_keys: srv.headers.keys().cloned().collect(),
            found_in_agents,
            source_paths,
            already_in_library: existing_lib.contains(&key),
        });
    }
    Ok(out)
}

/// Discovered MCP server ready to adopt into Switchyard's library along with all agents that have it.
pub struct DiscoveredMcpForAdoption {
    pub server: ResolvedMcpServer,
    pub agent_ids: Vec<String>,
}

/// Reads the full resolved server definition (including env/headers) for a discovered server name
/// from the first matching detected agent config file, along with all agents that currently have it.
pub fn read_discovered_mcp_for_adoption_in(
    home: &Path,
    server_name: &str,
    check_system: bool,
) -> AppResult<Option<DiscoveredMcpForAdoption>> {
    let mut matched_srv: Option<ResolvedMcpServer> = None;
    let mut agent_ids = Vec::new();

    for id in AgentId::ALL {
        let target = target_for_in(id, home, check_system);
        let Ok(found) = read_mcp_file(&target.mcp_path, target.mcp_format) else {
            continue;
        };
        if let Some((_, srv)) = found
            .into_iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(server_name))
        {
            if matched_srv.is_none() {
                matched_srv = Some(srv);
            }
            agent_ids.push(id.as_str().to_owned());
        }
    }

    Ok(matched_srv.map(|server| DiscoveredMcpForAdoption { server, agent_ids }))
}

/// Builds a `ResolvedMcpServer` from a DB record and LocalVault secrets.
pub fn resolve_stored_mcp(
    rec: &crate::core::library::store::StoredMcpRecord,
    vault: &LocalVault,
) -> AppResult<ResolvedMcpServer> {
    let secrets: McpServerSecrets = load_mcp_secrets(vault, rec.secret_ref.as_deref())?;
    Ok(ResolvedMcpServer {
        name: rec.name.clone(),
        transport: rec.transport.clone(),
        command: rec.command.clone(),
        args: rec.args.clone(),
        url: rec.url.clone(),
        env: secrets.env,
        headers: secrets.headers,
        startup_timeout_sec: rec.startup_timeout_sec,
        tool_timeout_sec: rec.tool_timeout_sec,
    })
}

/// Parses a user-pasted JSON snippet (either `{"mcpServers": {...}}`, `{"name": {...}}`, or a single server object)
/// into one or more `ResolvedMcpServer` definitions for quick UI entry.
pub fn parse_mcp_json_snippet(raw: &str) -> AppResult<Vec<ResolvedMcpServer>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput("请先粘贴 MCP JSON 配置片段".to_owned()));
    }
    let val: Value = serde_json::from_str(trimmed)
        .map_err(|e| AppError::InvalidInput(format!("JSON 解析失败: {e}")))?;
    let Some(obj) = val.as_object() else {
        return Err(AppError::InvalidInput("需要粘贴 JSON 对象格式".to_owned()));
    };

    let mut out = Vec::new();
    // Shape 1: { "mcpServers": { "foo": { ... } } }
    if let Some(servers) = obj.get("mcpServers").and_then(Value::as_object) {
        for (name, entry) in servers {
            if let Some(entry_obj) = entry.as_object() {
                if let Some(srv) = decode_json_entry(name, entry_obj, McpFileFormat::ClaudeJson) {
                    out.push(srv);
                }
            }
        }
        if !out.is_empty() {
            return Ok(out);
        }
    }

    // Shape 2: single server object { "command": ..., "args": ... } or { "url": ... }
    if obj.contains_key("command")
        || obj.contains_key("url")
        || obj.contains_key("serverUrl")
        || obj.contains_key("httpUrl")
    {
        if let Some(srv) = decode_json_entry("mcp-server", obj, McpFileFormat::ClaudeJson) {
            return Ok(vec![srv]);
        }
    }

    // Shape 3: map of serverName -> serverObject { "dbx": { "command": ... } }
    for (name, entry) in obj {
        if let Some(entry_obj) = entry.as_object() {
            if let Some(srv) = decode_json_entry(name, entry_obj, McpFileFormat::ClaudeJson) {
                out.push(srv);
            }
        }
    }

    if out.is_empty() {
        return Err(AppError::InvalidInput(
            "未在 JSON 中识别出有效的 MCP 服务器定义（需包含 command 或 url/serverUrl）"
                .to_owned(),
        ));
    }
    Ok(out)
}
