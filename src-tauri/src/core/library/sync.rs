//! Unified reconciliation engine synchronizing Switchyard's Resource Library
//! (MCP servers & Skills) to global agent configurations and configured project directories.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crate::core::db::Database;
use crate::core::library::agents::{target_for_in, visible_agents_in, AgentId};
use crate::core::library::mcp_config::{reconcile_mcp_file, resolve_stored_mcp, ResolvedMcpServer};
use crate::core::library::skills::reconcile_skills_dir;
use crate::core::library::{
    library_root_dir, LibraryOverview, LibraryProjectSummary, LibrarySyncReport, SkillSummary,
};
use crate::core::vault::LocalVault;
use crate::error::AppResult;

/// Builds the full UI snapshot of the Resource Library.
pub fn build_library_overview_in(
    db: &Database,
    vault: &LocalVault,
    app_data_dir: &Path,
    home: &Path,
    check_system: bool,
) -> AppResult<LibraryOverview> {
    let bound = db.collect_bound_library_agent_ids()?;
    let agents = visible_agents_in(home, &bound, check_system);
    let mcp_servers = db.list_library_mcp_summaries(vault)?;
    let mcp_health = db.list_library_mcp_health()?;
    let skills = db.list_library_skills()?;
    let projects = db.list_library_projects()?;

    Ok(LibraryOverview {
        library_dir: library_root_dir(app_data_dir).display().to_string(),
        agents,
        mcp_servers,
        mcp_health,
        mcp_checking_ids: Vec::new(),
        skills,
        projects,
    })
}

/// Reconciles all global MCP configurations across supported agents.
pub fn sync_global_mcp_in(
    db: &Database,
    vault: &LocalVault,
    app_data_dir: &Path,
    home: &Path,
    check_system: bool,
    report: &mut LibrarySyncReport,
) -> AppResult<()> {
    let records = db.list_library_mcp_records()?;
    let mut resolved_by_agent: BTreeMap<String, Vec<ResolvedMcpServer>> = BTreeMap::new();

    for rec in &records {
        if !rec.enabled || rec.agents.is_empty() {
            continue;
        }
        let resolved = resolve_stored_mcp(rec, vault)?;
        for agent_id in &rec.agents {
            resolved_by_agent
                .entry(agent_id.clone())
                .or_default()
                .push(resolved.clone());
        }
    }

    for id in AgentId::ALL {
        let target = target_for_in(id, home, check_system);
        let scope_key = format!("global:{}", id.as_str());
        let desired = resolved_by_agent
            .get(id.as_str())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        reconcile_mcp_file(
            db,
            app_data_dir,
            &scope_key,
            target.name,
            &target.mcp_path,
            target.mcp_format,
            desired,
            report,
        )?;
    }
    Ok(())
}

/// Reconciles all global Agent Skills directories across supported agents.
pub fn sync_global_skills_in(
    db: &Database,
    app_data_dir: &Path,
    home: &Path,
    check_system: bool,
    report: &mut LibrarySyncReport,
) -> AppResult<()> {
    let skills = db.list_library_skills()?;
    for id in AgentId::ALL {
        let target = target_for_in(id, home, check_system);
        let scope_key = format!("global:{}", id.as_str());
        let desired: Vec<&SkillSummary> = skills
            .iter()
            .filter(|s| s.enabled && s.agents.iter().any(|a| a == id.as_str()))
            .collect();
        reconcile_skills_dir(
            db,
            app_data_dir,
            &scope_key,
            target.name,
            &target.skills_dir,
            target.requires_skill_copy,
            &desired,
            report,
        )?;
    }
    Ok(())
}

