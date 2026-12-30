//! Tauri IPC commands for Switchyard's Resource Library (MCP servers, Skills, Projects).
//!
//! All filesystem scanning, directory copying, hashing, and external config sync commands execute
//! on Tokio's blocking thread pool (`spawn_blocking`) so the desktop WebView/main thread stays
//! responsive at 60fps.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::Semaphore;

use crate::commands::{lock_state, AppState, CoreState};
use crate::core::library::agents::default_home_dir;
use crate::core::library::mcp_check::{
    check_mcp_server, McpCheckFlight, McpHealthRuntime, MAX_CONCURRENT_CHECKS,
    MCP_HEALTH_UPDATED_EVENT,
};
use crate::core::library::mcp_config::{
    parse_mcp_json_snippet, read_discovered_mcp_for_adoption_in, resolve_stored_mcp,
    scan_agent_mcp_servers_in, ResolvedMcpServer,
};
use crate::core::library::skills::{
    discover_skills_in_dir, fetch_github_source_to_temp, hash_skill_dir,
    import_skills_from_local_dir, parse_github_skill_url, parse_skill_frontmatter,
    preview_local_skills, remove_dir_or_symlink, scan_agent_skills_in, store_skill_in_library,
};
use crate::core::library::store::CreateSkillRecord;
use crate::core::library::sync::{
    build_library_overview_in, sync_all_projects_in, sync_everything_in, sync_global_mcp_in,
    sync_global_skills_in, sync_single_project_in,
};
use crate::core::library::{
    library_root_dir, DiscoveredAgentMcp, DiscoveredAgentSkill, LibraryMutationResult,
    LibraryOverview, LibrarySyncReport, McpHealthEvent, McpHealthResult, McpServerDetail,
    SaveMcpServerRequest, SkillImportCandidate, SkillImportPreview,
};
use crate::error::{AppError, AppResult};

fn build_overview(state: &AppState, guard: &CoreState, home: &Path) -> AppResult<LibraryOverview> {
    let mut overview =
        build_library_overview_in(&guard.db, &guard.vault, &guard.app_data_dir, home, true)?;
    overview.mcp_checking_ids = state.mcp_health_runtime.in_flight_ids();
    Ok(overview)
}

fn emit_mcp_health_event(app: &AppHandle, server_id: &str, status: &str, result: Option<McpHealthResult>) {
    let _ = app.emit(
        MCP_HEALTH_UPDATED_EVENT,
        McpHealthEvent {
            server_id: server_id.to_owned(),
            status: status.to_owned(),
            result,
        },
    );
}

async fn run_mcp_check_with_flight(
    app: AppHandle,
    server_id: String,
    resolved: ResolvedMcpServer,
    config_hash: String,
    flight: McpCheckFlight,
) -> Option<McpHealthResult> {
    let result = check_mcp_server(&server_id, &resolved).await;
    let still_matching = {
        let state = app.state::<AppState>();
        let matched = match lock_state(&state) {
            Ok(guard) => match guard.db.get_library_mcp_record(&server_id) {
                Ok(current_rec) => match resolve_stored_mcp(&current_rec, &guard.vault) {
                    Ok(current_resolved) if current_resolved.semantic_hash() == config_hash => {
                        let _ = guard.db.upsert_library_mcp_health(&config_hash, &result);
                        true
                    }
                    _ => false,
                },
                Err(_) => false,
            },
            Err(_) => false,
        };
        matched
    };

    if still_matching {
        flight.complete(&config_hash, result.clone());
        emit_mcp_health_event(&app, &server_id, "done", Some(result.clone()));
        Some(result)
    } else {
        flight.discard();
        emit_mcp_health_event(&app, &server_id, "done", None);
        None
    }
}

async fn run_blocking<T, F>(app: AppHandle, f: F) -> AppResult<T>
where
    T: Send + 'static,
    F: FnOnce(&AppState) -> AppResult<T> + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let state = app.state::<AppState>();
        f(&state)
    })
    .await
    .map_err(|e| AppError::InvalidInput(format!("后台任务执行中断: {e}")))?
}

#[tauri::command]
pub async fn get_library_overview(app: AppHandle) -> AppResult<LibraryOverview> {
    run_blocking(app, |state| {
        let guard = lock_state(state)?;
        let home = default_home_dir();
        build_overview(state, &guard, &home)
    })
    .await
}

