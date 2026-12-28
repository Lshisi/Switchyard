//! Seamless Codex thread `model_provider` migration between Official (`openai`) and
//! Switchyard Relay Mode (`swyard`).
//!
//! Codex Desktop pins each conversation thread's `model_provider` in both its local SQLite
//! index (`state_<N>.sqlite` -> `threads.model_provider`) and the first line (`session_meta`)
//! of the thread's rollout JSONL file. Resuming an official thread after switching `config.toml`
//! to relay mode (or vice versa) otherwise sends requests to the thread's old provider and fails
//! with `model_not_found`.
//!
//! Because Codex's `history_mode = "paginated"` persists absolute byte offsets into rollout
//! JSONL files (`thread_history_1.sqlite` and child forks' `history_base.end_byte_offset`),
//! every rewrite of line 0 (`session_meta`) MUST preserve the exact byte length of line 0.
//! Both `"openai"` and `"swyard"` are 6 ASCII bytes, guaranteeing a 0-byte delta; shrinking
//! legacy `"switchyard_gateway"` / `"switchyard_*"` slugs pads with ASCII spaces right after
//! the JSON string token so byte offsets never shift.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::Value;

use crate::adapters::codex::gateway::{
    is_switchyard_gateway_slug, SWITCHYARD_GATEWAY_PROVIDER_SLUG,
};
use crate::core::db::Database;
use crate::error::{AppError, AppResult};

pub const CODEX_OFFICIAL_PROVIDER_SLUG: &str = "openai";

const MAX_JSON_SCAN_DEPTH: usize = 64;
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ThreadMigrationSummary {
    pub migrated: usize,
    pub skipped: usize,
}

