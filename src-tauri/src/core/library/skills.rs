//! Centralized Agent Skills store, SKILL.md parser, safe symlink/copy placement,
//! Antigravity link-blind protection, and local / GitHub skill importers.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::core::atomic_config::write_config_atomic;
use crate::core::db::Database;
use crate::core::library::agents::{target_for_in, visible_agents_in, AgentId};
use crate::core::library::store::CreateSkillRecord;
use crate::core::library::{
    library_skills_dir, validate_resource_name, AppliedRecord, DiscoveredAgentSkill,
    LibrarySyncReport, SkillImportCandidate, SkillImportPreview, SkillSummary,
};
use crate::error::{AppError, AppResult};

pub const SKILL_MARKER_FILE: &str = ".switchyard-skill.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SkillCopyMarker {
    managed_by: String,
    skill_name: String,
    content_hash: String,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedSkillMeta {
    pub name: Option<String>,
    pub description: Option<String>,
}

/// Finds `SKILL.md` (or case-variant `skill.md`) directly inside `dir`.
pub fn find_skill_md(dir: &Path) -> Option<PathBuf> {
    let upper = dir.join("SKILL.md");
    if upper.is_file() {
        return Some(upper);
    }
    let lower = dir.join("skill.md");
    if lower.is_file() {
        return Some(lower);
    }
    None
}

/// Parses `name` and `description` from a `SKILL.md` YAML frontmatter block.
pub fn parse_skill_frontmatter(dir: &Path) -> ParsedSkillMeta {
    let Some(md_path) = find_skill_md(dir) else {
        return ParsedSkillMeta::default();
    };
    let Ok(raw) = fs::read_to_string(&md_path) else {
        return ParsedSkillMeta::default();
    };
    parse_frontmatter_str(&raw)
}

pub fn parse_frontmatter_str(raw: &str) -> ParsedSkillMeta {
    let text = raw.trim_start_matches('\u{feff}');
    let mut lines = text.lines();
    let Some(first) = lines.next() else {
        return ParsedSkillMeta::default();
    };
    if first.trim() != "---" {
        return ParsedSkillMeta::default();
    }

    let mut fm_lines = Vec::new();
    let mut closed = false;
    for line in lines {
        if line.trim() == "---" || line.trim() == "..." {
            closed = true;
            break;
        }
        fm_lines.push(line);
    }
    if !closed {
        return ParsedSkillMeta::default();
    }

    let mut meta = ParsedSkillMeta::default();
    let mut i = 0;
    while i < fm_lines.len() {
        let line = fm_lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || line.starts_with(' ') || line.starts_with('\t') {
            i += 1;
            continue;
        }
        let Some((raw_key, raw_val)) = line.split_once(':') else {
            i += 1;
            continue;
        };
        let key = raw_key.trim().to_ascii_lowercase();
        let val = raw_val.trim();

        let extracted = if val == ">" || val == "|" || val == ">-" || val == "|-" {
            let mut block = Vec::new();
            let mut j = i + 1;
            while j < fm_lines.len() {
                let next = fm_lines[j];
                if next.starts_with(' ') || next.starts_with('\t') || next.trim().is_empty() {
                    block.push(next.trim());
                    j += 1;
                } else {
                    break;
                }
            }
            i = j;
            block
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            i += 1;
            unquote_yaml_scalar(val)
        };

        let clean = extracted.trim();
        if !clean.is_empty() {
            match key.as_str() {
                "name" if meta.name.is_none() => meta.name = Some(clean.to_owned()),
                "description" if meta.description.is_none() => {
                    meta.description = Some(clean.chars().take(400).collect());
                }
                _ => {}
            }
        }
    }
    meta
}