#[tauri::command]
pub async fn get_mcp_server_detail(
    app: AppHandle,
    server_id: String,
) -> AppResult<McpServerDetail> {
    run_blocking(app, move |state| {
        let guard = lock_state(state)?;
        guard.db.get_library_mcp_detail(&guard.vault, &server_id)
    })
    .await
}

#[tauri::command]
pub fn parse_mcp_json(raw: String) -> AppResult<Vec<SaveMcpServerRequest>> {
    let parsed = parse_mcp_json_snippet(&raw)?;
    Ok(parsed
        .into_iter()
        .map(|s| SaveMcpServerRequest {
            id: None,
            name: s.name,
            transport: s.transport,
            command: s.command,
            args: s.args,
            url: s.url,
            env: s.env,
            headers: s.headers,
            enabled: true,
            agents: vec!["codex".to_owned(), "antigravity".to_owned()],
            note: None,
            startup_timeout_sec: s.startup_timeout_sec,
            tool_timeout_sec: s.tool_timeout_sec,
        })
        .collect())
}

#[tauri::command]
pub async fn save_mcp_server(
    app: AppHandle,
    req: SaveMcpServerRequest,
) -> AppResult<LibraryMutationResult> {
    run_blocking(app, move |state| {
        let guard = lock_state(state)?;
        let home = default_home_dir();
        let is_update = req.id.is_some();
        let prev_hash = req.id.as_deref().and_then(|existing_id| {
            guard
                .db
                .get_library_mcp_record(existing_id)
                .ok()
                .and_then(|rec| resolve_stored_mcp(&rec, &guard.vault).ok())
                .map(|r| r.semantic_hash())
        });
        let saved = guard.db.save_library_mcp_server(&guard.vault, &req)?;
        let next_hash = guard
            .db
            .get_library_mcp_record(&saved.id)
            .ok()
            .and_then(|rec| resolve_stored_mcp(&rec, &guard.vault).ok())
            .map(|r| r.semantic_hash());
        if prev_hash != next_hash {
            let _ = guard.db.delete_library_mcp_health(&saved.id);
            state.mcp_health_runtime.invalidate(&saved.id);
        }
        let mut report = LibrarySyncReport::default();
        sync_global_mcp_in(
            &guard.db,
            &guard.vault,
            &guard.app_data_dir,
            &home,
            true,
            &mut report,
        )?;
        sync_all_projects_in(
            &guard.db,
            &guard.vault,
            &guard.app_data_dir,
            &home,
            true,
            &mut report,
        )?;
        let _ = guard.db.append_log(
            "library",
            &saved.name,
            if is_update {
                "update_mcp_server"
            } else {
                "create_mcp_server"
            },
            "ok",
            None,
        );
        let overview =
            build_overview(state, &guard, &home)?;
        Ok(LibraryMutationResult {
            overview,
            sync_report: report,
        })
    })
    .await
}

#[tauri::command]
pub async fn toggle_mcp_server_enabled(
    app: AppHandle,
    server_id: String,
    enabled: bool,
) -> AppResult<LibraryMutationResult> {
    run_blocking(app, move |state| {
        let guard = lock_state(state)?;
        let home = default_home_dir();
        let rec = guard.db.get_library_mcp_record(&server_id)?;
        guard.db.set_library_mcp_enabled(&server_id, enabled)?;
        let mut report = LibrarySyncReport::default();
        sync_global_mcp_in(
            &guard.db,
            &guard.vault,
            &guard.app_data_dir,
            &home,
            true,
            &mut report,
        )?;
        sync_all_projects_in(
            &guard.db,
            &guard.vault,
            &guard.app_data_dir,
            &home,
            true,
            &mut report,
        )?;
        let _ = guard.db.append_log(
            "library",
            &rec.name,
            if enabled { "enable_mcp" } else { "disable_mcp" },
            "ok",
            None,
        );
        let overview =
            build_overview(state, &guard, &home)?;
        Ok(LibraryMutationResult {
            overview,
            sync_report: report,
        })
    })
    .await
}