#[derive(Debug)]
struct CandidateThread {
    id: String,
    old_provider: String,
    rollout_path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProviderValueSpan {
    val_start: usize,
    val_end: usize,
    pad_end: usize,
}

/// Returns true if a thread's `model_provider` is owned by Switchyard (current 6-byte gateway,
/// legacy `switchyard_gateway`, or legacy per-provider `switchyard_<hash>`).
pub fn is_switchyard_managed_provider(slug: &str) -> bool {
    is_switchyard_gateway_slug(slug) || slug.starts_with("switchyard_")
}

/// Migrates official (`openai`) and legacy Switchyard threads onto the 6-byte `swyard` gateway
/// so users can seamlessly continue existing Codex chats after switching to Relay Mode.
/// Never touches threads owned by unrelated third-party tools (e.g. `magpie`, `custom`).
pub fn migrate_codex_threads_to_relay(
    codex_home: &Path,
    db: &Database,
) -> AppResult<ThreadMigrationSummary> {
    migrate_codex_threads(codex_home, SWITCHYARD_GATEWAY_PROVIDER_SLUG, false, db)
}

/// Migrates Switchyard relay threads (`swyard`, legacy `switchyard_gateway`, `switchyard_*`)
/// back onto `openai` when switching to an official Codex account, clearing relay-prefixed
/// `threads.model` values (`<prefix>/<model>`) so Codex falls back to an official model.
pub fn migrate_codex_threads_to_official(
    codex_home: &Path,
    db: &Database,
) -> AppResult<ThreadMigrationSummary> {
    migrate_codex_threads(codex_home, CODEX_OFFICIAL_PROVIDER_SLUG, true, db)
}

fn should_migrate_provider(current_provider: &str, target_provider: &str) -> bool {
    if current_provider == target_provider {
        return false;
    }
    if target_provider == SWITCHYARD_GATEWAY_PROVIDER_SLUG {
        current_provider == CODEX_OFFICIAL_PROVIDER_SLUG
            || is_switchyard_managed_provider(current_provider)
    } else if target_provider == CODEX_OFFICIAL_PROVIDER_SLUG {
        is_switchyard_managed_provider(current_provider)
    } else {
        false
    }
}

/// Finds the highest-numbered Codex state SQLite database (`state_5.sqlite`, `state_6.sqlite`, ...).
pub fn find_latest_codex_state_db(codex_home: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(codex_home).ok()?;
    let mut candidates: Vec<(u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(middle) = name
            .strip_prefix("state_")
            .and_then(|s| s.strip_suffix(".sqlite"))
        else {
            continue;
        };
        if let Ok(version) = middle.parse::<u64>() {
            candidates.push((version, path));
        }
    }
    candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
    candidates.into_iter().next().map(|(_, p)| p)
}

fn migrate_codex_threads(
    codex_home: &Path,
    target_provider: &str,
    clear_prefixed_model: bool,
    db: &Database,
) -> AppResult<ThreadMigrationSummary> {
    let Some(state_db_path) = find_latest_codex_state_db(codex_home) else {
        return Ok(ThreadMigrationSummary::default());
    };

    let mut conn = Connection::open(&state_db_path)?;
    conn.busy_timeout(SQLITE_BUSY_TIMEOUT)?;

    if !has_expected_threads_columns(&conn)? {
        return Ok(ThreadMigrationSummary::default());
    }

    let candidates = load_candidate_threads(&conn, target_provider)?;
    if candidates.is_empty() {
        return Ok(ThreadMigrationSummary::default());
    }

    let mut summary = ThreadMigrationSummary::default();
    let mut ready_for_db: Vec<CandidateThread> = Vec::new();
    let mut rewritten_rollouts: Vec<(PathBuf, Vec<u8>)> = Vec::new();

    for cand in candidates {
        let resolved_rollout = resolve_rollout_path(codex_home, &cand.rollout_path);
        match resolved_rollout {
            Some(path) if path.is_file() => {
                match rewrite_rollout_file_provider(&path, &cand.old_provider, target_provider) {
                    Ok(Some(original_line0)) => {
                        rewritten_rollouts.push((path, original_line0));
                        ready_for_db.push(cand);
                    }
                    Ok(None) => {
                        // Rollout already matches target_provider; still align SQLite row.
                        ready_for_db.push(cand);
                    }
                    Err(_) => {
                        // Skip safely without updating SQLite so DB and rollout never diverge.
                        summary.skipped += 1;
                    }
                }
            }
            _ => {
                // Rollout missing/deleted on disk; align SQLite metadata directly.
                ready_for_db.push(cand);
            }
        }
    }

    if ready_for_db.is_empty() {
        return Ok(summary);
    }

    let tx_res: AppResult<usize> = (|| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut updated_count = 0usize;
        for cand in &ready_for_db {
            let changed = if clear_prefixed_model {
                tx.execute(
                    "UPDATE threads
                     SET model_provider = ?1,
                         model = CASE WHEN model LIKE '%/%' THEN NULL ELSE model END
                     WHERE id = ?2 AND model_provider = ?3",
                    params![target_provider, cand.id, cand.old_provider],
                )?
            } else {
                tx.execute(
                    "UPDATE threads
                     SET model_provider = ?1
                     WHERE id = ?2 AND model_provider = ?3",
                    params![target_provider, cand.id, cand.old_provider],
                )?
            };
            updated_count += changed;
        }
        tx.commit()?;
        Ok(updated_count)
    })();

    match tx_res {
        Ok(updated_count) => {
            summary.migrated = updated_count;
            for cand in &ready_for_db {
                if target_provider == CODEX_OFFICIAL_PROVIDER_SLUG {
                    let _ = db.mark_codex_thread_returned_official(&cand.id);
                } else {
                    let _ = db.upsert_codex_thread_migration(
                        &cand.id,
                        &cand.old_provider,
                        target_provider,
                        &cand.rollout_path,
                    );
                }
            }
            Ok(summary)
        }
        Err(err) => {
            // Roll back any line-0 rollout rewrites so disk stays consistent with SQLite.
            for (path, original_line0) in rewritten_rollouts {
                let _ = restore_exact_line0(&path, &original_line0);
            }
            Err(err)
        }
    }
}

fn has_expected_threads_columns(conn: &Connection) -> AppResult<bool> {
    let mut stmt = conn.prepare("PRAGMA table_info(threads)")?;
    let cols: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .filter_map(Result::ok)
        .collect();
    Ok(cols.iter().any(|c| c == "id")
        && cols.iter().any(|c| c == "model_provider")
        && cols.iter().any(|c| c == "rollout_path"))
}