/// Reconciles one configured project's MCP files and Skills directories.
pub fn sync_single_project_in(
    db: &Database,
    vault: &LocalVault,
    app_data_dir: &Path,
    home: &Path,
    check_system: bool,
    project: &LibraryProjectSummary,
    report: &mut LibrarySyncReport,
) -> AppResult<()> {
    let root = PathBuf::from(&project.root_path);
    if !root.is_dir() {
        report.warnings.push(format!(
            "项目目录不存在，已跳过同步：{} ({})",
            project.name, project.root_path
        ));
        return Ok(());
    }

    let mcp_records = db.list_library_mcp_records()?;
    let mut mcp_map = BTreeMap::new();
    for rec in mcp_records {
        if rec.enabled {
            let resolved = resolve_stored_mcp(&rec, vault)?;
            mcp_map.insert(rec.id, resolved);
        }
    }

    // 1. Project MCP files (each of the 5 agents has a distinct project MCP path).
    for id in AgentId::ALL {
        let target = target_for_in(id, home, check_system);
        let scope_key = format!("project:{}:{}", project.id, id.as_str());
        let mut desired: Vec<ResolvedMcpServer> = Vec::new();
        for (server_id, bound_agents) in &project.mcp_bindings {
            if bound_agents.iter().any(|a| a == id.as_str()) {
                if let Some(resolved) = mcp_map.get(server_id) {
                    desired.push(resolved.clone());
                }
            }
        }
        desired.sort_by_key(|a| a.name.to_ascii_lowercase());

        let file_path = root.join(target.project_mcp_rel);
        let label = format!("{} ({})", project.name, target.name);
        reconcile_mcp_file(
            db,
            app_data_dir,
            &scope_key,
            &label,
            &file_path,
            target.mcp_format,
            &desired,
            report,
        )?;
    }

    // 2. Project Skills directories.
    // Group by relative skills path so shared `.agents/skills` (used by Codex, Antigravity, Cursor, Gemini)
    // is reconciled once, using Copy mode whenever Antigravity (or Windows) is enabled for that folder.
    let all_skills = db.list_library_skills()?;
    let skill_by_id: BTreeMap<&str, &SkillSummary> = all_skills
        .iter()
        .filter(|s| s.enabled)
        .map(|s| (s.id.as_str(), s))
        .collect();

    let mut by_rel_dir: BTreeMap<&str, (bool, Vec<&SkillSummary>)> = BTreeMap::new();
    // Always register known relative dirs so clearing all bindings still cleans up applied skills.
    for id in AgentId::ALL {
        let target = target_for_in(id, home, check_system);
        by_rel_dir
            .entry(target.project_skills_rel)
            .or_insert_with(|| (cfg!(target_os = "windows"), Vec::new()));
    }

    for (skill_id, bound_agents) in &project.skill_bindings {
        let Some(&skill) = skill_by_id.get(skill_id.as_str()) else {
            continue;
        };
        let mut touched_rels: HashSet<&str> = HashSet::new();
        for agent_str in bound_agents {
            let Some(id) = AgentId::parse(agent_str) else {
                continue;
            };
            let target = target_for_in(id, home, check_system);
            let entry = by_rel_dir
                .entry(target.project_skills_rel)
                .or_insert_with(|| (cfg!(target_os = "windows"), Vec::new()));
            if target.requires_skill_copy {
                entry.0 = true;
            }
            if touched_rels.insert(target.project_skills_rel) {
                entry.1.push(skill);
            }
        }
    }

    for (rel_dir, (requires_copy, mut desired)) in by_rel_dir {
        desired.sort_by_key(|a| a.name.to_ascii_lowercase());
        let scope_key = format!("project:{}:skills:{rel_dir}", project.id);
        let dir_path = root.join(rel_dir);
        let label = format!("{} ({rel_dir})", project.name);
        reconcile_skills_dir(
            db,
            app_data_dir,
            &scope_key,
            &label,
            &dir_path,
            requires_copy,
            &desired,
            report,
        )?;
    }

    Ok(())
}

/// Reconciles all configured projects.
pub fn sync_all_projects_in(
    db: &Database,
    vault: &LocalVault,
    app_data_dir: &Path,
    home: &Path,
    check_system: bool,
    report: &mut LibrarySyncReport,
) -> AppResult<()> {
    for proj in db.list_library_projects()? {
        sync_single_project_in(db, vault, app_data_dir, home, check_system, &proj, report)?;
    }
    Ok(())
}