#[tauri::command]
pub async fn set_mcp_server_agents(
    app: AppHandle,
    server_id: String,
    agents: Vec<String>,
) -> AppResult<LibraryMutationResult> {
    run_blocking(app, move |state| {
        let guard = lock_state(state)?;
        let home = default_home_dir();
        let rec = guard.db.get_library_mcp_record(&server_id)?;
        guard.db.set_library_mcp_agents(&server_id, &agents)?;
        let mut report = LibrarySyncReport::default();
        sync_global_mcp_in(
            &guard.db,
            &guard.vault,
            &guard.app_data_dir,
            &home,
            true,
            &mut report,
        )?;
        let _ = guard
            .db
            .append_log("library", &rec.name, "update_mcp_agents", "ok", None);
        let overview =
            build_overview(state, &guard, &home)?;
        Ok(LibraryMutationResult {
            overview,
            sync_report: report,
        })
    })
    .await
}

#[tauri::command]
pub async fn delete_mcp_server(
    app: AppHandle,
    server_id: String,
) -> AppResult<LibraryMutationResult> {
    run_blocking(app, move |state| {
        let guard = lock_state(state)?;
        let home = default_home_dir();
        let removed = guard.db.delete_library_mcp_server(&guard.vault, &server_id)?;
        state.mcp_health_runtime.invalidate(&removed.id);
        let mut report = LibrarySyncReport::default();
        sync_global_mcp_in(
            &guard.db,
            &guard.vault,
            &guard.app_data_dir,
            &home,
            true,
            &mut report,
        )?;
        sync_all_projects_in(
            &guard.db,
            &guard.vault,
            &guard.app_data_dir,
            &home,
            true,
            &mut report,
        )?;
        let _ = guard
            .db
            .append_log("library", &removed.name, "delete_mcp_server", "ok", None);
        let overview =
            build_overview(state, &guard, &home)?;
        Ok(LibraryMutationResult {
            overview,
            sync_report: report,
        })
    })
    .await
}

#[tauri::command]
pub async fn scan_agent_mcp_servers(app: AppHandle) -> AppResult<Vec<DiscoveredAgentMcp>> {
    run_blocking(app, |state| {
        let guard = lock_state(state)?;
        let home = default_home_dir();
        scan_agent_mcp_servers_in(&guard.db, &home, true)
    })
    .await
}

#[tauri::command]
pub async fn adopt_agent_mcp_servers(
    app: AppHandle,
    names: Vec<String>,
) -> AppResult<LibraryMutationResult> {
    run_blocking(app, move |state| {
        let guard = lock_state(state)?;
        let home = default_home_dir();
        let mut adopted_count = 0usize;

        for raw_name in names {
            let trimmed = raw_name.trim();
            if trimmed.is_empty() {
                continue;
            }
            if guard.db.find_library_mcp_by_name(trimmed)?.is_some() {
                continue;
            }
            if let Some(adopted) = read_discovered_mcp_for_adoption_in(&home, trimmed, true)? {
                let srv = adopted.server;
                let req = SaveMcpServerRequest {
                    id: None,
                    name: srv.name,
                    transport: srv.transport,
                    command: srv.command,
                    args: srv.args,
                    url: srv.url,
                    env: srv.env,
                    headers: srv.headers,
                    enabled: true,
                    agents: adopted.agent_ids,
                    note: None,
                    startup_timeout_sec: srv.startup_timeout_sec,
                    tool_timeout_sec: srv.tool_timeout_sec,
                };
                guard.db.save_library_mcp_server(&guard.vault, &req)?;
                adopted_count += 1;
            }
        }

        let mut report = LibrarySyncReport::default();
        sync_global_mcp_in(
            &guard.db,
            &guard.vault,
            &guard.app_data_dir,
            &home,
            true,
            &mut report,
        )?;
        let _ = guard.db.append_log(
            "library",
            "mcp",
            &format!("adopt_agent_mcp ({adopted_count})"),
            "ok",
            None,
        );
        let overview =
            build_overview(state, &guard, &home)?;
        Ok(LibraryMutationResult {
            overview,
            sync_report: report,
        })
    })
    .await
}