fn load_candidate_threads(
    conn: &Connection,
    target_provider: &str,
) -> AppResult<Vec<CandidateThread>> {
    let mut stmt = conn.prepare("SELECT id, model_provider, rollout_path FROM threads")?;
    let rows = stmt.query_map([], |row| {
        Ok(CandidateThread {
            id: row.get(0)?,
            old_provider: row.get(1)?,
            rollout_path: row.get(2)?,
        })
    })?;
    let mut out = Vec::new();
    for item in rows {
        let cand = item?;
        if should_migrate_provider(&cand.old_provider, target_provider) {
            out.push(cand);
        }
    }
    Ok(out)
}

fn resolve_rollout_path(codex_home: &Path, raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    if path.is_absolute() {
        Some(path)
    } else {
        Some(codex_home.join(path))
    }
}

/// Rewrites line 0 (`session_meta.payload.model_provider`) of a rollout JSONL file in-place
/// with zero byte-length change. Returns `Ok(Some(original_line0))` when written, `Ok(None)`
/// when already equal to `target_provider`, or `Err` if the line cannot be safely updated
/// without shifting byte offsets.
fn rewrite_rollout_file_provider(
    path: &Path,
    expected_old_provider: &str,
    target_provider: &str,
) -> AppResult<Option<Vec<u8>>> {
    let old_line = read_first_line_bytes(path)?;
    if old_line.is_empty() {
        return Err(AppError::InvalidInput("empty rollout file".to_owned()));
    }

    let Some(new_line) =
        rewrite_session_meta_line_exact_len(&old_line, Some(expected_old_provider), target_provider)?
    else {
        return Ok(None);
    };

    if new_line.len() != old_line.len() {
        return Err(AppError::InvalidInput(
            "session_meta byte length changed unexpectedly".to_owned(),
        ));
    }

    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let mut verify_buf = vec![0u8; old_line.len()];
    file.read_exact(&mut verify_buf)?;
    if verify_buf != old_line {
        return Err(AppError::InvalidInput(
            "rollout header changed concurrently".to_owned(),
        ));
    }
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&new_line)?;
    file.sync_all()?;

    Ok(Some(old_line))
}

fn restore_exact_line0(path: &Path, original_line0: &[u8]) -> AppResult<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(original_line0)?;
    file.sync_all()?;
    Ok(())
}

fn read_first_line_bytes(path: &Path) -> AppResult<Vec<u8>> {
    let file = OpenOptions::new().read(true).open(path)?;
    let mut reader = BufReader::new(file);
    let mut buf = Vec::new();
    reader.read_until(b'\n', &mut buf)?;
    Ok(buf)
}

