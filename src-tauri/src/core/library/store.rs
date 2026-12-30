//! SQLite persistence layer for Switchyard's Resource Library (MCP servers, Skills, Projects, Applied ownership).

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use chrono::Utc;
use rusqlite::{params, OptionalExtension};
use uuid::Uuid;

use crate::core::db::Database;
use crate::core::library::agents::normalize_agent_ids;
use crate::core::library::{
    load_mcp_secrets, save_mcp_secrets, validate_mcp_request, AppliedRecord, LibraryProjectSummary,
    McpHealthResult, McpServerDetail, McpServerSecrets, McpServerSummary, McpToolInfo,
    SaveMcpServerRequest, SkillSummary,
};
use crate::core::vault::LocalVault;
use crate::error::{AppError, AppResult};

#[derive(Debug, Clone)]
pub struct StoredMcpRecord {
    pub id: String,
    pub name: String,
    pub transport: String,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub url: Option<String>,
    pub secret_ref: Option<String>,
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

impl StoredMcpRecord {
    pub fn to_summary(&self, secrets: &McpServerSecrets) -> McpServerSummary {
        McpServerSummary {
            id: self.id.clone(),
            name: self.name.clone(),
            transport: self.transport.clone(),
            command: self.command.clone(),
            args: self.args.clone(),
            url: self.url.clone(),
            env_keys: secrets.env.keys().cloned().collect(),
            header_keys: secrets.headers.keys().cloned().collect(),
            has_secrets: self.has_secrets || !secrets.is_empty(),
            enabled: self.enabled,
            agents: self.agents.clone(),
            note: self.note.clone(),
            startup_timeout_sec: self.startup_timeout_sec,
            tool_timeout_sec: self.tool_timeout_sec,
            sort_order: self.sort_order,
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
        }
    }
}

pub struct CreateSkillRecord<'a> {
    pub name: &'a str,
    pub description: Option<&'a str>,
    pub source_type: &'a str,
    pub source_url: Option<&'a str>,
    pub source_ref: Option<&'a str>,
    pub source_subpath: Option<&'a str>,
    pub storage_path: &'a str,
    pub content_hash: &'a str,
    pub enabled: bool,
    pub agents: &'a [String],
    pub note: Option<&'a str>,
}

fn parse_string_vec(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}

fn parse_bindings_map(raw: &str) -> BTreeMap<String, Vec<String>> {
    serde_json::from_str::<BTreeMap<String, Vec<String>>>(raw).unwrap_or_default()
}

fn clean_opt(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToOwned::to_owned)
}

impl Database {
    // -------------------------------------------------------------------------
    // MCP Servers
    // -------------------------------------------------------------------------