#[tauri::command]
pub async fn check_mcp_server_health(
    app: AppHandle,
    server_id: String,
) -> AppResult<McpHealthResult> {
    let (id, resolved, config_hash, runtime) = {
        let state = app.state::<AppState>();
        let guard = lock_state(&state)?;
        let rec = guard.db.get_library_mcp_record(&server_id)?;
        let resolved = resolve_stored_mcp(&rec, &guard.vault)?;
        let config_hash = resolved.semantic_hash();
        (
            rec.id,
            resolved,
            config_hash,
            Arc::clone(&state.mcp_health_runtime),
        )
    };

    match runtime.try_begin(&id) {
        Ok(flight) => {
            emit_mcp_health_event(&app, &id, "checking", None);
            run_mcp_check_with_flight(app, id, resolved, config_hash, flight)
                .await
                .ok_or_else(|| AppError::InvalidInput("MCP 服务器配置已变更，请重新测试".to_owned()))
        }
        Err(mut rx) => McpHealthRuntime::wait_for_flight(&mut rx)
            .await
            .ok_or_else(|| AppError::InvalidInput("MCP 服务器配置已变更，请重新测试".to_owned())),
    }
}

#[tauri::command]
pub async fn check_all_mcp_servers_health(
    app: AppHandle,
    only_enabled: Option<bool>,
    force: Option<bool>,
) -> AppResult<Vec<McpHealthResult>> {
    let only_enabled = only_enabled.unwrap_or(true);
    let force = force.unwrap_or(true);
    let (targets, runtime) = {
        let state = app.state::<AppState>();
        let guard = lock_state(&state)?;
        let records = guard.db.list_library_mcp_records()?;
        let mut list = Vec::new();
        for rec in records {
            if only_enabled && !rec.enabled {
                continue;
            }
            if let Ok(resolved) = resolve_stored_mcp(&rec, &guard.vault) {
                let hash = resolved.semantic_hash();
                list.push((rec.id, resolved, hash));
            }
        }
        (list, Arc::clone(&state.mcp_health_runtime))
    };

    let mut to_run = Vec::new();
    let mut to_wait = Vec::new();
    for (id, resolved, config_hash) in targets {
        if !force && !runtime.should_auto_check(&id, &config_hash) {
            continue;
        }
        match runtime.try_begin(&id) {
            Ok(flight) => {
                emit_mcp_health_event(&app, &id, "checking", None);
                to_run.push((id, resolved, config_hash, flight));
            }
            Err(rx) => {
                if force {
                    to_wait.push(rx);
                }
            }
        }
    }

    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_CHECKS));
    let mut handles = Vec::with_capacity(to_run.len() + to_wait.len());
    for (id, resolved, config_hash, flight) in to_run {
        let permit_sem = Arc::clone(&sem);
        let app_clone = app.clone();
        handles.push(tokio::spawn(async move {
            let _permit = permit_sem.acquire_owned().await.ok()?;
            run_mcp_check_with_flight(app_clone, id, resolved, config_hash, flight).await
        }));
    }
    for mut rx in to_wait {
        handles.push(tokio::spawn(async move {
            McpHealthRuntime::wait_for_flight(&mut rx).await
        }));
    }

    let mut out = Vec::with_capacity(handles.len());
    for handle in handles {
        if let Ok(Some(res)) = handle.await {
            out.push(res);
        }
    }
    Ok(out)
}

// -----------------------------------------------------------------------------
// Skills commands
// -----------------------------------------------------------------------------

#[tauri::command]
pub async fn scan_agent_skills(app: AppHandle) -> AppResult<Vec<DiscoveredAgentSkill>> {
    run_blocking(app, |state| {
        let guard = lock_state(state)?;
        let home = default_home_dir();
        scan_agent_skills_in(&guard.db, &guard.app_data_dir, &home, true)
    })
    .await
}