fn unquote_yaml_scalar(val: &str) -> String {
    let trimmed = val.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn should_skip_entry(name: &str) -> bool {
    matches!(
        name,
        ".git" | ".DS_Store" | "Thumbs.db" | SKILL_MARKER_FILE | "__MACOSX"
    )
}

/// Computes a deterministic SHA-256 digest of a skill directory's contents.
pub fn hash_skill_dir(root: &Path) -> AppResult<String> {
    if !root.is_dir() {
        return Err(AppError::NotFound(format!(
            "技能目录不存在: {}",
            root.display()
        )));
    }
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    collect_files_recursive(root, root, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    for (rel, abs) in files {
        hasher.update(rel.as_bytes());
        hasher.update([0u8]);
        let bytes = fs::read(&abs)?;
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
        hasher.update([0u8]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

fn collect_files_recursive(
    root: &Path,
    cur: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> AppResult<()> {
    let mut entries: Vec<_> = fs::read_dir(cur)?.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let fname = entry.file_name();
        let name_str = fname.to_string_lossy();
        if should_skip_entry(&name_str) {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            // Follow symlink to regular file if it points inside, skip cycles.
            if path.is_file() {
                if let Ok(rel) = path.strip_prefix(root) {
                    out.push((rel_forward_slash(rel), path));
                }
            }
            continue;
        }
        if meta.is_dir() {
            collect_files_recursive(root, &path, out)?;
        } else if meta.is_file() {
            if let Ok(rel) = path.strip_prefix(root) {
                out.push((rel_forward_slash(rel), path));
            }
        }
    }
    Ok(())
}

fn rel_forward_slash(rel: &Path) -> String {
    rel.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Recursively copies a skill directory to `dest`, skipping `.git` / OS junk / old markers.
pub fn copy_skill_dir_contents(src: &Path, dest: &Path) -> AppResult<()> {
    if !src.is_dir() {
        return Err(AppError::NotFound(format!(
            "源技能目录不存在: {}",
            src.display()
        )));
    }
    fs::create_dir_all(dest)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let fname = entry.file_name();
        let name_str = fname.to_string_lossy();
        if should_skip_entry(&name_str) {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dest.join(&fname);
        let meta = fs::symlink_metadata(&src_path)?;
        if meta.file_type().is_symlink() {
            if src_path.is_dir() {
                copy_skill_dir_contents(&src_path, &dst_path)?;
            } else if src_path.is_file() {
                fs::copy(&src_path, &dst_path)?;
            }
        } else if meta.is_dir() {
            copy_skill_dir_contents(&src_path, &dst_path)?;
        } else if meta.is_file() {
            fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

/// Copies a source skill directory into `<app_data_dir>/library/skills/<name>`, returning `(dest_path, content_hash, parsed_meta)`.
pub fn store_skill_in_library(
    app_data_dir: &Path,
    skill_name: &str,
    src_dir: &Path,
) -> AppResult<(PathBuf, String, ParsedSkillMeta)> {
    let clean_name = validate_resource_name("技能", skill_name)?;
    if find_skill_md(src_dir).is_none() {
        return Err(AppError::InvalidInput(format!(
            "目录 {} 中未找到 SKILL.md",
            src_dir.display()
        )));
    }
    let root = library_skills_dir(app_data_dir);
    fs::create_dir_all(&root)?;
    let dest = root.join(&clean_name);

    // Stage into a sibling temp folder then swap so an interrupted copy never corrupts an existing skill.
    let tmp = root.join(format!(".{clean_name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let copy_res = copy_skill_dir_contents(src_dir, &tmp);
    if let Err(err) = copy_res {
        let _ = fs::remove_dir_all(&tmp);
        return Err(err);
    }

    if dest.exists() || dest.symlink_metadata().is_ok() {
        remove_dir_or_symlink(&dest)?;
    }
    fs::rename(&tmp, &dest)?;

    let hash = hash_skill_dir(&dest)?;
    let meta = parse_skill_frontmatter(&dest);
    Ok((dest, hash, meta))
}

pub fn remove_dir_or_symlink(path: &Path) -> AppResult<()> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    if meta.file_type().is_symlink() {
        #[cfg(target_os = "windows")]
        {
            if fs::remove_dir(path).is_err() {
                fs::remove_file(path)?;
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            fs::remove_file(path)?;
        }
    } else if meta.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn create_dir_symlink(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src, dst)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(src, dst)
    }
}

fn read_copy_marker(dir: &Path) -> Option<SkillCopyMarker> {
    let raw = fs::read_to_string(dir.join(SKILL_MARKER_FILE)).ok()?;
    let marker: SkillCopyMarker = serde_json::from_str(&raw).ok()?;
    (marker.managed_by == "switchyard").then_some(marker)
}

fn write_copy_marker(dir: &Path, skill_name: &str, content_hash: &str) -> AppResult<()> {
    let marker = SkillCopyMarker {
        managed_by: "switchyard".to_owned(),
        skill_name: skill_name.to_owned(),
        content_hash: content_hash.to_owned(),
    };
    let bytes = serde_json::to_vec_pretty(&marker)?;
    write_config_atomic(&dir.join(SKILL_MARKER_FILE), &bytes)
}

fn symlink_points_to(link: &Path, expected_target: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(link) else {
        return false;
    };
    if !meta.file_type().is_symlink() {
        return false;
    }
    let Ok(raw_target) = fs::read_link(link) else {
        return false;
    };
    let resolved = if raw_target.is_absolute() {
        raw_target
    } else {
        link.parent()
            .unwrap_or_else(|| Path::new("."))
            .join(raw_target)
    };
    let a = resolved.canonicalize().unwrap_or(resolved);
    let b = expected_target
        .canonicalize()
        .unwrap_or_else(|_| expected_target.to_path_buf());
    a == b
}

fn symlink_points_under(link: &Path, root: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(link) else {
        return false;
    };
    if !meta.file_type().is_symlink() {
        return false;
    }
    let Ok(raw_target) = fs::read_link(link) else {
        return false;
    };
    let resolved = if raw_target.is_absolute() {
        raw_target
    } else {
        link.parent()
            .unwrap_or_else(|| Path::new("."))
            .join(raw_target)
    };
    let a = resolved.canonicalize().unwrap_or(resolved);
    let b = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    a.starts_with(&b)
}

/// Reconciles one agent/project skills folder against the desired list of managed skills.
/// Automatically enforces marked real copies when `requires_copy` is true (e.g. Antigravity & Windows).
#[allow(clippy::too_many_arguments)]
pub fn reconcile_skills_dir(
    db: &Database,
    app_data_dir: &Path,
    scope_key: &str,
    label: &str,
    target_skills_dir: &Path,
    requires_copy: bool,
    desired: &[&SkillSummary],
    report: &mut LibrarySyncReport,
) -> AppResult<()> {
    let target_root_str = target_skills_dir.display().to_string();
    let applied_all = db.list_library_applied(scope_key, "skill")?;
    let applied_here: HashMap<String, AppliedRecord> = applied_all
        .into_iter()
        .filter(|r| r.target_path == target_root_str)
        .map(|r| (r.item_name.clone(), r))
        .collect();

    if desired.is_empty() && applied_here.is_empty() {
        return Ok(());
    }

    let lib_skills_root = library_skills_dir(app_data_dir);
    let desired_names: HashSet<&str> = desired.iter().map(|s| s.name.as_str()).collect();

    // 1. Remove skills that Switchyard previously placed here and are no longer desired.
    for (name, rec) in &applied_here {
        if desired_names.contains(name.as_str()) {
            continue;
        }
        let dest = target_skills_dir.join(name);
        if fs::symlink_metadata(&dest).is_ok() {
            let is_our_link = symlink_points_under(&dest, &lib_skills_root);
            let marker = read_copy_marker(&dest);
            if is_our_link {
                let _ = remove_dir_or_symlink(&dest);
                report.written_files.push(dest.display().to_string());
            } else if let Some(m) = marker {
                if m.skill_name.eq_ignore_ascii_case(name) {
                    let cur_hash = hash_skill_dir(&dest).unwrap_or_default();
                    if cur_hash != rec.content_hash {
                        report.warnings.push(format!(
                            "{label} 中的技能副本「{name}」已被手动修改，已保留文件仅解除托管"
                        ));
                    } else {
                        let _ = remove_dir_or_symlink(&dest);
                        report.written_files.push(dest.display().to_string());
                    }
                }
            }
        }
        db.remove_library_applied(scope_key, "skill", &target_root_str, name)?;
    }

    if !desired.is_empty() {
        fs::create_dir_all(target_skills_dir)?;
    }

    // 2. Place or refresh each desired skill.
    for skill in desired {
        let src = PathBuf::from(&skill.storage_path);
        if !src.is_dir() {
            report.warnings.push(format!(
                "资源库中的技能目录缺失，已跳过「{}」",
                skill.name
            ));
            continue;
        }
        let current_lib_hash = if !skill.content_hash.is_empty() {
            skill.content_hash.clone()
        } else {
            hash_skill_dir(&src).unwrap_or_default()
        };
        let dest = target_skills_dir.join(&skill.name);
        let applied_rec = applied_here.get(&skill.name);
        let exists_meta = fs::symlink_metadata(&dest).ok();

        let is_our_link = symlink_points_to(&dest, &src);
        let marker = read_copy_marker(&dest);
        let is_our_copy = marker
            .as_ref()
            .is_some_and(|m| m.skill_name.eq_ignore_ascii_case(&skill.name));

        if let Some(meta) = &exists_meta {
            if !is_our_link && !is_our_copy && applied_rec.is_none() {
                // Unmanaged entry exists: check if identical content so we can safely adopt it,
                // otherwise refuse to clobber user's own skill.
                let same_content = if meta.is_dir() && !meta.file_type().is_symlink() {
                    hash_skill_dir(&dest)
                        .ok()
                        .is_some_and(|h| h == current_lib_hash)
                } else {
                    false
                };
                if !same_content {
                    report.skipped.push(format!(
                        "{label} 已存在同名手动技能「{}」，已保留原目录未覆盖",
                        skill.name
                    ));
                    continue;
                }
            }
        }

        if requires_copy {
            // Antigravity (and Windows): always use real directory copies with ownership marker.
            if let Some(meta) = &exists_meta {
                if !meta.file_type().is_symlink() && is_our_copy {
                    // Fast O(1) check: if marker & applied record already match current library hash,
                    // skip full directory tree re-hashing so toggling another skill stays instant.
                    if marker
                        .as_ref()
                        .is_some_and(|m| m.content_hash == current_lib_hash)
                        && applied_rec
                            .is_some_and(|r| r.content_hash == current_lib_hash)
                    {
                        continue;
                    }
                    let dest_hash = hash_skill_dir(&dest).unwrap_or_default();
                    if dest_hash == current_lib_hash {
                        // Already byte-identical -> refresh applied record and skip disk write.
                        db.upsert_library_applied(
                            scope_key,
                            "skill",
                            &target_root_str,
                            &skill.name,
                            &current_lib_hash,
                            "copy",
                        )?;
                        continue;
                    }
                    if let Some(rec) = applied_rec {
                        if dest_hash != rec.content_hash {
                            report.warnings.push(format!(
                                "{label} 中的技能副本「{}」存在本地修改，未覆盖",
                                skill.name
                            ));
                            continue;
                        }
                    }
                }
                remove_dir_or_symlink(&dest)?;
            }
            copy_skill_dir_contents(&src, &dest)?;
            write_copy_marker(&dest, &skill.name, &current_lib_hash)?;
            db.upsert_library_applied(
                scope_key,
                "skill",
                &target_root_str,
                &skill.name,
                &current_lib_hash,
                "copy",
            )?;
            report.written_files.push(dest.display().to_string());
        } else {
            // Unix non-Antigravity: prefer symlink, fall back to marked copy if symlink fails.
            if is_our_link {
                db.upsert_library_applied(
                    scope_key,
                    "skill",
                    &target_root_str,
                    &skill.name,
                    &current_lib_hash,
                    "symlink",
                )?;
                continue;
            }
            if exists_meta.is_some() {
                remove_dir_or_symlink(&dest)?;
            }
            match create_dir_symlink(&src, &dest) {
                Ok(()) => {
                    db.upsert_library_applied(
                        scope_key,
                        "skill",
                        &target_root_str,
                        &skill.name,
                        &current_lib_hash,
                        "symlink",
                    )?;
                    report.written_files.push(dest.display().to_string());
                }
                Err(_) => {
                    copy_skill_dir_contents(&src, &dest)?;
                    write_copy_marker(&dest, &skill.name, &current_lib_hash)?;
                    db.upsert_library_applied(
                        scope_key,
                        "skill",
                        &target_root_str,
                        &skill.name,
                        &current_lib_hash,
                        "copy",
                    )?;
                    report.written_files.push(dest.display().to_string());
                }
            }
        }
    }

    Ok(())
}

/// Discovers unmanaged skills across all visible local agents' global skills directories.
pub fn scan_agent_skills_in(
    db: &Database,
    app_data_dir: &Path,
    home: &Path,
    check_system: bool,
) -> AppResult<Vec<DiscoveredAgentSkill>> {
    let bound = db.collect_bound_library_agent_ids()?;
    let agents = visible_agents_in(home, &bound, check_system);
    let lib_root = library_skills_dir(app_data_dir);
    let existing_lib: HashSet<String> = db
        .list_library_skills()?
        .into_iter()
        .map(|s| s.name.to_ascii_lowercase())
        .collect();

    let mut grouped: BTreeMap<String, (String, Option<String>, Vec<String>, PathBuf)> =
        BTreeMap::new();

    for info in &agents {
        let Some(id) = AgentId::parse(&info.id) else {
            continue;
        };
        let target = target_for_in(id, home, check_system);
        if !target.skills_dir.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&target.skills_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let dir_name = entry.file_name().to_string_lossy().into_owned();
            if dir_name.starts_with('.') || !path.is_dir() {
                continue;
            }
            if find_skill_md(&path).is_none() {
                continue;
            }
            // Skip skills already managed by Switchyard.
            if symlink_points_under(&path, &lib_root) || read_copy_marker(&path).is_some() {
                continue;
            }
            // Skip Magpie's internal skill-router stub.
            if dir_name == "magpie-skills" {
                continue;
            }

            let meta = parse_skill_frontmatter(&path);
            let key = dir_name.to_ascii_lowercase();
            grouped
                .entry(key)
                .and_modify(|(_, desc, found_agents, _)| {
                    if desc.is_none() {
                        *desc = meta.description.clone();
                    }
                    if !found_agents.contains(&info.id) {
                        found_agents.push(info.id.clone());
                    }
                })
                .or_insert_with(|| {
                    (
                        dir_name,
                        meta.description,
                        vec![info.id.clone()],
                        path.clone(),
                    )
                });
        }
    }

    let mut out = Vec::with_capacity(grouped.len());
    for (key, (name, description, found_in_agents, source_path)) in grouped {
        out.push(DiscoveredAgentSkill {
            name,
            description,
            found_in_agents,
            source_path: source_path.display().to_string(),
            already_in_library: existing_lib.contains(&key),
        });
    }
    Ok(out)
}

/// Discovers all skill directories (containing `SKILL.md`) inside `root` up to `max_depth`.
pub fn discover_skills_in_dir(root: &Path, max_depth: usize) -> Vec<(String, PathBuf, ParsedSkillMeta)> {
    let mut out = Vec::new();
    let mut seen_names = HashSet::new();
    discover_skills_walk(root, 0, max_depth, &mut seen_names, &mut out);
    out.sort_by_key(|a| a.0.to_ascii_lowercase());
    out
}

fn discover_skills_walk(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    seen_names: &mut HashSet<String>,
    out: &mut Vec<(String, PathBuf, ParsedSkillMeta)>,
) {
    if !dir.is_dir() {
        return;
    }
    if find_skill_md(dir).is_some() {
        let meta = parse_skill_frontmatter(dir);
        let fallback_name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("skill")
            .to_owned();
        let candidate_name = meta
            .name
            .as_deref()
            .and_then(|n| validate_resource_name("技能", n).ok())
            .or_else(|| validate_resource_name("技能", &fallback_name).ok())
            .unwrap_or_else(|| sanitize_skill_name(&fallback_name));
        let key = candidate_name.to_ascii_lowercase();
        if seen_names.insert(key) {
            out.push((candidate_name, dir.to_path_buf(), meta));
        }
        return;
    }
    if depth >= max_depth {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut subdirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            p.is_dir()
                && !matches!(
                    name,
                    ".git" | "node_modules" | "target" | "dist" | "build" | "__pycache__"
                )
        })
        .collect();
    subdirs.sort();
    for sub in subdirs {
        discover_skills_walk(&sub, depth + 1, max_depth, seen_names, out);
    }
}

fn sanitize_skill_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c| c == '-' || c == '.');
    if trimmed.is_empty() {
        "imported-skill".to_owned()
    } else {
        trimmed.chars().take(64).collect()
    }
}

/// Scans a user-specified local folder and returns preview candidates for skill import.
pub fn preview_local_skills(db: &Database, dir: &Path) -> AppResult<SkillImportPreview> {
    if !dir.is_dir() {
        return Err(AppError::NotFound(format!(
            "目录不存在: {}",
            dir.display()
        )));
    }
    let existing: HashSet<String> = db
        .list_library_skills()?
        .into_iter()
        .map(|s| s.name.to_ascii_lowercase())
        .collect();
    let discovered = discover_skills_in_dir(dir, 3);
    let candidates = discovered
        .into_iter()
        .map(|(name, path, meta)| {
            let rel = path
                .strip_prefix(dir)
                .ok()
                .map(rel_forward_slash)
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
        source_type: "local".to_owned(),
        source_label: dir.display().to_string(),
        resolved_ref: None,
        candidates,
    })
}

/// Imports selected skill relative paths from a local folder into Switchyard's library.
pub fn import_skills_from_local_dir(
    db: &Database,
    app_data_dir: &Path,
    root_dir: &Path,
    selected_rel_paths: &[String],
    agents: &[String],
) -> AppResult<Vec<SkillSummary>> {
    let discovered = discover_skills_in_dir(root_dir, 3);
    let wanted: HashSet<&str> = selected_rel_paths.iter().map(String::as_str).collect();
    let mut imported = Vec::new();

    for (name, path, meta) in discovered {
        let rel = path
            .strip_prefix(root_dir)
            .ok()
            .map(rel_forward_slash)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| ".".to_owned());
        if !wanted.is_empty() && !wanted.contains(rel.as_str()) {
            continue;
        }
        let (dest, hash, parsed) = store_skill_in_library(app_data_dir, &name, &path)?;
        let desc = parsed.description.or(meta.description);
        let stored = db.upsert_library_skill(&CreateSkillRecord {
            name: &name,
            description: desc.as_deref(),
            source_type: "local",
            source_url: Some(&path.display().to_string()),
            source_ref: None,
            source_subpath: Some(&rel),
            storage_path: &dest.display().to_string(),
            content_hash: &hash,
            enabled: true,
            agents,
            note: None,
        })?;
        imported.push(stored);
    }

    if imported.is_empty() {
        return Err(AppError::InvalidInput(
            "未找到选中的有效技能（每个技能目录需包含 SKILL.md）".to_owned(),
        ));
    }
    Ok(imported)
}

// -----------------------------------------------------------------------------
// GitHub Skill Source Parsing & Fetching
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubSkillSource {
    pub owner: String,
    pub repo: String,
    pub branch: Option<String>,
    pub subpath: Option<String>,
    pub clone_url: String,
    pub display_label: String,
}

/// Parses a GitHub repo/tree URL or `owner/repo[/subpath]` shorthand into a structured descriptor.
pub fn parse_github_skill_url(raw: &str) -> AppResult<GitHubSkillSource> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput("请输入 GitHub 仓库地址".to_owned()));
    }

    let path_str = if let Some(rest) = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
        .or_else(|| trimmed.strip_prefix("github.com/"))
    {
        rest.split(['?', '#']).next().unwrap_or(rest)
    } else if !trimmed.contains("://") && trimmed.contains('/') {
        trimmed.split(['?', '#']).next().unwrap_or(trimmed)
    } else {
        return Err(AppError::InvalidInput(
            "请输入有效的 GitHub 地址，例如 https://github.com/owner/repo 或 owner/repo"
                .to_owned(),
        ));
    };

    let parts: Vec<&str> = path_str
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() < 2 {
        return Err(AppError::InvalidInput(
            "GitHub 地址至少需要包含 owner/repo".to_owned(),
        ));
    }

    let owner = parts[0].to_owned();
    let repo = parts[1].trim_end_matches(".git").to_owned();
    if owner.is_empty()
        || repo.is_empty()
        || !owner
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        || !repo
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(AppError::InvalidInput("GitHub owner/repo 格式无效".to_owned()));
    }

    let (branch, subpath) = if parts.len() >= 4 && (parts[2] == "tree" || parts[2] == "blob") {
        let br = parts[3].to_owned();
        let mut sub_parts = parts[4..].to_vec();
        if parts[2] == "blob"
            && sub_parts
                .last()
                .is_some_and(|last| last.eq_ignore_ascii_case("SKILL.md"))
        {
            sub_parts.pop();
        }
        let sub = (!sub_parts.is_empty()).then(|| sub_parts.join("/"));
        (Some(br), sub)
    } else if parts.len() > 2 {
        (None, Some(parts[2..].join("/")))
    } else {
        (None, None)
    };

    let clone_url = format!("https://github.com/{owner}/{repo}.git");
    let display_label = match (&branch, &subpath) {
        (Some(b), Some(s)) => format!("{owner}/{repo}@{b}/{s}"),
        (Some(b), None) => format!("{owner}/{repo}@{b}"),
        (None, Some(s)) => format!("{owner}/{repo}/{s}"),
        (None, None) => format!("{owner}/{repo}"),
    };

    Ok(GitHubSkillSource {
        owner,
        repo,
        branch,
        subpath,
        clone_url,
        display_label,
    })
}

/// Fetches a GitHub skill repository/subpath into a temporary directory.
/// Prefers shallow `git clone --depth 1` and automatically falls back to GitHub REST Contents API
/// when `git` is unavailable.
pub async fn fetch_github_source_to_temp(
    spec: &GitHubSkillSource,
) -> AppResult<(tempfile::TempDir, PathBuf, Option<String>)> {
    let tmp = tempfile::tempdir()?;
    let checkout_dir = tmp.path().join("repo");

    if let Ok(resolved_ref) = try_git_shallow_clone(spec, &checkout_dir).await {
        let scan_root = match &spec.subpath {
            Some(sub) => checkout_dir.join(sub),
            None => checkout_dir,
        };
        if !scan_root.is_dir() {
            return Err(AppError::NotFound(format!(
                "仓库中未找到指定路径: {}",
                spec.subpath.as_deref().unwrap_or("")
            )));
        }
        return Ok((tmp, scan_root, resolved_ref));
    }

    // Fallback: GitHub Contents API (zero git CLI required).
    let api_dir = tmp.path().join("api");
    fs::create_dir_all(&api_dir)?;
    let resolved_ref = fetch_via_github_api(spec, &api_dir).await?;
    Ok((tmp, api_dir, resolved_ref))
}

async fn try_git_shallow_clone(
    spec: &GitHubSkillSource,
    dest: &Path,
) -> AppResult<Option<String>> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("clone")
        .arg("--depth")
        .arg("1")
        .arg("--single-branch");
    if let Some(ref br) = spec.branch {
        cmd.arg("--branch").arg(br);
    }
    cmd.arg(&spec.clone_url)
        .arg(dest)
        .env("GIT_TERMINAL_PROMPT", "0");

    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = tokio::time::timeout(std::time::Duration::from_secs(45), cmd.output())
        .await
        .map_err(|_| AppError::InvalidInput("git clone 超时".to_owned()))?
        .map_err(|e| AppError::InvalidInput(format!("无法运行 git: {e}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::InvalidInput(format!(
            "git clone 失败: {}",
            stderr.trim()
        )));
    }

    // Read HEAD short commit SHA.
    let mut rev_cmd = tokio::process::Command::new("git");
    rev_cmd
        .args(["rev-parse", "--short", "HEAD"])
        .current_dir(dest);
    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        rev_cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let sha = rev_cmd
        .output()
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty());

    Ok(sha.or_else(|| spec.branch.clone()))
}