    pub fn list_library_mcp_records(&self) -> AppResult<Vec<StoredMcpRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, transport, command, args_json, url, secret_ref, has_secrets,
                    enabled, agents_json, note, startup_timeout_sec, tool_timeout_sec,
                    sort_order, created_at, updated_at
             FROM library_mcp_servers
             ORDER BY sort_order ASC, LOWER(name) ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let args_raw: String = row.get(4)?;
            let agents_raw: String = row.get(9)?;
            Ok(StoredMcpRecord {
                id: row.get(0)?,
                name: row.get(1)?,
                transport: row.get(2)?,
                command: row.get(3)?,
                args: parse_string_vec(&args_raw),
                url: row.get(5)?,
                secret_ref: row.get(6)?,
                has_secrets: row.get::<_, i64>(7)? != 0,
                enabled: row.get::<_, i64>(8)? != 0,
                agents: normalize_agent_ids(&parse_string_vec(&agents_raw)),
                note: row.get(10)?,
                startup_timeout_sec: row.get(11)?,
                tool_timeout_sec: row.get(12)?,
                sort_order: row.get(13)?,
                created_at: row.get(14)?,
                updated_at: row.get(15)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn list_library_mcp_summaries(&self, vault: &LocalVault) -> AppResult<Vec<McpServerSummary>> {
        let records = self.list_library_mcp_records()?;
        let mut out = Vec::with_capacity(records.len());
        for rec in records {
            let secrets = load_mcp_secrets(vault, rec.secret_ref.as_deref()).unwrap_or_default();
            out.push(rec.to_summary(&secrets));
        }
        Ok(out)
    }

    pub fn get_library_mcp_record(&self, id: &str) -> AppResult<StoredMcpRecord> {
        self.conn
            .query_row(
                "SELECT id, name, transport, command, args_json, url, secret_ref, has_secrets,
                        enabled, agents_json, note, startup_timeout_sec, tool_timeout_sec,
                        sort_order, created_at, updated_at
                 FROM library_mcp_servers WHERE id = ?1",
                params![id],
                |row| {
                    let args_raw: String = row.get(4)?;
                    let agents_raw: String = row.get(9)?;
                    Ok(StoredMcpRecord {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        transport: row.get(2)?,
                        command: row.get(3)?,
                        args: parse_string_vec(&args_raw),
                        url: row.get(5)?,
                        secret_ref: row.get(6)?,
                        has_secrets: row.get::<_, i64>(7)? != 0,
                        enabled: row.get::<_, i64>(8)? != 0,
                        agents: normalize_agent_ids(&parse_string_vec(&agents_raw)),
                        note: row.get(10)?,
                        startup_timeout_sec: row.get(11)?,
                        tool_timeout_sec: row.get(12)?,
                        sort_order: row.get(13)?,
                        created_at: row.get(14)?,
                        updated_at: row.get(15)?,
                    })
                },
            )
            .optional()?
            .ok_or_else(|| AppError::NotFound(format!("未找到 MCP 服务器: {id}")))
    }

    pub fn find_library_mcp_by_name(&self, name: &str) -> AppResult<Option<StoredMcpRecord>> {
        let records = self.list_library_mcp_records()?;
        Ok(records
            .into_iter()
            .find(|r| r.name.eq_ignore_ascii_case(name.trim())))
    }

    pub fn get_library_mcp_detail(&self, vault: &LocalVault, id: &str) -> AppResult<McpServerDetail> {
        let rec = self.get_library_mcp_record(id)?;
        let secrets = load_mcp_secrets(vault, rec.secret_ref.as_deref())?;
        Ok(McpServerDetail {
            summary: rec.to_summary(&secrets),
            env: secrets.env,
            headers: secrets.headers,
        })
    }

    pub fn save_library_mcp_server(
        &self,
        vault: &LocalVault,
        req: &SaveMcpServerRequest,
    ) -> AppResult<McpServerSummary> {
        let (name, transport) = validate_mcp_request(req)?;
        let now = Utc::now().to_rfc3339();
        let agents = normalize_agent_ids(&req.agents);
        let agents_json = serde_json::to_string(&agents)?;

        let (command, args, url, secrets) = if transport == "stdio" {
            let clean_args: Vec<String> = req.args.iter().map(|s| s.to_owned()).collect();
            let s = McpServerSecrets {
                env: req.env.clone(),
                headers: BTreeMap::new(),
            }
            .normalized();
            (clean_opt(req.command.as_deref()), clean_args, None, s)
        } else {
            let s = McpServerSecrets {
                env: BTreeMap::new(),
                headers: req.headers.clone(),
            }
            .normalized();
            (None, Vec::new(), clean_opt(req.url.as_deref()), s)
        };
        let args_json = serde_json::to_string(&args)?;
        let note = clean_opt(req.note.as_deref());
        let startup_timeout_sec = req.startup_timeout_sec.filter(|&v| v > 0);
        let tool_timeout_sec = req.tool_timeout_sec.filter(|&v| v > 0);

        if let Some(ref id) = req.id {
            let existing = self.get_library_mcp_record(id)?;
            // Reject renaming onto another server's name.
            if let Some(dup) = self.find_library_mcp_by_name(&name)? {
                if dup.id != existing.id {
                    return Err(AppError::InvalidInput(format!(
                        "已存在同名 MCP 服务器: {name}"
                    )));
                }
            }
            let secret_ref = save_mcp_secrets(vault, existing.secret_ref.as_deref(), &secrets)?;
            self.conn.execute(
                "UPDATE library_mcp_servers
                 SET name = ?1, transport = ?2, command = ?3, args_json = ?4, url = ?5,
                     secret_ref = ?6, has_secrets = ?7, enabled = ?8, agents_json = ?9,
                     note = ?10, startup_timeout_sec = ?11, tool_timeout_sec = ?12,
                     updated_at = ?13
                 WHERE id = ?14",
                params![
                    name,
                    transport,
                    command,
                    args_json,
                    url,
                    secret_ref,
                    i64::from(!secrets.is_empty()),
                    i64::from(req.enabled),
                    agents_json,
                    note,
                    startup_timeout_sec,
                    tool_timeout_sec,
                    now,
                    id,
                ],
            )?;
            let updated = self.get_library_mcp_record(id)?;
            Ok(updated.to_summary(&secrets))
        } else {
            if self.find_library_mcp_by_name(&name)?.is_some() {
                return Err(AppError::InvalidInput(format!(
                    "已存在同名 MCP 服务器: {name}"
                )));
            }
            let id = format!("mcp_{}", Uuid::new_v4().simple());
            let secret_ref = save_mcp_secrets(vault, None, &secrets)?;
            let next_order: i64 = self
                .conn
                .query_row(
                    "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM library_mcp_servers",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            self.conn.execute(
                "INSERT INTO library_mcp_servers
                    (id, name, transport, command, args_json, url, secret_ref, has_secrets,
                     enabled, agents_json, note, startup_timeout_sec, tool_timeout_sec,
                     sort_order, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                params![
                    id,
                    name,
                    transport,
                    command,
                    args_json,
                    url,
                    secret_ref,
                    i64::from(!secrets.is_empty()),
                    i64::from(req.enabled),
                    agents_json,
                    note,
                    startup_timeout_sec,
                    tool_timeout_sec,
                    next_order,
                    now,
                    now,
                ],
            )?;
            let created = self.get_library_mcp_record(&id)?;
            Ok(created.to_summary(&secrets))
        }
    }

    pub fn set_library_mcp_enabled(&self, id: &str, enabled: bool) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        let changed = self.conn.execute(
            "UPDATE library_mcp_servers SET enabled = ?1, updated_at = ?2 WHERE id = ?3",
            params![i64::from(enabled), now, id],
        )?;
        if changed == 0 {
            return Err(AppError::NotFound(format!("未找到 MCP 服务器: {id}")));
        }
        Ok(())
    }

    pub fn set_library_mcp_agents(&self, id: &str, agents: &[String]) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        let normalized = normalize_agent_ids(agents);
        let agents_json = serde_json::to_string(&normalized)?;
        let changed = self.conn.execute(
            "UPDATE library_mcp_servers SET agents_json = ?1, updated_at = ?2 WHERE id = ?3",
            params![agents_json, now, id],
        )?;
        if changed == 0 {
            return Err(AppError::NotFound(format!("未找到 MCP 服务器: {id}")));
        }
        Ok(())
    }

    pub fn delete_library_mcp_server(&self, vault: &LocalVault, id: &str) -> AppResult<StoredMcpRecord> {
        let existing = self.get_library_mcp_record(id)?;
        if let Some(ref r) = existing.secret_ref {
            let _ = vault.delete(r);
        }
        self.conn
            .execute("DELETE FROM library_mcp_health WHERE server_id = ?1", params![id])?;
        self.conn.execute("DELETE FROM library_mcp_servers WHERE id = ?1", params![id])?;
        // Also strip bindings referencing this server from all projects.
        for proj in self.list_library_projects()? {
            if proj.mcp_bindings.contains_key(id) {
                let mut next = proj.mcp_bindings;
                next.remove(id);
                self.update_library_project_bindings(&proj.id, &next, &proj.skill_bindings)?;
            }
        }
        Ok(existing)
    }

    // -------------------------------------------------------------------------
    // MCP Health Cache
    // -------------------------------------------------------------------------

    pub fn list_library_mcp_health(&self) -> AppResult<BTreeMap<String, McpHealthResult>> {
        let mut stmt = self.conn.prepare(
            "SELECT h.server_id, s.name, h.state, h.tools_count, h.tools_json,
                    h.why, h.detail, h.latency_ms, h.checked_at
             FROM library_mcp_health h
             INNER JOIN library_mcp_servers s ON s.id = h.server_id",
        )?;
        let rows = stmt.query_map([], |row| {
            let tools_raw: String = row.get(4)?;
            let tools = serde_json::from_str::<Vec<McpToolInfo>>(&tools_raw).unwrap_or_default();
            let tools_count = usize::try_from(row.get::<_, i64>(3)?.max(0)).unwrap_or(0);
            let latency_ms = u64::try_from(row.get::<_, i64>(7)?.max(0)).unwrap_or(0);
            Ok(McpHealthResult {
                server_id: row.get(0)?,
                server_name: row.get(1)?,
                state: row.get(2)?,
                tools_count,
                tools,
                why: row.get(5)?,
                detail: row.get(6)?,
                latency_ms,
                checked_at: row.get(8)?,
            })
        })?;
        let mut out = BTreeMap::new();
        for item in rows {
            let res = item?;
            out.insert(res.server_id.clone(), res);
        }
        Ok(out)
    }

    pub fn upsert_library_mcp_health(
        &self,
        config_hash: &str,
        result: &McpHealthResult,
    ) -> AppResult<()> {
        let exists: bool = self
            .conn
            .query_row(
                "SELECT 1 FROM library_mcp_servers WHERE id = ?1",
                params![result.server_id],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        if !exists {
            return Ok(());
        }
        let tools_json = serde_json::to_string(&result.tools)?;
        let tools_count = i64::try_from(result.tools_count).unwrap_or(i64::MAX);
        let latency_ms = i64::try_from(result.latency_ms).unwrap_or(i64::MAX);
        self.conn.execute(
            "INSERT INTO library_mcp_health
                (server_id, config_hash, state, tools_count, tools_json, why, detail, latency_ms, checked_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(server_id) DO UPDATE SET
                config_hash = excluded.config_hash,
                state = excluded.state,
                tools_count = excluded.tools_count,
                tools_json = excluded.tools_json,
                why = excluded.why,
                detail = excluded.detail,
                latency_ms = excluded.latency_ms,
                checked_at = excluded.checked_at",
            params![
                result.server_id,
                config_hash,
                result.state,
                tools_count,
                tools_json,
                result.why,
                result.detail,
                latency_ms,
                result.checked_at,
            ],
        )?;
        Ok(())
    }

    pub fn delete_library_mcp_health(&self, server_id: &str) -> AppResult<()> {
        self.conn.execute(
            "DELETE FROM library_mcp_health WHERE server_id = ?1",
            params![server_id],
        )?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Skills
    // -------------------------------------------------------------------------

    pub fn list_library_skills(&self) -> AppResult<Vec<SkillSummary>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, description, source_type, source_url, source_ref, source_subpath,
                    storage_path, content_hash, enabled, agents_json, note, created_at, updated_at
             FROM library_skills
             ORDER BY LOWER(name) ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let agents_raw: String = row.get(10)?;
            Ok(SkillSummary {
                id: row.get(0)?,
                name: row.get(1)?,
                description: row.get(2)?,
                source_type: row.get(3)?,
                source_url: row.get(4)?,
                source_ref: row.get(5)?,
                source_subpath: row.get(6)?,
                storage_path: row.get(7)?,
                content_hash: row.get(8)?,
                enabled: row.get::<_, i64>(9)? != 0,
                agents: normalize_agent_ids(&parse_string_vec(&agents_raw)),
                note: row.get(11)?,
                created_at: row.get(12)?,
                updated_at: row.get(13)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn get_library_skill(&self, id: &str) -> AppResult<SkillSummary> {
        self.list_library_skills()?
            .into_iter()
            .find(|s| s.id == id)
            .ok_or_else(|| AppError::NotFound(format!("未找到技能: {id}")))
    }

    pub fn find_library_skill_by_name(&self, name: &str) -> AppResult<Option<SkillSummary>> {
        Ok(self
            .list_library_skills()?
            .into_iter()
            .find(|s| s.name.eq_ignore_ascii_case(name.trim())))
    }

    pub fn upsert_library_skill(&self, input: &CreateSkillRecord<'_>) -> AppResult<SkillSummary> {
        let now = Utc::now().to_rfc3339();
        let agents = normalize_agent_ids(input.agents);
        let agents_json = serde_json::to_string(&agents)?;

        if let Some(existing) = self.find_library_skill_by_name(input.name)? {
            self.conn.execute(
                "UPDATE library_skills
                 SET description = ?1, source_type = ?2, source_url = ?3, source_ref = ?4,
                     source_subpath = ?5, storage_path = ?6, content_hash = ?7, enabled = ?8,
                     agents_json = ?9, note = COALESCE(?10, note), updated_at = ?11
                 WHERE id = ?12",
                params![
                    clean_opt(input.description),
                    input.source_type,
                    clean_opt(input.source_url),
                    clean_opt(input.source_ref),
                    clean_opt(input.source_subpath),
                    input.storage_path,
                    input.content_hash,
                    i64::from(input.enabled),
                    agents_json,
                    clean_opt(input.note),
                    now,
                    existing.id,
                ],
            )?;
            return self.get_library_skill(&existing.id);
        }

        let id = format!("skl_{}", Uuid::new_v4().simple());
        self.conn.execute(
            "INSERT INTO library_skills
                (id, name, description, source_type, source_url, source_ref, source_subpath,
                 storage_path, content_hash, enabled, agents_json, note, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                id,
                input.name,
                clean_opt(input.description),
                input.source_type,
                clean_opt(input.source_url),
                clean_opt(input.source_ref),
                clean_opt(input.source_subpath),
                input.storage_path,
                input.content_hash,
                i64::from(input.enabled),
                agents_json,
                clean_opt(input.note),
                now,
                now,
            ],
        )?;
        self.get_library_skill(&id)
    }

    pub fn set_library_skill_enabled(&self, id: &str, enabled: bool) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        let changed = self.conn.execute(
            "UPDATE library_skills SET enabled = ?1, updated_at = ?2 WHERE id = ?3",
            params![i64::from(enabled), now, id],
        )?;
        if changed == 0 {
            return Err(AppError::NotFound(format!("未找到技能: {id}")));
        }
        Ok(())
    }

    pub fn set_library_skill_agents(&self, id: &str, agents: &[String]) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        let normalized = normalize_agent_ids(agents);
        let agents_json = serde_json::to_string(&normalized)?;
        let changed = self.conn.execute(
            "UPDATE library_skills SET agents_json = ?1, updated_at = ?2 WHERE id = ?3",
            params![agents_json, now, id],
        )?;
        if changed == 0 {
            return Err(AppError::NotFound(format!("未找到技能: {id}")));
        }
        Ok(())
    }

    pub fn update_library_skill_note(&self, id: &str, note: Option<&str>) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        let changed = self.conn.execute(
            "UPDATE library_skills SET note = ?1, updated_at = ?2 WHERE id = ?3",
            params![clean_opt(note), now, id],
        )?;
        if changed == 0 {
            return Err(AppError::NotFound(format!("未找到技能: {id}")));
        }
        Ok(())
    }

    pub fn update_library_skill_digest(
        &self,
        id: &str,
        description: Option<&str>,
        content_hash: &str,
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "UPDATE library_skills SET description = ?1, content_hash = ?2, updated_at = ?3 WHERE id = ?4",
            params![clean_opt(description), content_hash, now, id],
        )?;
        Ok(())
    }

    pub fn delete_library_skill(&self, id: &str) -> AppResult<SkillSummary> {
        let existing = self.get_library_skill(id)?;
        self.conn
            .execute("DELETE FROM library_skills WHERE id = ?1", params![id])?;
        for proj in self.list_library_projects()? {
            if proj.skill_bindings.contains_key(id) {
                let mut next = proj.skill_bindings;
                next.remove(id);
                self.update_library_project_bindings(&proj.id, &proj.mcp_bindings, &next)?;
            }
        }
        Ok(existing)
    }

    // -------------------------------------------------------------------------
    // Projects
    // -------------------------------------------------------------------------

    pub fn list_library_projects(&self) -> AppResult<Vec<LibraryProjectSummary>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, root_path, mcp_bindings_json, skill_bindings_json, created_at, updated_at
             FROM library_projects
             ORDER BY LOWER(name) ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let root_path: String = row.get(2)?;
            let mcp_raw: String = row.get(3)?;
            let skill_raw: String = row.get(4)?;
            Ok(LibraryProjectSummary {
                id: row.get(0)?,
                name: row.get(1)?,
                exists: Path::new(&root_path).is_dir(),
                root_path,
                mcp_bindings: parse_bindings_map(&mcp_raw),
                skill_bindings: parse_bindings_map(&skill_raw),
                created_at: row.get(5)?,
                updated_at: row.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn get_library_project(&self, id: &str) -> AppResult<LibraryProjectSummary> {
        self.list_library_projects()?
            .into_iter()
            .find(|p| p.id == id)
            .ok_or_else(|| AppError::NotFound(format!("未找到项目: {id}")))
    }

    pub fn create_library_project(
        &self,
        root_path: &Path,
        display_name: Option<&str>,
    ) -> AppResult<LibraryProjectSummary> {
        if !root_path.is_dir() {
            return Err(AppError::InvalidInput(format!(
                "项目目录不存在: {}",
                root_path.display()
            )));
        }
        let canonical = root_path
            .canonicalize()
            .unwrap_or_else(|_| root_path.to_path_buf());
        let root_str = canonical.display().to_string();
        if self
            .list_library_projects()?
            .iter()
            .any(|p| p.root_path == root_str)
        {
            return Err(AppError::InvalidInput("该项目目录已在列表中".to_owned()));
        }
        let name = clean_opt(display_name).unwrap_or_else(|| {
            canonical
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("project")
                .to_owned()
        });
        let id = format!("prj_{}", Uuid::new_v4().simple());
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO library_projects
                (id, name, root_path, mcp_bindings_json, skill_bindings_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, '{}', '{}', ?4, ?5)",
            params![id, name, root_str, now, now],
        )?;
        self.get_library_project(&id)
    }

    pub fn update_library_project_bindings(
        &self,
        id: &str,
        mcp_bindings: &BTreeMap<String, Vec<String>>,
        skill_bindings: &BTreeMap<String, Vec<String>>,
    ) -> AppResult<LibraryProjectSummary> {
        let mut clean_mcp = BTreeMap::new();
        for (k, v) in mcp_bindings {
            let norm = normalize_agent_ids(v);
            if !norm.is_empty() {
                clean_mcp.insert(k.clone(), norm);
            }
        }
        let mut clean_skills = BTreeMap::new();
        for (k, v) in skill_bindings {
            let norm = normalize_agent_ids(v);
            if !norm.is_empty() {
                clean_skills.insert(k.clone(), norm);
            }
        }
        let now = Utc::now().to_rfc3339();
        let changed = self.conn.execute(
            "UPDATE library_projects
             SET mcp_bindings_json = ?1, skill_bindings_json = ?2, updated_at = ?3
             WHERE id = ?4",
            params![
                serde_json::to_string(&clean_mcp)?,
                serde_json::to_string(&clean_skills)?,
                now,
                id,
            ],
        )?;
        if changed == 0 {
            return Err(AppError::NotFound(format!("未找到项目: {id}")));
        }
        self.get_library_project(id)
    }

    pub fn delete_library_project(&self, id: &str) -> AppResult<LibraryProjectSummary> {
        let existing = self.get_library_project(id)?;
        self.conn
            .execute("DELETE FROM library_projects WHERE id = ?1", params![id])?;
        Ok(existing)
    }

    // -------------------------------------------------------------------------
    // Applied ownership records
    // -------------------------------------------------------------------------

    pub fn list_library_applied(&self, scope_key: &str, kind: &str) -> AppResult<Vec<AppliedRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT scope_key, kind, target_path, item_name, content_hash, install_mode, updated_at
             FROM library_applied
             WHERE scope_key = ?1 AND kind = ?2",
        )?;
        let rows = stmt.query_map(params![scope_key, kind], |row| {
            Ok(AppliedRecord {
                scope_key: row.get(0)?,
                kind: row.get(1)?,
                target_path: row.get(2)?,
                item_name: row.get(3)?,
                content_hash: row.get(4)?,
                install_mode: row.get(5)?,
                updated_at: row.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn list_library_applied_by_prefix(
        &self,
        scope_prefix: &str,
        kind: &str,
    ) -> AppResult<Vec<AppliedRecord>> {
        let pattern = format!("{scope_prefix}%");
        let mut stmt = self.conn.prepare(
            "SELECT scope_key, kind, target_path, item_name, content_hash, install_mode, updated_at
             FROM library_applied
             WHERE scope_key LIKE ?1 AND kind = ?2",
        )?;
        let rows = stmt.query_map(params![pattern, kind], |row| {
            Ok(AppliedRecord {
                scope_key: row.get(0)?,
                kind: row.get(1)?,
                target_path: row.get(2)?,
                item_name: row.get(3)?,
                content_hash: row.get(4)?,
                install_mode: row.get(5)?,
                updated_at: row.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn upsert_library_applied(
        &self,
        scope_key: &str,
        kind: &str,
        target_path: &str,
        item_name: &str,
        content_hash: &str,
        install_mode: &str,
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO library_applied
                (scope_key, kind, target_path, item_name, content_hash, install_mode, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(scope_key, kind, target_path, item_name) DO UPDATE SET
                content_hash = excluded.content_hash,
                install_mode = excluded.install_mode,
                updated_at = excluded.updated_at",
            params![
                scope_key,
                kind,
                target_path,
                item_name,
                content_hash,
                install_mode,
                now
            ],
        )?;
        Ok(())
    }

    pub fn remove_library_applied(
        &self,
        scope_key: &str,
        kind: &str,
        target_path: &str,
        item_name: &str,
    ) -> AppResult<()> {
        self.conn.execute(
            "DELETE FROM library_applied
             WHERE scope_key = ?1 AND kind = ?2 AND target_path = ?3 AND item_name = ?4",
            params![scope_key, kind, target_path, item_name],
        )?;
        Ok(())
    }

    /// Collects all agent IDs currently referenced by any MCP server, Skill, or Project binding.
    pub fn collect_bound_library_agent_ids(&self) -> AppResult<HashSet<String>> {
        let mut out = HashSet::new();
        for srv in self.list_library_mcp_records()? {
            out.extend(srv.agents);
        }
        for skl in self.list_library_skills()? {
            out.extend(skl.agents);
        }
        for proj in self.list_library_projects()? {
            for agents in proj.mcp_bindings.values() {
                out.extend(agents.iter().cloned());
            }
            for agents in proj.skill_bindings.values() {
                out.extend(agents.iter().cloned());
            }
        }
        Ok(out)
    }
}