/// Pure exact-length rewriter for line 0 (`session_meta`) of a Codex rollout JSONL file.
///
/// Guarantees:
/// - Returned byte vector ALWAYS has the exact same length as `line_bytes` (including `\r\n` / `\n`).
/// - Uses an RFC 8259 JSON scanner to locate the true `payload.model_provider` string token,
///   ignoring any decoy occurrences inside `base_instructions`, `cwd`, or nested structures.
/// - Re-parses the rewritten JSON to guarantee structural validity before returning.
pub fn rewrite_session_meta_line_exact_len(
    line_bytes: &[u8],
    expected_old_provider: Option<&str>,
    target_provider: &str,
) -> AppResult<Option<Vec<u8>>> {
    let parsed: Value = serde_json::from_slice(line_bytes)?;
    if parsed.get("type").and_then(Value::as_str) != Some("session_meta") {
        return Err(AppError::InvalidInput(
            "line 0 is not a session_meta event".to_owned(),
        ));
    }
    let Some(current_provider) = parsed
        .pointer("/payload/model_provider")
        .and_then(Value::as_str)
    else {
        return Err(AppError::InvalidInput(
            "session_meta missing payload.model_provider".to_owned(),
        ));
    };

    if current_provider == target_provider {
        return Ok(None);
    }
    if let Some(expected) = expected_old_provider {
        if current_provider != expected {
            return Err(AppError::InvalidInput(format!(
                "session_meta provider mismatch: expected {expected}, found {current_provider}"
            )));
        }
    }

    let span = find_payload_model_provider_span(line_bytes).ok_or_else(|| {
        AppError::InvalidInput("could not locate payload.model_provider span".to_owned())
    })?;

    let decoded_span: String = serde_json::from_slice(&line_bytes[span.val_start..span.val_end])?;
    if decoded_span != current_provider {
        return Err(AppError::InvalidInput(
            "located JSON span does not match payload.model_provider".to_owned(),
        ));
    }

    let encoded_target = serde_json::to_vec(target_provider)?;
    let available = span.pad_end - span.val_start;
    if encoded_target.len() > available {
        return Err(AppError::InvalidInput(format!(
            "target provider `{target_provider}` ({} bytes) exceeds available in-place slot ({available} bytes)",
            encoded_target.len()
        )));
    }

    let mut out = line_bytes.to_vec();
    out[span.val_start..span.val_start + encoded_target.len()].copy_from_slice(&encoded_target);
    for b in &mut out[span.val_start + encoded_target.len()..span.pad_end] {
        *b = b' ';
    }

    debug_assert_eq!(out.len(), line_bytes.len());
    let reparsed: Value = serde_json::from_slice(&out)?;
    if reparsed.pointer("/payload/model_provider").and_then(Value::as_str) != Some(target_provider)
    {
        return Err(AppError::InvalidInput(
            "rewritten session_meta failed post-write verification".to_owned(),
        ));
    }

    Ok(Some(out))
}

fn find_payload_model_provider_span(buf: &[u8]) -> Option<ProviderValueSpan> {
    let mut pos = 0usize;
    skip_json_ws(buf, &mut pos);
    if *buf.get(pos)? != b'{' {
        return None;
    }
    pos += 1;

    loop {
        skip_json_ws(buf, &mut pos);
        if *buf.get(pos)? == b'}' {
            return None;
        }
        let (k_start, k_end) = scan_json_string(buf, &mut pos)?;
        let key: String = serde_json::from_slice(&buf[k_start..k_end]).ok()?;
        skip_json_ws(buf, &mut pos);
        if *buf.get(pos)? != b':' {
            return None;
        }
        pos += 1;
        skip_json_ws(buf, &mut pos);

        if key == "payload" && buf.get(pos) == Some(&b'{') {
            return find_model_provider_in_object(buf, &mut pos);
        }
        skip_json_value(buf, &mut pos, 0)?;

        skip_json_ws(buf, &mut pos);
        match *buf.get(pos)? {
            b',' => pos += 1,
            b'}' => return None,
            _ => return None,
        }
    }
}

fn find_model_provider_in_object(buf: &[u8], pos: &mut usize) -> Option<ProviderValueSpan> {
    if *buf.get(*pos)? != b'{' {
        return None;
    }
    *pos += 1;

    loop {
        skip_json_ws(buf, pos);
        if *buf.get(*pos)? == b'}' {
            return None;
        }
        let (k_start, k_end) = scan_json_string(buf, pos)?;
        let key: String = serde_json::from_slice(&buf[k_start..k_end]).ok()?;
        skip_json_ws(buf, pos);
        if *buf.get(*pos)? != b':' {
            return None;
        }
        *pos += 1;
        skip_json_ws(buf, pos);

        if key == "model_provider" {
            let (val_start, val_end) = scan_json_string(buf, pos)?;
            let mut pad_end = val_end;
            while buf.get(pad_end) == Some(&b' ') {
                pad_end += 1;
            }
            if matches!(
                buf.get(pad_end),
                Some(b',' | b'}' | b'\t' | b'\r' | b'\n')
            ) {
                return Some(ProviderValueSpan {
                    val_start,
                    val_end,
                    pad_end,
                });
            }
            return None;
        }

        skip_json_value(buf, pos, 0)?;

        skip_json_ws(buf, pos);
        match *buf.get(*pos)? {
            b',' => *pos += 1,
            b'}' => return None,
            _ => return None,
        }
    }
}