async fn fetch_via_github_api(
    spec: &GitHubSkillSource,
    dest_root: &Path,
) -> AppResult<Option<String>> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .user_agent(format!("Switchyard/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| AppError::InvalidInput(format!("初始化 HTTP 客户端失败: {e}")))?;

    let mut visited_files = 0usize;
    let max_files = 120usize;
    let base_subpath = spec.subpath.clone().unwrap_or_default();

    let mut queue: Vec<(String, PathBuf, usize)> = vec![(base_subpath, dest_root.to_path_buf(), 0)];
    while let Some((api_path, local_dir, depth)) = queue.pop() {
        if depth > 4 || visited_files >= max_files {
            continue;
        }
        let mut url = format!(
            "https://api.github.com/repos/{}/{}/contents",
            spec.owner, spec.repo
        );
        if !api_path.is_empty() {
            url.push('/');
            url.push_str(api_path.trim_start_matches('/'));
        }
        if let Some(ref br) = spec.branch {
            url.push_str("?ref=");
            url.push_str(br);
        }

        let resp = client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|e| AppError::InvalidInput(format!("连接 GitHub API 失败: {e}")))?;
        if !resp.status().is_success() {
            return Err(AppError::InvalidInput(format!(
                "无法从 GitHub 读取 {} (HTTP {})",
                spec.display_label,
                resp.status().as_u16()
            )));
        }
        let payload: Value = resp
            .json()
            .await
            .map_err(|e| AppError::InvalidInput(format!("解析 GitHub API 响应失败: {e}")))?;
        let entries = payload
            .as_array()
            .ok_or_else(|| AppError::InvalidInput("GitHub 目标不是目录".to_owned()))?;

        fs::create_dir_all(&local_dir)?;
        for entry in entries {
            if visited_files >= max_files {
                break;
            }
            let Some(name) = entry.get("name").and_then(Value::as_str) else {
                continue;
            };
            let Some(kind) = entry.get("type").and_then(Value::as_str) else {
                continue;
            };
            if should_skip_entry(name) || name == "node_modules" || name == "target" {
                continue;
            }
            if kind == "file" {
                if let Some(dl_url) = entry.get("download_url").and_then(Value::as_str) {
                    let bytes = client
                        .get(dl_url)
                        .send()
                        .await
                        .map_err(|e| AppError::InvalidInput(format!("下载 GitHub 文件失败: {e}")))?
                        .bytes()
                        .await
                        .map_err(|e| AppError::InvalidInput(format!("读取 GitHub 文件失败: {e}")))?;
                    fs::write(local_dir.join(name), &bytes)?;
                    visited_files += 1;
                }
            } else if kind == "dir" {
                if let Some(next_path) = entry.get("path").and_then(Value::as_str) {
                    queue.push((next_path.to_owned(), local_dir.join(name), depth + 1));
                }
            }
        }
    }

    Ok(spec.branch.clone())
}