#[tauri::command]
pub async fn adopt_agent_skills(
    app: AppHandle,
    names: Vec<String>,
) -> AppResult<LibraryMutationResult> {
    run_blocking(app, move |state| {
        let guard = lock_state(state)?;
        let home = default_home_dir();
        let discovered = scan_agent_skills_in(&guard.db, &guard.app_data_dir, &home, true)?;
        let wanted: HashSet<String> = names.into_iter().map(|n| n.to_ascii_lowercase()).collect();

        let mut adopted_count = 0usize;
        for item in discovered {
            if !wanted.contains(&item.name.to_ascii_lowercase()) || item.already_in_library {
                continue;
            }
            let src_dir = PathBuf::from(&item.source_path);
            let (dest, hash, meta) =
                store_skill_in_library(&guard.app_data_dir, &item.name, &src_dir)?;
            let desc = meta.description.or(item.description);
            guard.db.upsert_library_skill(&CreateSkillRecord {
                name: &item.name,
                description: desc.as_deref(),
                source_type: "adopted",
                source_url: Some(&item.source_path),
                source_ref: None,
                source_subpath: None,
                storage_path: &dest.display().to_string(),
                content_hash: &hash,
                enabled: true,
                agents: &item.found_in_agents,
                note: None,
            })?;
            adopted_count += 1;
        }

        let mut report = LibrarySyncReport::default();
        sync_global_skills_in(&guard.db, &guard.app_data_dir, &home, true, &mut report)?;
        let _ = guard.db.append_log(
            "library",
            "skills",
            &format!("adopt_agent_skills ({adopted_count})"),
            "ok",
            None,
        );
        let overview =
            build_overview(state, &guard, &home)?;
        Ok(LibraryMutationResult {
            overview,
            sync_report: report,
        })
    })
    .await
}

#[tauri::command]
pub async fn preview_local_skill_source(
    app: AppHandle,
    dir_path: String,
) -> AppResult<SkillImportPreview> {
    run_blocking(app, move |state| {
        let guard = lock_state(state)?;
        preview_local_skills(&guard.db, Path::new(dir_path.trim()))
    })
    .await
}

#[tauri::command]
pub async fn import_skills_from_local(
    app: AppHandle,
    dir_path: String,
    selected_rel_paths: Vec<String>,
    agents: Vec<String>,
) -> AppResult<LibraryMutationResult> {
    run_blocking(app, move |state| {
        let guard = lock_state(state)?;
        let home = default_home_dir();
        let imported = import_skills_from_local_dir(
            &guard.db,
            &guard.app_data_dir,
            Path::new(dir_path.trim()),
            &selected_rel_paths,
            &agents,
        )?;
        let mut report = LibrarySyncReport::default();
        sync_global_skills_in(&guard.db, &guard.app_data_dir, &home, true, &mut report)?;
        let _ = guard.db.append_log(
            "library",
            "skills",
            &format!("import_local_skills ({})", imported.len()),
            "ok",
            None,
        );
        let overview =
            build_overview(state, &guard, &home)?;
        Ok(LibraryMutationResult {
            overview,
            sync_report: report,
        })
    })
    .await
}