/// Reconciles global MCP, global Skills, and all Projects in one pass.
pub fn sync_everything_in(
    db: &Database,
    vault: &LocalVault,
    app_data_dir: &Path,
    home: &Path,
    check_system: bool,
) -> AppResult<LibrarySyncReport> {
    let mut report = LibrarySyncReport::default();
    sync_global_mcp_in(db, vault, app_data_dir, home, check_system, &mut report)?;
    sync_global_skills_in(db, app_data_dir, home, check_system, &mut report)?;
    sync_all_projects_in(db, vault, app_data_dir, home, check_system, &mut report)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::library::mcp_config::{parse_mcp_json_snippet, read_mcp_file};
    use crate::core::library::skills::{
        hash_skill_dir, parse_frontmatter_str, preview_local_skills, store_skill_in_library,
        SKILL_MARKER_FILE,
    };
    use crate::core::library::store::CreateSkillRecord;
    use crate::core::library::SaveMcpServerRequest;

    fn test_env() -> (tempfile::TempDir, Database, LocalVault, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("app_data");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&app_data).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let db = Database::open(&app_data.join("switchyard.sqlite")).unwrap();
        let vault = LocalVault::open(&app_data, false).unwrap();
        (dir, db, vault, app_data, home)
    }

    #[test]
    fn mcp_sync_should_write_accurate_formats_and_preserve_user_entries() {
        let (_tmp, db, vault, app_data, home) = test_env();

        // Seed existing user files with comments / unknown keys / own servers.
        let codex_cfg = home.join(".codex").join("config.toml");
        std::fs::create_dir_all(codex_cfg.parent().unwrap()).unwrap();
        std::fs::write(
            &codex_cfg,
            "# keep my comment\nmodel = \"gpt-5.4\"\n\n[mcp_servers.user_own]\ncommand = \"my-tool\"\n",
        )
        .unwrap();

        let agy_cfg = home.join(".gemini").join("config").join("mcp_config.json");
        std::fs::create_dir_all(agy_cfg.parent().unwrap()).unwrap();
        std::fs::write(
            &agy_cfg,
            r#"{"mcpServers":{"mine":{"serverUrl":"https://mine.test/mcp"}}}"#,
        )
        .unwrap();

        let mut headers = BTreeMap::new();
        headers.insert("Authorization".to_owned(), "Bearer ${API_TOKEN}".to_owned());
        headers.insert("X-Team".to_owned(), "core".to_owned());

        let remote = db
            .save_library_mcp_server(
                &vault,
                &SaveMcpServerRequest {
                    id: None,
                    name: "agentscope".to_owned(),
                    transport: "http".to_owned(),
                    command: None,
                    args: vec![],
                    url: Some("https://java.agentscope.io/mcp".to_owned()),
                    env: BTreeMap::new(),
                    headers,
                    enabled: true,
                    agents: vec![
                        "codex".to_owned(),
                        "antigravity".to_owned(),
                        "claude".to_owned(),
                        "cursor".to_owned(),
                        "gemini".to_owned(),
                    ],
                    note: Some("Java docs".to_owned()),
                    startup_timeout_sec: Some(15),
                    tool_timeout_sec: Some(90),
                },
            )
            .unwrap();

        let mut env = BTreeMap::new();
        env.insert("DB_PASS".to_owned(), "${DB_PASS}".to_owned());
        env.insert("NODE_ENV".to_owned(), "production".to_owned());
        let _stdio = db
            .save_library_mcp_server(
                &vault,
                &SaveMcpServerRequest {
                    id: None,
                    name: "dbx".to_owned(),
                    transport: "stdio".to_owned(),
                    command: Some("npx".to_owned()),
                    args: vec!["-y".to_owned(), "@dbx-app/mcp-server".to_owned()],
                    url: None,
                    env,
                    headers: BTreeMap::new(),
                    enabled: true,
                    agents: vec!["codex".to_owned(), "antigravity".to_owned()],
                    note: None,
                    startup_timeout_sec: None,
                    tool_timeout_sec: None,
                },
            )
            .unwrap();

        let report = sync_everything_in(&db, &vault, &app_data, &home, false).unwrap();
        assert!(!report.written_files.is_empty());

        // 1. Codex TOML preserves comment, user_own server, and uses bearer_token_env_var + env_vars.
        let codex_text = std::fs::read_to_string(&codex_cfg).unwrap();
        assert!(codex_text.contains("# keep my comment"));
        assert!(codex_text.contains("[mcp_servers.user_own]"));
        assert!(codex_text.contains("bearer_token_env_var = \"API_TOKEN\""));
        assert!(codex_text.contains("env_vars = [\"DB_PASS\"]"));
        let codex_parsed = read_mcp_file(
            &codex_cfg,
            crate::core::library::agents::McpFileFormat::CodexToml,
        )
        .unwrap();
        assert!(codex_parsed.contains_key("user_own"));
        assert_eq!(
            codex_parsed["agentscope"].headers.get("Authorization").map(String::as_str),
            Some("Bearer ${API_TOKEN}")
        );

        // 2. Antigravity uses serverUrl (never url) and keeps user's `mine` server.
        let agy_val: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&agy_cfg).unwrap()).unwrap();
        assert_eq!(
            agy_val["mcpServers"]["agentscope"]["serverUrl"],
            "https://java.agentscope.io/mcp"
        );
        assert!(agy_val["mcpServers"]["agentscope"].get("url").is_none());
        assert_eq!(
            agy_val["mcpServers"]["mine"]["serverUrl"],
            "https://mine.test/mcp"
        );

        // 3. Claude uses explicit `type: "http"`, Gemini uses `httpUrl`, Cursor uses `url`.
        let claude_val: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".claude.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(claude_val["mcpServers"]["agentscope"]["type"], "http");
        let gemini_val: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".gemini/settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            gemini_val["mcpServers"]["agentscope"]["httpUrl"],
            "https://java.agentscope.io/mcp"
        );
        let cursor_val: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".cursor/mcp.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            cursor_val["mcpServers"]["agentscope"]["url"],
            "https://java.agentscope.io/mcp"
        );

        // 4. Disabling removes ONLY Switchyard-managed entry, leaving user_own / mine intact.
        db.set_library_mcp_enabled(&remote.id, false).unwrap();
        sync_everything_in(&db, &vault, &app_data, &home, false).unwrap();
        let agy_after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&agy_cfg).unwrap()).unwrap();
        assert!(agy_after["mcpServers"].get("agentscope").is_none());
        assert!(agy_after["mcpServers"].get("mine").is_some());
    }

    #[test]
    fn antigravity_should_always_receive_real_skill_copies_never_symlinks() {
        let (_tmp, db, vault, app_data, home) = test_env();
        let src_skill = home.join("src").join("pdf-helper");
        std::fs::create_dir_all(&src_skill).unwrap();
        std::fs::write(
            src_skill.join("SKILL.md"),
            "---\nname: pdf-helper\ndescription: >\n  Read and summarize PDF files.\n---\n# Body\n",
        )
        .unwrap();

        let (stored_dir, hash, meta) =
            store_skill_in_library(&app_data, "pdf-helper", &src_skill).unwrap();
        assert_eq!(meta.description.as_deref(), Some("Read and summarize PDF files."));

        db.upsert_library_skill(&CreateSkillRecord {
            name: "pdf-helper",
            description: meta.description.as_deref(),
            source_type: "local",
            source_url: None,
            source_ref: None,
            source_subpath: None,
            storage_path: &stored_dir.display().to_string(),
            content_hash: &hash,
            enabled: true,
            agents: &["codex".to_owned(), "antigravity".to_owned()],
            note: None,
        })
        .unwrap();

        sync_everything_in(&db, &vault, &app_data, &home, false).unwrap();

        let agy_dest = home.join(".gemini/config/skills/pdf-helper");
        let agy_meta = std::fs::symlink_metadata(&agy_dest).unwrap();
        assert!(!agy_meta.file_type().is_symlink());
        assert!(agy_dest.join(SKILL_MARKER_FILE).is_file());
        assert_eq!(hash_skill_dir(&agy_dest).unwrap(), hash);

        let codex_dest = home.join(".codex/skills/pdf-helper");
        assert!(codex_dest.exists());
        #[cfg(unix)]
        assert!(std::fs::symlink_metadata(&codex_dest)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn frontmatter_and_json_snippet_helpers_should_parse_cleanly() {
        let meta = parse_frontmatter_str(
            "---\nname: my-skill\ndescription: \"Fast helper\"\n---\n# Content",
        );
        assert_eq!(meta.name.as_deref(), Some("my-skill"));
        assert_eq!(meta.description.as_deref(), Some("Fast helper"));

        let parsed = parse_mcp_json_snippet(
            r#"{"mcpServers":{"dbx":{"command":"npx","args":["-y","@dbx-app/mcp-server"]}}}"#,
        )
        .unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "dbx");
        assert_eq!(parsed[0].command.as_deref(), Some("npx"));
    }

    #[test]
    fn project_sync_should_write_project_mcp_and_copy_shared_skills_for_antigravity() {
        let (_tmp, db, vault, app_data, home) = test_env();
        let project_root = home.join("work").join("demo-repo");
        std::fs::create_dir_all(&project_root).unwrap();

        let srv = db
            .save_library_mcp_server(
                &vault,
                &SaveMcpServerRequest {
                    id: None,
                    name: "local-mcp".to_owned(),
                    transport: "http".to_owned(),
                    command: None,
                    args: vec![],
                    url: Some("http://127.0.0.1:3001/mcp".to_owned()),
                    env: BTreeMap::new(),
                    headers: BTreeMap::new(),
                    enabled: true,
                    agents: vec![],
                    note: None,
                    startup_timeout_sec: None,
                    tool_timeout_sec: None,
                },
            )
            .unwrap();

        let src_skill = home.join("src").join("demo-skill");
        std::fs::create_dir_all(&src_skill).unwrap();
        std::fs::write(src_skill.join("SKILL.md"), "---\nname: demo-skill\n---\n").unwrap();
        let preview = preview_local_skills(&db, &home.join("src")).unwrap();
        assert_eq!(preview.candidates.len(), 1);

        let (stored_dir, hash, _) =
            store_skill_in_library(&app_data, "demo-skill", &src_skill).unwrap();
        let skl = db
            .upsert_library_skill(&CreateSkillRecord {
                name: "demo-skill",
                description: None,
                source_type: "local",
                source_url: None,
                source_ref: None,
                source_subpath: None,
                storage_path: &stored_dir.display().to_string(),
                content_hash: &hash,
                enabled: true,
                agents: &[],
                note: None,
            })
            .unwrap();

        let proj = db.create_library_project(&project_root, None).unwrap();
        let mut mcp_b = BTreeMap::new();
        mcp_b.insert(srv.id, vec!["codex".to_owned(), "antigravity".to_owned()]);
        let mut skl_b = BTreeMap::new();
        skl_b.insert(skl.id, vec!["codex".to_owned(), "antigravity".to_owned()]);
        db.update_library_project_bindings(&proj.id, &mcp_b, &skl_b)
            .unwrap();

        sync_everything_in(&db, &vault, &app_data, &home, false).unwrap();

        assert!(project_root.join(".codex/config.toml").is_file());
        assert!(project_root.join(".agents/mcp_config.json").is_file());
        let proj_skill = project_root.join(".agents/skills/demo-skill");
        assert!(proj_skill.is_dir());
        assert!(!std::fs::symlink_metadata(&proj_skill)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn mcp_health_cache_should_persist_in_overview_and_cleanup_on_delete() {
        let (_tmp, db, vault, app_data, home) = test_env();
        let srv = db
            .save_library_mcp_server(
                &vault,
                &SaveMcpServerRequest {
                    id: None,
                    name: "cached-mcp".to_owned(),
                    transport: "http".to_owned(),
                    command: None,
                    args: vec![],
                    url: Some("http://127.0.0.1:3001/mcp".to_owned()),
                    env: BTreeMap::new(),
                    headers: BTreeMap::new(),
                    enabled: true,
                    agents: vec!["codex".to_owned()],
                    note: None,
                    startup_timeout_sec: None,
                    tool_timeout_sec: None,
                },
            )
            .unwrap();

        let health = crate::core::library::McpHealthResult {
            server_id: srv.id.clone(),
            server_name: srv.name.clone(),
            state: "ok".to_owned(),
            tools_count: 2,
            tools: vec![
                crate::core::library::McpToolInfo {
                    name: "tool_a".to_owned(),
                    description: Some("First tool".to_owned()),
                },
                crate::core::library::McpToolInfo {
                    name: "tool_b".to_owned(),
                    description: None,
                },
            ],
            why: None,
            detail: None,
            latency_ms: 35,
            checked_at: "2026-12-30T08:00:00Z".to_owned(),
        };
        db.upsert_library_mcp_health("hash_v1", &health).unwrap();

        let overview =
            build_library_overview_in(&db, &vault, &app_data, &home, false).unwrap();
        let cached = overview.mcp_health.get(&srv.id).expect("cached health should exist");
        assert_eq!(cached.tools_count, 2);
        assert_eq!(cached.tools.len(), 2);

        db.delete_library_mcp_server(&vault, &srv.id).unwrap();
        let after_delete =
            build_library_overview_in(&db, &vault, &app_data, &home, false).unwrap();
        assert!(!after_delete.mcp_health.contains_key(&srv.id));
    }
}