fn skip_json_ws(buf: &[u8], pos: &mut usize) {
    while matches!(buf.get(*pos), Some(b' ' | b'\t' | b'\r' | b'\n')) {
        *pos += 1;
    }
}

fn scan_json_string(buf: &[u8], pos: &mut usize) -> Option<(usize, usize)> {
    if *buf.get(*pos)? != b'"' {
        return None;
    }
    let start = *pos;
    *pos += 1;
    while *pos < buf.len() {
        match buf[*pos] {
            b'\\' => {
                *pos += 2;
                if *pos > buf.len() {
                    return None;
                }
            }
            b'"' => {
                *pos += 1;
                return Some((start, *pos));
            }
            _ => *pos += 1,
        }
    }
    None
}

fn skip_json_value(buf: &[u8], pos: &mut usize, depth: usize) -> Option<()> {
    if depth > MAX_JSON_SCAN_DEPTH {
        return None;
    }
    skip_json_ws(buf, pos);
    match *buf.get(*pos)? {
        b'"' => {
            scan_json_string(buf, pos)?;
            Some(())
        }
        b'{' => {
            *pos += 1;
            skip_json_ws(buf, pos);
            if buf.get(*pos) == Some(&b'}') {
                *pos += 1;
                return Some(());
            }
            loop {
                skip_json_ws(buf, pos);
                scan_json_string(buf, pos)?;
                skip_json_ws(buf, pos);
                if *buf.get(*pos)? != b':' {
                    return None;
                }
                *pos += 1;
                skip_json_value(buf, pos, depth + 1)?;
                skip_json_ws(buf, pos);
                match *buf.get(*pos)? {
                    b',' => *pos += 1,
                    b'}' => {
                        *pos += 1;
                        return Some(());
                    }
                    _ => return None,
                }
            }
        }
        b'[' => {
            *pos += 1;
            skip_json_ws(buf, pos);
            if buf.get(*pos) == Some(&b']') {
                *pos += 1;
                return Some(());
            }
            loop {
                skip_json_value(buf, pos, depth + 1)?;
                skip_json_ws(buf, pos);
                match *buf.get(*pos)? {
                    b',' => *pos += 1,
                    b']' => {
                        *pos += 1;
                        return Some(());
                    }
                    _ => return None,
                }
            }
        }
        _ => {
            let start = *pos;
            while *pos < buf.len()
                && !matches!(buf[*pos], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n')
            {
                *pos += 1;
            }
            if *pos == start {
                None
            } else {
                Some(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_mock_codex_state_db(path: &Path) -> Connection {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE threads (
                id TEXT PRIMARY KEY,
                rollout_path TEXT NOT NULL,
                model_provider TEXT NOT NULL,
                model TEXT,
                history_mode TEXT NOT NULL DEFAULT 'paginated'
            );",
        )
        .unwrap();
        conn
    }

    #[test]
    fn rewrite_session_meta_should_swap_openai_and_swyard_with_zero_byte_shift() {
        let line = br#"{"timestamp":"2026-12-28T03:00:00Z","type":"session_meta","payload":{"id":"t1","base_instructions":"Example \"model_provider\":\"openai\" inside prompt","history_mode":"paginated","model_provider":"openai","cwd":"/tmp"}}"#;
        let mut with_nl = line.to_vec();
        with_nl.push(b'\n');

        let to_relay = rewrite_session_meta_line_exact_len(&with_nl, Some("openai"), "swyard")
            .unwrap()
            .unwrap();
        assert_eq!(to_relay.len(), with_nl.len());
        let val: Value = serde_json::from_slice(&to_relay).unwrap();
        assert_eq!(val["payload"]["model_provider"], "swyard");
        // Decoy inside base_instructions must remain untouched.
        assert_eq!(
            val["payload"]["base_instructions"],
            r#"Example "model_provider":"openai" inside prompt"#
        );

        let back_official =
            rewrite_session_meta_line_exact_len(&to_relay, Some("swyard"), "openai")
                .unwrap()
                .unwrap();
        assert_eq!(back_official, with_nl);
    }

    #[test]
    fn rewrite_session_meta_should_pad_shrinking_legacy_slug_and_preserve_crlf() {
        let line = b"{\"type\":\"session_meta\",\"payload\":{\"model_provider\":\"switchyard_gateway\",\"history_mode\":\"paginated\"}}\r\n";

        let to_swyard =
            rewrite_session_meta_line_exact_len(line, Some("switchyard_gateway"), "swyard")
                .unwrap()
                .unwrap();
        assert_eq!(to_swyard.len(), line.len());
        assert!(to_swyard.ends_with(b"\r\n"));
        let v1: Value = serde_json::from_slice(&to_swyard).unwrap();
        assert_eq!(v1["payload"]["model_provider"], "swyard");

        // Subsequent round-trip back to openai must keep exact byte length too.
        let to_openai = rewrite_session_meta_line_exact_len(&to_swyard, Some("swyard"), "openai")
            .unwrap()
            .unwrap();
        assert_eq!(to_openai.len(), line.len());
        let v2: Value = serde_json::from_slice(&to_openai).unwrap();
        assert_eq!(v2["payload"]["model_provider"], "openai");
    }

    #[test]
    fn rewrite_session_meta_should_refuse_length_increasing_provider_on_paginated_line() {
        let line = b"{\"type\":\"session_meta\",\"payload\":{\"model_provider\":\"openai\",\"history_mode\":\"paginated\"}}\n";
        let res = rewrite_session_meta_line_exact_len(line, Some("openai"), "switchyard_gateway");
        assert!(res.is_err());
    }

    #[test]
    fn find_latest_codex_state_db_should_pick_highest_numeric_version() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("state_4.sqlite"), b"").unwrap();
        fs::write(dir.path().join("state_5.sqlite"), b"").unwrap();
        fs::write(dir.path().join("state_10.sqlite"), b"").unwrap();
        fs::write(dir.path().join("state_10.sqlite-wal"), b"").unwrap();

        let latest = find_latest_codex_state_db(dir.path()).unwrap();
        assert_eq!(latest.file_name().unwrap(), "state_10.sqlite");
    }

    #[test]
    fn end_to_end_migration_should_preserve_byte_offsets_ignore_magpie_and_clear_prefixed_model() {
        let dir = tempfile::tempdir().unwrap();
        let codex_home = dir.path().join("codex");
        let sessions_dir = codex_home.join("sessions");
        fs::create_dir_all(&sessions_dir).unwrap();

        let app_db = Database::open(&dir.path().join("switchyard.sqlite")).unwrap();
        let state_db_path = codex_home.join("state_5.sqlite");
        let state_conn = create_mock_codex_state_db(&state_db_path);

        let tail = "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-6.3-astra\"}}\n";

        let openai_rollout = sessions_dir.join("t-openai.jsonl");
        let openai_line0 = "{\"type\":\"session_meta\",\"payload\":{\"id\":\"t-openai\",\"history_mode\":\"paginated\",\"model_provider\":\"openai\"}}\n";
        let openai_tail_offset = openai_line0.len();
        fs::write(&openai_rollout, format!("{openai_line0}{tail}")).unwrap();

        let legacy_rollout = sessions_dir.join("t-legacy.jsonl");
        let legacy_line0 = "{\"type\":\"session_meta\",\"payload\":{\"id\":\"t-legacy\",\"history_mode\":\"paginated\",\"model_provider\":\"switchyard_gateway\"}}\n";
        let legacy_tail_offset = legacy_line0.len();
        fs::write(&legacy_rollout, format!("{legacy_line0}{tail}")).unwrap();

        let magpie_rollout = sessions_dir.join("t-magpie.jsonl");
        let magpie_line0 = "{\"type\":\"session_meta\",\"payload\":{\"id\":\"t-magpie\",\"history_mode\":\"paginated\",\"model_provider\":\"magpie\"}}\n";
        fs::write(&magpie_rollout, format!("{magpie_line0}{tail}")).unwrap();

        state_conn
            .execute(
                "INSERT INTO threads (id, rollout_path, model_provider, model) VALUES (?1, ?2, ?3, ?4)",
                params![
                    "t-openai",
                    openai_rollout.to_string_lossy().as_ref(),
                    "openai",
                    "sadai/gpt-6.3-astra"
                ],
            )
            .unwrap();
        state_conn
            .execute(
                "INSERT INTO threads (id, rollout_path, model_provider, model) VALUES (?1, ?2, ?3, ?4)",
                params![
                    "t-legacy",
                    legacy_rollout.to_string_lossy().as_ref(),
                    "switchyard_gateway",
                    "deepseek/deepseek-flash"
                ],
            )
            .unwrap();
        state_conn
            .execute(
                "INSERT INTO threads (id, rollout_path, model_provider, model) VALUES (?1, ?2, ?3, ?4)",
                params![
                    "t-magpie",
                    magpie_rollout.to_string_lossy().as_ref(),
                    "magpie",
                    "sadai/gpt-6.2-sol"
                ],
            )
            .unwrap();
        drop(state_conn);

        // 1. Switch Official -> Relay Mode (`swyard`)
        let to_relay = migrate_codex_threads_to_relay(&codex_home, &app_db).unwrap();
        assert_eq!(to_relay.migrated, 2);
        assert_eq!(to_relay.skipped, 0);

        // Verify tail byte offsets did not move by even 1 byte!
        let openai_after = fs::read(&openai_rollout).unwrap();
        assert_eq!(&openai_after[openai_tail_offset..], tail.as_bytes());
        let legacy_after = fs::read(&legacy_rollout).unwrap();
        assert_eq!(&legacy_after[legacy_tail_offset..], tail.as_bytes());

        // Magpie thread must be completely untouched.
        assert_eq!(
            fs::read_to_string(&magpie_rollout).unwrap(),
            format!("{magpie_line0}{tail}")
        );

        let check_conn = Connection::open(&state_db_path).unwrap();
        let p_openai: String = check_conn
            .query_row("SELECT model_provider FROM threads WHERE id = 't-openai'", [], |r| r.get(0))
            .unwrap();
        let p_legacy: String = check_conn
            .query_row("SELECT model_provider FROM threads WHERE id = 't-legacy'", [], |r| r.get(0))
            .unwrap();
        let p_magpie: String = check_conn
            .query_row("SELECT model_provider FROM threads WHERE id = 't-magpie'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(p_openai, "swyard");
        assert_eq!(p_legacy, "swyard");
        assert_eq!(p_magpie, "magpie");
        drop(check_conn);

        // 2. Switch Relay Mode (`swyard`) -> Official (`openai`)
        let to_official = migrate_codex_threads_to_official(&codex_home, &app_db).unwrap();
        assert_eq!(to_official.migrated, 2);
        assert_eq!(to_official.skipped, 0);

        let check_conn = Connection::open(&state_db_path).unwrap();
        let (p_openai2, m_openai2): (String, Option<String>) = check_conn
            .query_row(
                "SELECT model_provider, model FROM threads WHERE id = 't-openai'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let (p_legacy2, m_legacy2): (String, Option<String>) = check_conn
            .query_row(
                "SELECT model_provider, model FROM threads WHERE id = 't-legacy'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let (p_magpie2, m_magpie2): (String, Option<String>) = check_conn
            .query_row(
                "SELECT model_provider, model FROM threads WHERE id = 't-magpie'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();

        assert_eq!(p_openai2, "openai");
        assert_eq!(m_openai2, None); // relay-prefixed model cleared
        assert_eq!(p_legacy2, "openai");
        assert_eq!(m_legacy2, None); // relay-prefixed model cleared
        assert_eq!(p_magpie2, "magpie");
        assert_eq!(m_magpie2.as_deref(), Some("sadai/gpt-6.2-sol")); // untouched

        // Byte offsets still identical after full round-trip.
        let openai_final = fs::read(&openai_rollout).unwrap();
        assert_eq!(&openai_final[openai_tail_offset..], tail.as_bytes());
        let legacy_final = fs::read(&legacy_rollout).unwrap();
        assert_eq!(&legacy_final[legacy_tail_offset..], tail.as_bytes());
    }
}