#[tauri::command]
pub async fn preview_github_skill_source(
    state: State<'_, AppState>,
    url: String,
) -> AppResult<SkillImportPreview> {
    let spec = parse_github_skill_url(&url)?;
    let (_tmp, scan_root, resolved_ref) = fetch_github_source_to_temp(&spec).await?;
    let discovered = discover_skills_in_dir(&scan_root, 3);

    let existing: HashSet<String> = {
        let guard = lock_state(&state)?;
        guard
            .db
            .list_library_skills()?
            .into_iter()
            .map(|s| s.name.to_ascii_lowercase())
            .collect()
    };

    let candidates: Vec<SkillImportCandidate> = discovered
        .into_iter()
        .map(|(name, path, meta)| {
            let rel = path
                .strip_prefix(&scan_root)
                .ok()
                .map(|p| {
                    p.components()
                        .filter_map(|c| match c {
                            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("/")
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| ".".to_owned());
            SkillImportCandidate {
                already_exists: existing.contains(&name.to_ascii_lowercase()),
                name,
                description: meta.description,
                relative_path: rel,
            }
        })
        .collect();

    Ok(SkillImportPreview {
        source_type: "github".to_owned(),
        source_label: spec.display_label,
        resolved_ref,
        candidates,
    })
}

#[tauri::command]
pub async fn import_skills_from_github(
    app: AppHandle,
    url: String,
    selected_rel_paths: Vec<String>,
    agents: Vec<String>,
) -> AppResult<LibraryMutationResult> {
    let spec = parse_github_skill_url(&url)?;
    let (tmp, scan_root, resolved_ref) = fetch_github_source_to_temp(&spec).await?;

    run_blocking(app, move |state| {
        let _keep_tmp_alive = tmp;
        let discovered = discover_skills_in_dir(&scan_root, 3);
        let wanted: HashSet<String> = selected_rel_paths.into_iter().collect();

        let guard = lock_state(state)?;
        let home = default_home_dir();
        let mut count = 0usize;

        for (name, path, meta) in discovered {
            let rel = path
                .strip_prefix(&scan_root)
                .ok()
                .map(|p| {
                    p.components()
                        .filter_map(|c| match c {
                            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("/")
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| ".".to_owned());
            if !wanted.is_empty() && !wanted.contains(&rel) {
                continue;
            }
            let (dest, hash, parsed) = store_skill_in_library(&guard.app_data_dir, &name, &path)?;
            let desc = parsed.description.or(meta.description);
            let full_subpath = match (&spec.subpath, rel.as_str()) {
                (Some(base), ".") => Some(base.clone()),
                (Some(base), r) => Some(format!("{base}/{r}")),
                (None, ".") => None,
                (None, r) => Some(r.to_owned()),
            };
            guard.db.upsert_library_skill(&CreateSkillRecord {
                name: &name,
                description: desc.as_deref(),
                source_type: "github",
                source_url: Some(&format!("https://github.com/{}/{}", spec.owner, spec.repo)),
                source_ref: resolved_ref.as_deref(),
                source_subpath: full_subpath.as_deref(),
                storage_path: &dest.display().to_string(),
                content_hash: &hash,
                enabled: true,
                agents: &agents,
                note: None,
            })?;
            count += 1;
        }

        if count == 0 {
            return Err(AppError::InvalidInput(
                "未在 GitHub 仓库中找到选中的有效技能（需包含 SKILL.md）".to_owned(),
            ));
        }

        let mut report = LibrarySyncReport::default();
        sync_global_skills_in(&guard.db, &guard.app_data_dir, &home, true, &mut report)?;
        let _ = guard.db.append_log(
            "library",
            &spec.display_label,
            &format!("import_github_skills ({count})"),
            "ok",
            None,
        );
        let overview =
            build_overview(state, &guard, &home)?;
        Ok(LibraryMutationResult {
            overview,
            sync_report: report,
        })
    })
    .await
}

#[tauri::command]
pub async fn toggle_skill_enabled(
    app: AppHandle,
    skill_id: String,
    enabled: bool,
) -> AppResult<LibraryMutationResult> {
    run_blocking(app, move |state| {
        let guard = lock_state(state)?;
        let home = default_home_dir();
        let skill = guard.db.get_library_skill(&skill_id)?;
        guard.db.set_library_skill_enabled(&skill_id, enabled)?;
        let mut report = LibrarySyncReport::default();
        sync_global_skills_in(&guard.db, &guard.app_data_dir, &home, true, &mut report)?;
        sync_all_projects_in(
            &guard.db,
            &guard.vault,
            &guard.app_data_dir,
            &home,
            true,
            &mut report,
        )?;
        let _ = guard.db.append_log(
            "library",
            &skill.name,
            if enabled { "enable_skill" } else { "disable_skill" },
            "ok",
            None,
        );
        let overview =
            build_overview(state, &guard, &home)?;
        Ok(LibraryMutationResult {
            overview,
            sync_report: report,
        })
    })
    .await
}

#[tauri::command]
pub async fn set_skill_agents(
    app: AppHandle,
    skill_id: String,
    agents: Vec<String>,
) -> AppResult<LibraryMutationResult> {
    run_blocking(app, move |state| {
        let guard = lock_state(state)?;
        let home = default_home_dir();
        let skill = guard.db.get_library_skill(&skill_id)?;
        guard.db.set_library_skill_agents(&skill_id, &agents)?;
        let mut report = LibrarySyncReport::default();
        sync_global_skills_in(&guard.db, &guard.app_data_dir, &home, true, &mut report)?;
        let _ = guard
            .db
            .append_log("library", &skill.name, "update_skill_agents", "ok", None);
        let overview =
            build_overview(state, &guard, &home)?;
        Ok(LibraryMutationResult {
            overview,
            sync_report: report,
        })
    })
    .await
}

#[tauri::command]
pub async fn update_skill_note(
    app: AppHandle,
    skill_id: String,
    note: Option<String>,
) -> AppResult<LibraryOverview> {
    run_blocking(app, move |state| {
        let guard = lock_state(state)?;
        let home = default_home_dir();
        guard
            .db
            .update_library_skill_note(&skill_id, note.as_deref())?;
        build_overview(state, &guard, &home)
    })
    .await
}

#[tauri::command]
pub async fn delete_skill(
    app: AppHandle,
    skill_id: String,
) -> AppResult<LibraryMutationResult> {
    run_blocking(app, move |state| {
        let guard = lock_state(state)?;
        let home = default_home_dir();
        let removed = guard.db.delete_library_skill(&skill_id)?;

        // First reconcile targets so Switchyard-owned symlinks/copies are cleanly removed.
        let mut report = LibrarySyncReport::default();
        sync_global_skills_in(&guard.db, &guard.app_data_dir, &home, true, &mut report)?;
        sync_all_projects_in(
            &guard.db,
            &guard.vault,
            &guard.app_data_dir,
            &home,
            true,
            &mut report,
        )?;

        // Remove managed copy inside `<app_data_dir>/library/skills/<name>`.
        let storage = PathBuf::from(&removed.storage_path);
        let lib_root = library_root_dir(&guard.app_data_dir);
        if storage.starts_with(&lib_root) {
            let _ = remove_dir_or_symlink(&storage);
        }

        let _ = guard
            .db
            .append_log("library", &removed.name, "delete_skill", "ok", None);
        let overview =
            build_overview(state, &guard, &home)?;
        Ok(LibraryMutationResult {
            overview,
            sync_report: report,
        })
    })
    .await
}

// -----------------------------------------------------------------------------
// Project commands
// -----------------------------------------------------------------------------

#[tauri::command]
pub async fn add_library_project(
    app: AppHandle,
    root_path: String,
    name: Option<String>,
) -> AppResult<LibraryOverview> {
    run_blocking(app, move |state| {
        let guard = lock_state(state)?;
        let home = default_home_dir();
        let proj = guard
            .db
            .create_library_project(Path::new(root_path.trim()), name.as_deref())?;
        let _ = guard
            .db
            .append_log("library", &proj.name, "add_library_project", "ok", None);
        build_overview(state, &guard, &home)
    })
    .await
}

#[tauri::command]
pub async fn remove_library_project(
    app: AppHandle,
    project_id: String,
) -> AppResult<LibraryMutationResult> {
    run_blocking(app, move |state| {
        let guard = lock_state(state)?;
        let home = default_home_dir();
        let empty_mcp = BTreeMap::new();
        let empty_skills = BTreeMap::new();
        let cleared =
            guard
                .db
                .update_library_project_bindings(&project_id, &empty_mcp, &empty_skills)?;
        let mut report = LibrarySyncReport::default();
        sync_single_project_in(
            &guard.db,
            &guard.vault,
            &guard.app_data_dir,
            &home,
            true,
            &cleared,
            &mut report,
        )?;
        let removed = guard.db.delete_library_project(&project_id)?;
        let _ = guard.db.append_log(
            "library",
            &removed.name,
            "remove_library_project",
            "ok",
            None,
        );
        let overview =
            build_overview(state, &guard, &home)?;
        Ok(LibraryMutationResult {
            overview,
            sync_report: report,
        })
    })
    .await
}

#[tauri::command]
pub async fn set_project_mcp_binding(
    app: AppHandle,
    project_id: String,
    server_id: String,
    agents: Vec<String>,
) -> AppResult<LibraryMutationResult> {
    run_blocking(app, move |state| {
        let guard = lock_state(state)?;
        let home = default_home_dir();
        let proj = guard.db.get_library_project(&project_id)?;
        let mut next_mcp = proj.mcp_bindings;
        if agents.is_empty() {
            next_mcp.remove(&server_id);
        } else {
            next_mcp.insert(server_id, agents);
        }
        let updated = guard.db.update_library_project_bindings(
            &project_id,
            &next_mcp,
            &proj.skill_bindings,
        )?;
        let mut report = LibrarySyncReport::default();
        sync_single_project_in(
            &guard.db,
            &guard.vault,
            &guard.app_data_dir,
            &home,
            true,
            &updated,
            &mut report,
        )?;
        let overview =
            build_overview(state, &guard, &home)?;
        Ok(LibraryMutationResult {
            overview,
            sync_report: report,
        })
    })
    .await
}

#[tauri::command]
pub async fn set_project_skill_binding(
    app: AppHandle,
    project_id: String,
    skill_id: String,
    agents: Vec<String>,
) -> AppResult<LibraryMutationResult> {
    run_blocking(app, move |state| {
        let guard = lock_state(state)?;
        let home = default_home_dir();
        let proj = guard.db.get_library_project(&project_id)?;
        let mut next_skills = proj.skill_bindings;
        if agents.is_empty() {
            next_skills.remove(&skill_id);
        } else {
            next_skills.insert(skill_id, agents);
        }
        let updated = guard.db.update_library_project_bindings(
            &project_id,
            &proj.mcp_bindings,
            &next_skills,
        )?;
        let mut report = LibrarySyncReport::default();
        sync_single_project_in(
            &guard.db,
            &guard.vault,
            &guard.app_data_dir,
            &home,
            true,
            &updated,
            &mut report,
        )?;
        let overview =
            build_overview(state, &guard, &home)?;
        Ok(LibraryMutationResult {
            overview,
            sync_report: report,
        })
    })
    .await
}

#[tauri::command]
pub async fn sync_library_all(app: AppHandle) -> AppResult<LibraryMutationResult> {
    run_blocking(app, |state| {
        let guard = lock_state(state)?;
        let home = default_home_dir();
        // On explicit manual sync, refresh hashes of stored library skills in case user edited files in Finder/Explorer.
        for skl in guard.db.list_library_skills()? {
            let p = PathBuf::from(&skl.storage_path);
            if p.is_dir() {
                if let Ok(fresh_hash) = hash_skill_dir(&p) {
                    if fresh_hash != skl.content_hash {
                        let meta = parse_skill_frontmatter(&p);
                        let _ = guard.db.update_library_skill_digest(
                            &skl.id,
                            meta.description.as_deref().or(skl.description.as_deref()),
                            &fresh_hash,
                        );
                    }
                }
            }
        }
        let report =
            sync_everything_in(&guard.db, &guard.vault, &guard.app_data_dir, &home, true)?;
        let _ = guard
            .db
            .append_log("library", "all", "sync_library_all", "ok", None);
        let overview =
            build_overview(state, &guard, &home)?;
        Ok(LibraryMutationResult {
            overview,
            sync_report: report,
        })
    })
    .await
}

#[tauri::command]
pub fn open_path_in_file_manager(
    state: State<'_, AppState>,
    path: Option<String>,
) -> AppResult<()> {
    let target = match path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => {
            let guard = lock_state(&state)?;
            let dir = library_root_dir(&guard.app_data_dir);
            std::fs::create_dir_all(&dir)?;
            dir
        }
    };
    if !target.exists() {
        std::fs::create_dir_all(&target)?;
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(&target).spawn()?;
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer").arg(&target).spawn()?;
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        std::process::Command::new("xdg-open").arg(&target).spawn()?;
    }
    Ok(())
}

/// Opens a native OS folder chooser without requiring extra desktop plugins.
#[tauri::command]
pub async fn pick_directory(title: Option<String>) -> AppResult<Option<String>> {
    let prompt = title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("选择目录")
        .replace(['"', '\'', '\\', '\n', '\r'], " ");

    #[cfg(target_os = "macos")]
    {
        let script = format!("POSIX path of (choose folder with prompt \"{prompt}\")");
        let output = tokio::process::Command::new("osascript")
            .args(["-e", &script])
            .output()
            .await
            .map_err(|e| AppError::InvalidInput(format!("无法打开文件夹选择器: {e}")))?;
        if !output.status.success() {
            return Ok(None);
        }
        let chosen = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let clean = chosen.trim_end_matches('/').to_owned();
        Ok((!clean.is_empty()).then_some(clean))
    }

    #[cfg(target_os = "windows")]
    {
        let ps = format!(
            "Add-Type -AssemblyName System.Windows.Forms; \
             $d = New-Object System.Windows.Forms.FolderBrowserDialog; \
             $d.Description = '{prompt}'; \
             if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {{ Write-Output $d.SelectedPath }}"
        );
        let mut cmd = tokio::process::Command::new("powershell");
        cmd.args(["-NoProfile", "-STA", "-Command", &ps]);
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
        let output = cmd
            .output()
            .await
            .map_err(|e| AppError::InvalidInput(format!("无法打开文件夹选择器: {e}")))?;
        if !output.status.success() {
            return Ok(None);
        }
        let chosen = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        Ok((!chosen.is_empty()).then_some(chosen))
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = prompt;
        Ok(None)
    }
}
