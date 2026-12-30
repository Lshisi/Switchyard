use std::collections::HashMap;
use std::path::Path;

use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use uuid::Uuid;

use crate::adapters::codex::pelican::PelicanRunRecord;
use crate::adapters::codex::quota::ParsedWindowSnapshot;
use crate::adapters::codex::relay::OfficialCodexModelInfo;
use crate::core::warmup::WarmupWindowRecord;
use crate::error::{AppError, AppResult};
use crate::models::{
    AccountSummary, AppSettings, CodexQuotaSummary, ConfigBackupRecord, CreateAccountRequest,
    CreateInstanceRequest, CreateModelRequest, CreateProviderRequest, InstanceProfileSummary,
    ModelCatalogEntry, OperationLogEntry, PairedPeerSummary, PlatformKind, ProviderModelInput,
    ProviderSummary, QuotaGroupSummary, UpdateLanPeerPolicyRequest, UpdateModelPreferenceRequest,
    UpdateProviderRequest,
};

const SCHEMA_SQL: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS accounts (
    id TEXT PRIMARY KEY,
    platform TEXT NOT NULL,
    canonical_identity TEXT NOT NULL,
    display_name TEXT NOT NULL,
    email TEXT NOT NULL,
    note TEXT,
    has_password INTEGER NOT NULL DEFAULT 0,
    has_2fa INTEGER NOT NULL DEFAULT 0,
    has_sensitive_note INTEGER NOT NULL DEFAULT 0,
    plan_type TEXT,
    credential_ref TEXT,
    secret_note_ref TEXT,
    token_generation INTEGER NOT NULL DEFAULT 1,
    requires_reauth INTEGER NOT NULL DEFAULT 0,
    reauth_reason TEXT,
    enabled INTEGER NOT NULL DEFAULT 1,
    last_checked_at TEXT,
    created_at TEXT NOT NULL,
    UNIQUE(platform, canonical_identity)
);

CREATE TABLE IF NOT EXISTS providers (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    protocol TEXT NOT NULL,
    wire_api TEXT NOT NULL,
    base_url TEXT NOT NULL,
    credential_ref TEXT,
    has_api_key INTEGER NOT NULL DEFAULT 0,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS models (
    id TEXT PRIMARY KEY,
    source_type TEXT NOT NULL,
    source_id TEXT NOT NULL,
    model_id TEXT NOT NULL,
    display_name TEXT NOT NULL,
    capabilities_json TEXT,
    context_window INTEGER,
    available INTEGER NOT NULL DEFAULT 1,
    UNIQUE(source_type, source_id, model_id)
);

CREATE TABLE IF NOT EXISTS model_preferences (
    model_uid TEXT PRIMARY KEY REFERENCES models(id) ON DELETE CASCADE,
    visible INTEGER NOT NULL DEFAULT 1,
    sort_order INTEGER NOT NULL DEFAULT 0,
    favorite INTEGER NOT NULL DEFAULT 0,
    group_name TEXT,
    is_default INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS instance_profiles (
    id TEXT PRIMARY KEY,
    platform TEXT NOT NULL,
    name TEXT NOT NULL,
    is_default INTEGER NOT NULL DEFAULT 0,
    bind_mode TEXT NOT NULL,
    bind_target_id TEXT,
    config_dir TEXT NOT NULL,
    user_data_dir TEXT,
    shared_assets_policy TEXT,
    extra_args_json TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS quota_snapshots (
    id TEXT PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    scope TEXT NOT NULL DEFAULT 'account',
    window_type TEXT NOT NULL,
    remaining_ratio REAL,
    reset_at TEXT,
    source TEXT NOT NULL,
    collected_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS config_backups (
    id TEXT PRIMARY KEY,
    platform TEXT NOT NULL,
    instance_id TEXT NOT NULL,
    target_path TEXT NOT NULL,
    backup_path TEXT NOT NULL,
    before_sha256 TEXT NOT NULL,
    reason TEXT NOT NULL,
    restored_at TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS warmup_plans (
    id TEXT PRIMARY KEY,
    account_id TEXT NOT NULL UNIQUE REFERENCES accounts(id) ON DELETE CASCADE,
    mode TEXT NOT NULL,
    daily_times_json TEXT,
    chain_order INTEGER NOT NULL DEFAULT 0,
    trigger_used_threshold INTEGER,
    max_daily_runs INTEGER NOT NULL DEFAULT 3,
    paused INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS warmup_window_states (
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    window_name TEXT NOT NULL,
    last_resets_at TEXT,
    last_used REAL,
    warmed_at TEXT,
    last_daily_key TEXT,
    pending INTEGER NOT NULL DEFAULT 0,
    failed_count INTEGER NOT NULL DEFAULT 0,
    idle_retries INTEGER NOT NULL DEFAULT 0,
    next_retry_at TEXT,
    window_absent INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(account_id, window_name)
);

CREATE TABLE IF NOT EXISTS operation_logs (
    id TEXT PRIMARY KEY,
    category TEXT NOT NULL,
    target_summary TEXT NOT NULL,
    trigger_reason TEXT NOT NULL,
    result TEXT NOT NULL,
    error_message TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS app_settings (
    key TEXT PRIMARY KEY,
    value_json TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS paired_peers (
    device_id TEXT PRIMARY KEY,
    device_name TEXT NOT NULL,
    os TEXT NOT NULL,
    public_key TEXT NOT NULL,
    last_addr TEXT,
    sync_providers INTEGER NOT NULL DEFAULT 1,
    sync_secret_notes INTEGER NOT NULL DEFAULT 1,
    sync_codex_oauth INTEGER NOT NULL DEFAULT 0,
    role TEXT NOT NULL DEFAULT 'follower',
    last_seen_at TEXT
);

CREATE TABLE IF NOT EXISTS sync_leases (
    resource_type TEXT NOT NULL,
    resource_id TEXT NOT NULL,
    holder_device_id TEXT NOT NULL,
    token_generation INTEGER NOT NULL DEFAULT 1,
    updated_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    PRIMARY KEY(resource_type, resource_id)
);

CREATE TABLE IF NOT EXISTS pelican_runs (
    id TEXT PRIMARY KEY,
    target_type TEXT NOT NULL,
    target_id TEXT NOT NULL,
    target_label TEXT NOT NULL,
    requested_model TEXT NOT NULL,
    response_model TEXT,
    effort TEXT NOT NULL,
    prompt TEXT NOT NULL,
    status TEXT NOT NULL,
    html TEXT,
    raw_reply TEXT NOT NULL,
    error_message TEXT,
    ttft_ms INTEGER,
    duration_ms INTEGER NOT NULL,
    output_tokens INTEGER,
    tokens_per_second REAL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS codex_thread_migrations (
    thread_id TEXT PRIMARY KEY,
    original_provider TEXT NOT NULL,
    current_provider TEXT NOT NULL,
    rollout_path TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS library_mcp_servers (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    transport TEXT NOT NULL,
    command TEXT,
    args_json TEXT NOT NULL DEFAULT '[]',
    url TEXT,
    secret_ref TEXT,
    has_secrets INTEGER NOT NULL DEFAULT 0,
    enabled INTEGER NOT NULL DEFAULT 1,
    agents_json TEXT NOT NULL DEFAULT '[]',
    note TEXT,
    startup_timeout_sec INTEGER,
    tool_timeout_sec INTEGER,
    sort_order INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS library_mcp_health (
    server_id TEXT PRIMARY KEY REFERENCES library_mcp_servers(id) ON DELETE CASCADE,
    config_hash TEXT NOT NULL,
    state TEXT NOT NULL,
    tools_count INTEGER NOT NULL DEFAULT 0,
    tools_json TEXT NOT NULL DEFAULT '[]',
    why TEXT,
    detail TEXT,
    latency_ms INTEGER NOT NULL DEFAULT 0,
    checked_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS library_skills (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    description TEXT,
    source_type TEXT NOT NULL,
    source_url TEXT,
    source_ref TEXT,
    source_subpath TEXT,
    storage_path TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    agents_json TEXT NOT NULL DEFAULT '[]',
    note TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS library_projects (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    root_path TEXT NOT NULL UNIQUE,
    mcp_bindings_json TEXT NOT NULL DEFAULT '{}',
    skill_bindings_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS library_applied (
    scope_key TEXT NOT NULL,
    kind TEXT NOT NULL,
    target_path TEXT NOT NULL,
    item_name TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    install_mode TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY(scope_key, kind, target_path, item_name)
);
"#;

pub struct Database {
    pub(crate) conn: Connection,
}

impl Database {
    pub fn open(path: &Path) -> AppResult<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(SCHEMA_SQL)?;
        let db = Self { conn };
        db.cleanup_legacy_seed_models()?;
        db.backfill_provider_model_contexts()?;
        db.mark_interrupted_pelican_runs()?;
        Ok(db)
    }

    fn backfill_provider_model_contexts(&self) -> AppResult<()> {
        let _ = self.conn.execute(
            "UPDATE models
             SET context_window = (
                 SELECT om.context_window
                 FROM models om
                 WHERE om.source_type = 'official'
                   AND LOWER(om.model_id) = LOWER(models.model_id)
                   AND om.context_window IS NOT NULL
                 LIMIT 1
             )
             WHERE source_type = 'provider' AND context_window IS NULL",
            [],
        )?;
        Ok(())
    }

    fn mark_interrupted_pelican_runs(&self) -> AppResult<()> {
        let _ = self.conn.execute(
            "UPDATE pelican_runs
             SET status = 'error',
                 error_message = COALESCE(error_message, '应用重启，上次绘制任务已中断')
             WHERE status = 'running'",
            [],
        )?;
        Ok(())
    }

    /// One-time cleanup removing old Stage-1 hardcoded placeholder official models (`gpt-5.3-codex` / `gpt-5.2-codex-mini`)
    /// so only real synced official or provider models appear in the catalog.
    fn cleanup_legacy_seed_models(&self) -> AppResult<()> {
        let already: Option<String> = self
            .conn
            .query_row(
                "SELECT value_json FROM app_settings WHERE key = 'cleaned_seed_models_v1'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if already.is_some() {
            return Ok(());
        }
        self.conn.execute(
            "DELETE FROM models
             WHERE source_type = 'official'
               AND source_id = 'codex_official'
               AND context_window = 200000
               AND model_id IN ('gpt-5.3-codex', 'gpt-5.2-codex-mini')",
            [],
        )?;
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO app_settings (key, value_json, updated_at)
             VALUES ('cleaned_seed_models_v1', 'true', ?1)
             ON CONFLICT(key) DO UPDATE SET value_json = 'true', updated_at = excluded.updated_at",
            params![now],
        )?;
        Ok(())
    }

    pub fn get_settings(&self) -> AppResult<AppSettings> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value_json FROM app_settings WHERE key = 'global'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(json) => {
                let raw_val: serde_json::Value = serde_json::from_str(&json)?;
                let mut settings: AppSettings = serde_json::from_value(raw_val.clone())?;
                // Migrate legacy coupled settings where relay was encoded via `codexWarmupEnabled`
                // + non-zero `codexWarmupChainThreshold`.
                let has_relay_field = raw_val.get("codexWarmupRelayEnabled").is_some();
                let has_scope_field = raw_val.get("codexWarmupScope").is_some();
                let legacy_nonzero_threshold = settings.codex_warmup_chain_threshold > 0;
                if !has_relay_field {
                    settings.codex_warmup_relay_enabled =
                        settings.codex_warmup_enabled && legacy_nonzero_threshold;
                }
                if !has_scope_field {
                    settings.codex_warmup_scope = if legacy_nonzero_threshold {
                        "active_only".to_owned()
                    } else {
                        "all".to_owned()
                    };
                }
                if settings.codex_warmup_chain_threshold == 0 {
                    settings.codex_warmup_chain_threshold = 50;
                }
                Ok(settings)
            }
            None => Ok(AppSettings::default()),
        }
    }

    pub fn save_settings(&self, settings: &AppSettings) -> AppResult<()> {
        let json = serde_json::to_string(settings)?;
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO app_settings (key, value_json, updated_at) VALUES ('global', ?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
            params![json, now],
        )?;
        Ok(())
    }

    pub fn list_accounts(&self) -> AppResult<Vec<AccountSummary>> {
        let quota_map = self.get_latest_codex_quotas()?;
        let group_quota_map = self.get_latest_grouped_quotas()?;
        let mut stmt = self.conn.prepare(
            "SELECT id, platform, canonical_identity, display_name, email, note,
                    has_password, has_2fa, has_sensitive_note, credential_ref, plan_type,
                    token_generation, requires_reauth, reauth_reason, enabled,
                    last_checked_at, created_at
             FROM accounts
             ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            let id: String = row.get(0)?;
            let platform_str: String = row.get(1)?;
            let platform =
                PlatformKind::parse(&platform_str).unwrap_or(PlatformKind::Codex);
            let cred_ref: Option<String> = row.get(9)?;
            Ok(AccountSummary {
                quota: quota_map.get(&id).cloned(),
                quota_groups: group_quota_map.get(&id).cloned().unwrap_or_default(),
                id,
                platform,
                canonical_identity: row.get(2)?,
                display_name: row.get(3)?,
                email: row.get(4)?,
                note: row.get(5)?,
                has_password: row.get::<_, i64>(6)? != 0,
                has_2fa: row.get::<_, i64>(7)? != 0,
                has_sensitive_note: row.get::<_, i64>(8)? != 0,
                has_oauth_credential: cred_ref.as_deref().is_some_and(|s| !s.is_empty()),
                is_active: false,
                plan_type: row.get(10)?,
                token_generation: row.get(11)?,
                requires_reauth: row.get::<_, i64>(12)? != 0,
                reauth_reason: row.get(13)?,
                enabled: row.get::<_, i64>(14)? != 0,
                last_checked_at: row.get(15)?,
                created_at: row.get(16)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn upsert_oauth_account(
        &self,
        platform: PlatformKind,
        email: &str,
        plan_type: Option<&str>,
    ) -> AppResult<(AccountSummary, String)> {
        let trimmed_email = email.trim();
        if trimmed_email.is_empty() || !trimmed_email.contains('@') {
            return Err(AppError::InvalidInput("账号邮箱格式无效".to_owned()));
        }
        let canonical = trimmed_email.to_ascii_lowercase();
        let now = Utc::now().to_rfc3339();

        let existing: Option<(String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT id, credential_ref FROM accounts WHERE platform = ?1 AND canonical_identity = ?2",
                params![platform.as_str(), canonical],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        let (account_id, cred_ref) = if let Some((id, existing_cred_ref)) = existing {
            let cred_ref = existing_cred_ref
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("acct_cred_{}", id.replace('-', "")));
            self.conn.execute(
                "UPDATE accounts
                 SET email = ?1,
                     plan_type = COALESCE(?2, plan_type),
                     credential_ref = ?3,
                     token_generation = token_generation + 1,
                     requires_reauth = 0,
                     reauth_reason = NULL,
                     last_checked_at = ?4
                 WHERE id = ?5",
                params![trimmed_email, plan_type, cred_ref, now, id],
            )?;
            (id, cred_ref)
        } else {
            let id = Uuid::new_v4().to_string();
            let cred_ref = format!("acct_cred_{}", id.replace('-', ""));
            let secret_note_ref = format!("acct_note_{}", id.replace('-', ""));
            self.conn.execute(
                "INSERT INTO accounts (
                    id, platform, canonical_identity, display_name, email,
                    plan_type, credential_ref, secret_note_ref, last_checked_at, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
                params![
                    id,
                    platform.as_str(),
                    canonical,
                    trimmed_email,
                    trimmed_email,
                    plan_type,
                    cred_ref,
                    secret_note_ref,
                    now
                ],
            )?;
            (id, cred_ref)
        };

        let summary = self
            .list_accounts()?
            .into_iter()
            .find(|a| a.id == account_id)
            .ok_or_else(|| AppError::NotFound(format!("账号 {account_id}")))?;
        Ok((summary, cred_ref))
    }

    pub fn get_account_credential_meta(
        &self,
        account_id: &str,
    ) -> AppResult<(AccountSummary, Option<String>)> {
        let cred_ref: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT credential_ref FROM accounts WHERE id = ?1",
                params![account_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(cred_ref) = cred_ref else {
            return Err(AppError::NotFound(format!("账号 {account_id}")));
        };
        let summary = self
            .list_accounts()?
            .into_iter()
            .find(|a| a.id == account_id)
            .ok_or_else(|| AppError::NotFound(format!("账号 {account_id}")))?;
        Ok((summary, cred_ref.filter(|s| !s.is_empty())))
    }

    pub fn bump_token_generation_if_current(
        &self,
        account_id: &str,
        expected_generation: i64,
        plan_type: Option<&str>,
    ) -> AppResult<bool> {
        let now = Utc::now().to_rfc3339();
        let rows = self.conn.execute(
            "UPDATE accounts
             SET token_generation = token_generation + 1,
                 plan_type = COALESCE(?1, plan_type),
                 requires_reauth = 0,
                 reauth_reason = NULL,
                 last_checked_at = ?2
             WHERE id = ?3 AND token_generation = ?4",
            params![plan_type, now, account_id, expected_generation],
        )?;
        Ok(rows > 0)
    }

    pub fn mark_account_reauth_if_current(
        &self,
        account_id: &str,
        expected_generation: i64,
        reason: &str,
    ) -> AppResult<bool> {
        let rows = self.conn.execute(
            "UPDATE accounts
             SET requires_reauth = 1, reauth_reason = ?1
             WHERE id = ?2 AND token_generation = ?3",
            params![reason, account_id, expected_generation],
        )?;
        Ok(rows > 0)
    }

    /// 仅为仍绑定凭据的账号保存额度。
    pub fn save_codex_quota_snapshots(
        &self,
        account_id: &str,
        plan_type: Option<&str>,
        windows: &[ParsedWindowSnapshot],
        extra_groups: &[QuotaGroupSummary],
        collected_at: &str,
    ) -> AppResult<()> {
        // 已退出时丢弃迟到的额度结果，避免清掉重新授权提示。
        if self.conn.execute(
            "UPDATE accounts
             SET plan_type = COALESCE(?1, plan_type),
                 requires_reauth = 0,
                 reauth_reason = NULL,
                 last_checked_at = ?2
             WHERE id = ?3 AND credential_ref IS NOT NULL",
            params![plan_type, collected_at, account_id],
        )? == 0 {
            return Ok(());
        }

        self.conn.execute(
            "DELETE FROM quota_snapshots WHERE account_id = ?1",
            params![account_id],
        )?;

        for win in windows {
            let id = Uuid::new_v4().to_string();
            self.conn.execute(
                "INSERT INTO quota_snapshots (id, account_id, scope, window_type, remaining_ratio, reset_at, source, collected_at)
                 VALUES (?1, ?2, 'account', ?3, ?4, ?5, 'wham_usage', ?6)",
                params![
                    id,
                    account_id,
                    win.window_type,
                    win.remaining_ratio,
                    win.reset_at,
                    collected_at
                ],
            )?;
        }

        for g in extra_groups {
            let id = Uuid::new_v4().to_string();
            let ratio = f64::from(g.remaining_percent.clamp(0, 100)) / 100.0;
            self.conn.execute(
                "INSERT INTO quota_snapshots (id, account_id, scope, window_type, remaining_ratio, reset_at, source, collected_at)
                 VALUES (?1, ?2, ?3, 'group', ?4, ?5, 'wham_usage_extra', ?6)",
                params![id, account_id, g.group_name, ratio, g.reset_at, g.collected_at],
            )?;
        }
        Ok(())
    }

    pub fn save_grouped_quota_snapshots(
        &self,
        account_id: &str,
        groups: &[QuotaGroupSummary],
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "UPDATE accounts SET requires_reauth = 0, reauth_reason = NULL, last_checked_at = ?1 WHERE id = ?2",
            params![now, account_id],
        )?;
        self.conn.execute(
            "DELETE FROM quota_snapshots WHERE account_id = ?1 AND scope != 'account'",
            params![account_id],
        )?;
        for g in groups {
            let id = Uuid::new_v4().to_string();
            let ratio = f64::from(g.remaining_percent.clamp(0, 100)) / 100.0;
            self.conn.execute(
                "INSERT INTO quota_snapshots (id, account_id, scope, window_type, remaining_ratio, reset_at, source, collected_at)
                 VALUES (?1, ?2, ?3, 'group', ?4, ?5, 'antigravity_direct', ?6)",
                params![id, account_id, g.group_name, ratio, g.reset_at, g.collected_at],
            )?;
        }
        Ok(())
    }

    fn get_latest_grouped_quotas(&self) -> AppResult<HashMap<String, Vec<QuotaGroupSummary>>> {
        let mut stmt = self.conn.prepare(
            "SELECT account_id, scope, remaining_ratio, reset_at, collected_at
             FROM quota_snapshots
             WHERE scope != 'account'
             ORDER BY scope ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<f64>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?;

        let mut map: HashMap<String, Vec<QuotaGroupSummary>> = HashMap::new();
        for item in rows {
            let (account_id, scope, ratio, reset_at, collected_at) = item?;
            let pct = ratio
                .map(|r| (r * 100.0).ceil().clamp(0.0, 100.0) as i32)
                .unwrap_or(0);
            map.entry(account_id).or_default().push(QuotaGroupSummary {
                group_name: scope,
                remaining_percent: pct,
                reset_at,
                collected_at,
            });
        }
        Ok(map)
    }

    fn get_latest_codex_quotas(&self) -> AppResult<HashMap<String, CodexQuotaSummary>> {
        let mut stmt = self.conn.prepare(
            "SELECT account_id, window_type, remaining_ratio, reset_at, collected_at
             FROM quota_snapshots
             WHERE scope = 'account'
             ORDER BY collected_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<f64>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?;

        let mut map: HashMap<String, CodexQuotaSummary> = HashMap::new();
        for item in rows {
            let (account_id, window_type, ratio, reset_at, collected_at) = item?;
            let entry = map.entry(account_id).or_default();
            if entry.collected_at.is_none() {
                entry.collected_at = Some(collected_at);
            }
            let pct = ratio.map(|r| (r * 100.0).ceil().clamp(0.0, 100.0) as i32);
            match window_type.as_str() {
                "5h" if entry.hourly_remaining_percent.is_none() => {
                    entry.hourly_remaining_percent = pct;
                    entry.hourly_reset_at = reset_at;
                }
                "weekly" if entry.weekly_remaining_percent.is_none() => {
                    entry.weekly_remaining_percent = pct;
                    entry.weekly_reset_at = reset_at;
                }
                _ => {}
            }
        }
        Ok(map)
    }

    pub fn create_account(&self, req: &CreateAccountRequest) -> AppResult<AccountSummary> {
        let email = req.email.trim().to_owned();
        if email.is_empty() || !email.contains('@') {
            return Err(AppError::InvalidInput("请输入有效的账号邮箱".to_owned()));
        }
        let canonical = email.to_ascii_lowercase();
        let display_name = req
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&email)
            .to_owned();
        let note = req
            .note
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let plan_type = req
            .plan_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let id = Uuid::new_v4().to_string();
        let secret_note_ref = format!("acct_note_{}", id.replace('-', ""));
        let now = Utc::now().to_rfc3339();

        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM accounts WHERE platform = ?1 AND canonical_identity = ?2",
                params![req.platform.as_str(), canonical],
                |row| row.get(0),
            )
            .optional()?;
        if existing.is_some() {
            return Err(AppError::InvalidInput(format!(
                "该平台下已存在账号 {email}"
            )));
        }

        self.conn.execute(
            "INSERT INTO accounts (
                id, platform, canonical_identity, display_name, email, note,
                plan_type, secret_note_ref, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                id,
                req.platform.as_str(),
                canonical,
                display_name,
                email,
                note,
                plan_type,
                secret_note_ref,
                now
            ],
        )?;

        Ok(AccountSummary {
            id,
            platform: req.platform,
            canonical_identity: canonical,
            display_name,
            email,
            note,
            has_password: false,
            has_2fa: false,
            has_sensitive_note: false,
            has_oauth_credential: false,
            is_active: false,
            plan_type,
            token_generation: 1,
            requires_reauth: false,
            reauth_reason: None,
            enabled: true,
            last_checked_at: None,
            created_at: now,
            quota: None,
            quota_groups: Vec::new(),
        })
    }

    pub fn get_account_note_meta(
        &self,
        account_id: &str,
    ) -> AppResult<(Option<String>, String)> {
        self.conn
            .query_row(
                "SELECT note, secret_note_ref FROM accounts WHERE id = ?1",
                params![account_id],
                |row| {
                    let note: Option<String> = row.get(0)?;
                    let secret_ref: Option<String> = row.get(1)?;
                    Ok((note, secret_ref))
                },
            )
            .optional()?
            .map(|(note, secret_ref)| {
                let resolved_ref = secret_ref
                    .unwrap_or_else(|| format!("acct_note_{}", account_id.replace('-', "")));
                (note, resolved_ref)
            })
            .ok_or_else(|| AppError::NotFound(format!("账号 {account_id}")))
    }

    pub fn update_account_note_summary(
        &self,
        account_id: &str,
        note: Option<&str>,
        secret_note_ref: &str,
        has_password: bool,
        has_2fa: bool,
        has_sensitive_note: bool,
    ) -> AppResult<()> {
        let updated = self.conn.execute(
            "UPDATE accounts
             SET note = ?1, secret_note_ref = ?2, has_password = ?3, has_2fa = ?4, has_sensitive_note = ?5
             WHERE id = ?6",
            params![
                note,
                secret_note_ref,
                i64::from(has_password),
                i64::from(has_2fa),
                i64::from(has_sensitive_note),
                account_id
            ],
        )?;
        if updated == 0 {
            return Err(AppError::NotFound(format!("账号 {account_id}")));
        }
        Ok(())
    }

    /// 只解除 OAuth 绑定，保留账号、启用设置和独立的密码及备注。密库删除失败时回滚。
    pub fn logout_account(
        &self,
        account_id: &str,
        delete_credential: impl FnOnce(&str) -> AppResult<()>,
    ) -> AppResult<()> {
        let tx = self.conn.unchecked_transaction()?;
        let (_, credential) = self.get_account_credential_meta(account_id)?;
        if let Some(reference) = credential {
            tx.execute(
                "UPDATE accounts SET credential_ref = NULL, token_generation = token_generation + 1,
                 requires_reauth = 1, reauth_reason = '已退出登录，请重新授权', last_checked_at = NULL
                 WHERE id = ?1",
                params![account_id],
            )?;
            delete_credential(&reference)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_account(&self, account_id: &str) -> AppResult<(Option<String>, Option<String>)> {
        let refs: Option<(Option<String>, Option<String>)> = self
            .conn
            .query_row(
                "SELECT credential_ref, secret_note_ref FROM accounts WHERE id = ?1",
                params![account_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some(refs) = refs else {
            return Err(AppError::NotFound(format!("账号 {account_id}")));
        };
        self.conn
            .execute("DELETE FROM accounts WHERE id = ?1", params![account_id])?;
        Ok(refs)
    }

    pub fn list_providers(&self) -> AppResult<Vec<ProviderSummary>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, protocol, wire_api, base_url, has_api_key, enabled, created_at
             FROM providers
             ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(ProviderSummary {
                id: row.get(0)?,
                name: row.get(1)?,
                protocol: row.get(2)?,
                wire_api: row.get(3)?,
                base_url: row.get(4)?,
                has_api_key: row.get::<_, i64>(5)? != 0,
                is_active: false,
                enabled: row.get::<_, i64>(6)? != 0,
                created_at: row.get(7)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn create_provider(
        &self,
        req: &CreateProviderRequest,
        credential_ref: Option<&str>,
    ) -> AppResult<ProviderSummary> {
        let name = req.name.trim().to_owned();
        let base_url = req.base_url.trim().trim_end_matches('/').to_owned();
        if name.is_empty() {
            return Err(AppError::InvalidInput("中转站名称不能为空".to_owned()));
        }
        if !base_url.starts_with("http://") && !base_url.starts_with("https://") {
            return Err(AppError::InvalidInput(
                "中转站地址必须以 http:// 或 https:// 开头".to_owned(),
            ));
        }

        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let has_api_key = credential_ref.is_some();

        self.conn.execute(
            "INSERT INTO providers (id, name, protocol, wire_api, base_url, credential_ref, has_api_key, enabled, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8)",
            params![
                id,
                name,
                req.protocol.trim(),
                req.wire_api.trim(),
                base_url,
                credential_ref,
                i64::from(has_api_key),
                now
            ],
        )?;

        Ok(ProviderSummary {
            id,
            name,
            protocol: req.protocol.trim().to_owned(),
            wire_api: req.wire_api.trim().to_owned(),
            base_url,
            has_api_key,
            is_active: false,
            enabled: true,
            created_at: now,
        })
    }

    pub fn get_provider_with_cred_ref(
        &self,
        provider_id: &str,
    ) -> AppResult<(ProviderSummary, Option<String>)> {
        self.conn
            .query_row(
                "SELECT id, name, protocol, wire_api, base_url, has_api_key, enabled, created_at, credential_ref
                 FROM providers WHERE id = ?1",
                params![provider_id],
                |row| {
                    let summary = ProviderSummary {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        protocol: row.get(2)?,
                        wire_api: row.get(3)?,
                        base_url: row.get(4)?,
                        has_api_key: row.get::<_, i64>(5)? != 0,
                        is_active: false,
                        enabled: row.get::<_, i64>(6)? != 0,
                        created_at: row.get(7)?,
                    };
                    let cred_ref: Option<String> = row.get(8)?;
                    Ok((summary, cred_ref.filter(|s| !s.is_empty())))
                },
            )
            .optional()?
            .ok_or_else(|| AppError::NotFound(format!("中转站 {provider_id}")))
    }

    pub fn update_provider(
        &self,
        req: &UpdateProviderRequest,
        new_cred_ref: Option<&str>,
    ) -> AppResult<(ProviderSummary, Option<String>)> {
        let name = req.name.trim().to_owned();
        let base_url = req.base_url.trim().trim_end_matches('/').to_owned();
        if name.is_empty() {
            return Err(AppError::InvalidInput("中转站名称不能为空".to_owned()));
        }
        if !base_url.starts_with("http://") && !base_url.starts_with("https://") {
            return Err(AppError::InvalidInput(
                "中转站地址必须以 http:// 或 https:// 开头".to_owned(),
            ));
        }

        let (_, old_cred_ref) = self.get_provider_with_cred_ref(&req.id)?;
        let mut replaced_old_ref = None;
        if let Some(next_ref) = new_cred_ref {
            replaced_old_ref = old_cred_ref;
            self.conn.execute(
                "UPDATE providers
                 SET name = ?1, wire_api = ?2, base_url = ?3, credential_ref = ?4, has_api_key = 1
                 WHERE id = ?5",
                params![name, req.wire_api.trim(), base_url, next_ref, req.id],
            )?;
        } else {
            self.conn.execute(
                "UPDATE providers
                 SET name = ?1, wire_api = ?2, base_url = ?3
                 WHERE id = ?4",
                params![name, req.wire_api.trim(), base_url, req.id],
            )?;
        }

        let (updated, _) = self.get_provider_with_cred_ref(&req.id)?;
        Ok((updated, replaced_old_ref))
    }

    pub fn replace_provider_models(
        &self,
        provider_id: &str,
        model_ids: &[String],
    ) -> AppResult<()> {
        let configs: Vec<ProviderModelInput> = model_ids
            .iter()
            .map(|m| ProviderModelInput {
                model_id: m.clone(),
                context_window: None,
            })
            .collect();
        self.replace_provider_models_with_configs(provider_id, &configs)
    }

    pub fn replace_provider_models_with_configs(
        &self,
        provider_id: &str,
        configs: &[ProviderModelInput],
    ) -> AppResult<()> {
        let desired: Vec<ProviderModelInput> = configs
            .iter()
            .filter_map(|c| {
                let clean = c.model_id.trim();
                if clean.is_empty() {
                    None
                } else {
                    Some(ProviderModelInput {
                        model_id: clean.to_owned(),
                        context_window: c.context_window.filter(|&v| v > 0),
                    })
                }
            })
            .collect();

        // Remove models for this provider that are no longer selected
        let existing: Vec<(String, String)> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, model_id FROM models WHERE source_type = 'provider' AND source_id = ?1",
            )?;
            let rows = stmt.query_map(params![provider_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            out
        };
        for (uid, slug) in existing {
            if !desired.iter().any(|d| d.model_id == slug) {
                self.conn
                    .execute("DELETE FROM models WHERE id = ?1", params![uid])?;
            }
        }
        self.upsert_provider_models_with_configs(provider_id, &desired)?;
        Ok(())
    }

    pub fn upsert_official_codex_models(
        &self,
        items: &[OfficialCodexModelInfo],
    ) -> AppResult<usize> {
        let mut added = 0usize;
        let has_any_default: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM model_preferences mp
             JOIN models m ON m.id = mp.model_uid
             WHERE m.source_type = 'official' AND mp.is_default = 1",
            [],
            |r| r.get(0),
        )?;
        let mut assigned_default = has_any_default > 0;

        for (idx, item) in items.iter().enumerate() {
            let existing: Option<String> = self
                .conn
                .query_row(
                    "SELECT id FROM models WHERE source_type = 'official' AND source_id = 'codex_official' AND model_id = ?1",
                    params![item.slug],
                    |row| row.get(0),
                )
                .optional()?;

            if let Some(uid) = existing {
                self.conn.execute(
                    "UPDATE models SET display_name = ?1, context_window = COALESCE(?2, context_window), available = 1 WHERE id = ?3",
                    params![item.display_name, item.context_window, uid],
                )?;
            } else {
                let id = Uuid::new_v4().to_string();
                self.conn.execute(
                    "INSERT INTO models (id, source_type, source_id, model_id, display_name, context_window, available)
                     VALUES (?1, 'official', 'codex_official', ?2, ?3, ?4, 1)",
                    params![id, item.slug, item.display_name, item.context_window],
                )?;
                let is_def = if !assigned_default && item.visible {
                    assigned_default = true;
                    true
                } else {
                    false
                };
                self.conn.execute(
                    "INSERT INTO model_preferences (model_uid, visible, sort_order, favorite, is_default)
                     VALUES (?1, ?2, ?3, 0, ?4)",
                    params![id, i64::from(item.visible), idx as i64, i64::from(is_def)],
                )?;
                added += 1;
            }
        }
        Ok(added)
    }

    pub fn upsert_provider_models(
        &self,
        provider_id: &str,
        model_ids: &[String],
    ) -> AppResult<usize> {
        let configs: Vec<ProviderModelInput> = model_ids
            .iter()
            .map(|m| ProviderModelInput {
                model_id: m.clone(),
                context_window: None,
            })
            .collect();
        self.upsert_provider_models_with_configs(provider_id, &configs)
    }

    pub fn upsert_provider_models_with_configs(
        &self,
        provider_id: &str,
        configs: &[ProviderModelInput],
    ) -> AppResult<usize> {
        let mut next_order: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM model_preferences",
            [],
            |row| row.get(0),
        )?;
        let mut added = 0usize;

        for cfg in configs {
            let clean = cfg.model_id.trim();
            if clean.is_empty() {
                continue;
            }
            let inferred_ctx: Option<i64> = cfg.context_window.filter(|&v| v > 0).or_else(|| {
                self.conn
                    .query_row(
                        "SELECT context_window FROM models
                         WHERE source_type = 'official' AND LOWER(model_id) = LOWER(?1) AND context_window IS NOT NULL
                         LIMIT 1",
                        params![clean],
                        |r| r.get(0),
                    )
                    .optional()
                    .ok()
                    .flatten()
            });

            let existing: Option<String> = self
                .conn
                .query_row(
                    "SELECT id FROM models WHERE source_type = 'provider' AND source_id = ?1 AND model_id = ?2",
                    params![provider_id, clean],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(uid) = existing {
                if cfg.context_window.is_some() {
                    self.conn.execute(
                        "UPDATE models SET context_window = ?1 WHERE id = ?2",
                        params![inferred_ctx, uid],
                    )?;
                } else if inferred_ctx.is_some() {
                    self.conn.execute(
                        "UPDATE models SET context_window = COALESCE(context_window, ?1) WHERE id = ?2",
                        params![inferred_ctx, uid],
                    )?;
                }
                continue;
            }
            let id = Uuid::new_v4().to_string();
            self.conn.execute(
                "INSERT INTO models (id, source_type, source_id, model_id, display_name, context_window, available)
                 VALUES (?1, 'provider', ?2, ?3, ?4, ?5, 1)",
                params![id, provider_id, clean, clean, inferred_ctx],
            )?;
            self.conn.execute(
                "INSERT INTO model_preferences (model_uid, visible, sort_order, favorite, is_default)
                 VALUES (?1, 1, ?2, 0, 0)",
                params![id, next_order],
            )?;
            next_order += 1;
            added += 1;
        }
        Ok(added)
    }

    pub fn list_instances(&self) -> AppResult<Vec<InstanceProfileSummary>> {
        let mut stmt = self.conn.prepare(
            "SELECT i.id, i.platform, i.name, i.bind_mode, i.bind_target_id,
                    COALESCE(a.email, p.name, '未绑定目标') AS target_label,
                    i.config_dir, i.user_data_dir, i.shared_assets_policy, i.created_at
             FROM instance_profiles i
             LEFT JOIN accounts a ON i.bind_mode = 'official_account' AND a.id = i.bind_target_id
             LEFT JOIN providers p ON i.bind_mode = 'provider' AND p.id = i.bind_target_id
             ORDER BY i.created_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            let shared_raw: Option<String> = row.get(8)?;
            let shared_assets: Vec<String> = shared_raw
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            Ok(InstanceProfileSummary {
                id: row.get(0)?,
                platform: row.get(1)?,
                name: row.get(2)?,
                bind_mode: row.get(3)?,
                bind_target_id: row.get(4)?,
                bind_target_label: row.get(5)?,
                config_dir: row.get(6)?,
                user_data_dir: row.get(7)?,
                shared_assets,
                cli_command: String::new(),
                running: false,
                pid: None,
                created_at: row.get(9)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn create_instance(
        &self,
        app_data_dir: &Path,
        req: &CreateInstanceRequest,
    ) -> AppResult<InstanceProfileSummary> {
        let name = req.name.trim().to_owned();
        if name.is_empty() {
            return Err(AppError::InvalidInput("实例名称不能为空".to_owned()));
        }
        if req.bind_mode != "official_account" && req.bind_mode != "provider" {
            return Err(AppError::InvalidInput("实例绑定模式无效".to_owned()));
        }

        let id = Uuid::new_v4().to_string();
        let short = id.replace('-', "");
        let inst_root = app_data_dir.join("instances").join(format!("codex-{}", &short[..8]));
        let config_dir = inst_root.join("codex-home").display().to_string();
        let user_data_dir = inst_root.join("app-data").display().to_string();
        let shared_json = serde_json::to_string(&req.shared_assets)?;
        let now = Utc::now().to_rfc3339();

        self.conn.execute(
            "INSERT INTO instance_profiles (
                id, platform, name, is_default, bind_mode, bind_target_id,
                config_dir, user_data_dir, shared_assets_policy, created_at
             ) VALUES (?1, 'codex', ?2, 0, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                id,
                name,
                req.bind_mode,
                req.bind_target_id,
                config_dir,
                user_data_dir,
                shared_json,
                now
            ],
        )?;

        self.list_instances()?
            .into_iter()
            .find(|i| i.id == id)
            .ok_or_else(|| AppError::NotFound(format!("实例 {id}")))
    }

    pub fn get_instance(&self, instance_id: &str) -> AppResult<InstanceProfileSummary> {
        self.list_instances()?
            .into_iter()
            .find(|i| i.id == instance_id)
            .ok_or_else(|| AppError::NotFound(format!("实例 {instance_id}")))
    }

    pub fn delete_instance(&self, instance_id: &str) -> AppResult<InstanceProfileSummary> {
        let inst = self.get_instance(instance_id)?;
        self.conn.execute(
            "DELETE FROM instance_profiles WHERE id = ?1",
            params![instance_id],
        )?;
        Ok(inst)
    }

    pub fn set_account_enabled(&self, account_id: &str, enabled: bool) -> AppResult<()> {
        let affected = self.conn.execute(
            "UPDATE accounts SET enabled = ?1 WHERE id = ?2",
            params![i64::from(enabled), account_id],
        )?;
        if affected == 0 {
            return Err(AppError::NotFound(format!("账号 {account_id}")));
        }
        Ok(())
    }

    pub fn set_provider_enabled(&self, provider_id: &str, enabled: bool) -> AppResult<()> {
        let affected = self.conn.execute(
            "UPDATE providers SET enabled = ?1 WHERE id = ?2",
            params![i64::from(enabled), provider_id],
        )?;
        if affected == 0 {
            return Err(AppError::NotFound(format!("中转站 {provider_id}")));
        }
        Ok(())
    }

    pub fn delete_provider(&self, provider_id: &str) -> AppResult<Option<String>> {
        let cred_ref: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT credential_ref FROM providers WHERE id = ?1",
                params![provider_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(cred_ref) = cred_ref else {
            return Err(AppError::NotFound(format!("中转站 {provider_id}")));
        };
        self.conn.execute(
            "DELETE FROM models WHERE source_type = 'provider' AND source_id = ?1",
            params![provider_id],
        )?;
        self.conn
            .execute("DELETE FROM providers WHERE id = ?1", params![provider_id])?;
        Ok(cred_ref)
    }

    pub fn list_models(&self) -> AppResult<Vec<ModelCatalogEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.id, m.source_type, m.source_id,
                    COALESCE(p.name, 'Codex 官方') AS source_name,
                    m.model_id, m.display_name, m.context_window, m.available,
                    COALESCE(pref.visible, 1), COALESCE(pref.sort_order, 0),
                    COALESCE(pref.favorite, 0), pref.group_name, COALESCE(pref.is_default, 0)
             FROM models m
             LEFT JOIN providers p ON m.source_type = 'provider' AND p.id = m.source_id
             LEFT JOIN model_preferences pref ON pref.model_uid = m.id
             ORDER BY COALESCE(pref.sort_order, 0) ASC, m.display_name ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(ModelCatalogEntry {
                id: row.get(0)?,
                source_type: row.get(1)?,
                source_id: row.get(2)?,
                source_name: row.get(3)?,
                model_id: row.get(4)?,
                display_name: row.get(5)?,
                context_window: row.get(6)?,
                available: row.get::<_, i64>(7)? != 0,
                visible: row.get::<_, i64>(8)? != 0,
                sort_order: row.get(9)?,
                favorite: row.get::<_, i64>(10)? != 0,
                group_name: row.get(11)?,
                is_default: row.get::<_, i64>(12)? != 0,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn create_model(&self, req: &CreateModelRequest) -> AppResult<ModelCatalogEntry> {
        let model_id = req.model_id.trim().to_owned();
        let display_name = req.display_name.trim().to_owned();
        if model_id.is_empty() || display_name.is_empty() {
            return Err(AppError::InvalidInput("模型 ID 与显示名不能为空".to_owned()));
        }
        let max_order: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(sort_order), -1) FROM model_preferences",
            [],
            |row| row.get(0),
        )?;

        let id = Uuid::new_v4().to_string();
        self.conn.execute(
            "INSERT INTO models (id, source_type, source_id, model_id, display_name, context_window, available)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1)",
            params![
                id,
                req.source_type.trim(),
                req.source_id.trim(),
                model_id,
                display_name,
                req.context_window
            ],
        )?;
        self.conn.execute(
            "INSERT INTO model_preferences (model_uid, visible, sort_order, favorite, is_default)
             VALUES (?1, 1, ?2, 0, 0)",
            params![id, max_order + 1],
        )?;

        self.list_models()?
            .into_iter()
            .find(|m| m.id == id)
            .ok_or_else(|| AppError::NotFound(format!("模型 {id}")))
    }

    pub fn update_model_preference(&self, req: &UpdateModelPreferenceRequest) -> AppResult<()> {
        let exists: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM models WHERE id = ?1",
                params![req.model_uid],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(AppError::NotFound(format!("模型 {}", req.model_uid)));
        }

        self.conn.execute(
            "INSERT OR IGNORE INTO model_preferences (model_uid, visible, sort_order, favorite, is_default)
             VALUES (?1, 1, 0, 0, 0)",
            params![req.model_uid],
        )?;

        if let Some(true) = req.is_default {
            self.conn
                .execute("UPDATE model_preferences SET is_default = 0", [])?;
        }
        if let Some(visible) = req.visible {
            self.conn.execute(
                "UPDATE model_preferences SET visible = ?1 WHERE model_uid = ?2",
                params![i64::from(visible), req.model_uid],
            )?;
        }
        if let Some(sort_order) = req.sort_order {
            self.conn.execute(
                "UPDATE model_preferences SET sort_order = ?1 WHERE model_uid = ?2",
                params![sort_order, req.model_uid],
            )?;
        }
        if let Some(favorite) = req.favorite {
            self.conn.execute(
                "UPDATE model_preferences SET favorite = ?1 WHERE model_uid = ?2",
                params![i64::from(favorite), req.model_uid],
            )?;
        }
        if let Some(ref group_name) = req.group_name {
            let clean = group_name.trim();
            let val = if clean.is_empty() { None } else { Some(clean) };
            self.conn.execute(
                "UPDATE model_preferences SET group_name = ?1 WHERE model_uid = ?2",
                params![val, req.model_uid],
            )?;
        }
        if let Some(is_default) = req.is_default {
            self.conn.execute(
                "UPDATE model_preferences SET is_default = ?1 WHERE model_uid = ?2",
                params![i64::from(is_default), req.model_uid],
            )?;
        }
        Ok(())
    }

    pub fn reorder_models(&self, ordered_uids: &[String]) -> AppResult<()> {
        for (idx, uid) in ordered_uids.iter().enumerate() {
            self.conn.execute(
                "UPDATE model_preferences SET sort_order = ?1 WHERE model_uid = ?2",
                params![idx as i64, uid],
            )?;
        }
        Ok(())
    }

    pub fn record_backup(&self, backup: &ConfigBackupRecord) -> AppResult<()> {
        self.conn.execute(
            "INSERT INTO config_backups (id, platform, instance_id, target_path, backup_path, before_sha256, reason, restored_at, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                backup.id,
                backup.platform,
                backup.instance_id,
                backup.target_path,
                backup.backup_path,
                backup.before_sha256,
                backup.reason,
                backup.restored_at,
                backup.created_at
            ],
        )?;
        Ok(())
    }

    pub fn get_backup(&self, backup_id: &str) -> AppResult<ConfigBackupRecord> {
        self.conn
            .query_row(
                "SELECT id, platform, instance_id, target_path, backup_path, before_sha256, reason, restored_at, created_at
                 FROM config_backups WHERE id = ?1",
                params![backup_id],
                |row| {
                    Ok(ConfigBackupRecord {
                        id: row.get(0)?,
                        platform: row.get(1)?,
                        instance_id: row.get(2)?,
                        target_path: row.get(3)?,
                        backup_path: row.get(4)?,
                        before_sha256: row.get(5)?,
                        reason: row.get(6)?,
                        restored_at: row.get(7)?,
                        created_at: row.get(8)?,
                    })
                },
            )
            .optional()?
            .ok_or_else(|| AppError::NotFound(format!("备份记录 {backup_id}")))
    }

    pub fn mark_backup_restored(&self, backup_id: &str) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "UPDATE config_backups SET restored_at = ?1 WHERE id = ?2",
            params![now, backup_id],
        )?;
        Ok(())
    }

    pub fn list_backups(&self, limit: usize) -> AppResult<Vec<ConfigBackupRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, platform, instance_id, target_path, backup_path, before_sha256, reason, restored_at, created_at
             FROM config_backups
             ORDER BY created_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| {
            Ok(ConfigBackupRecord {
                id: row.get(0)?,
                platform: row.get(1)?,
                instance_id: row.get(2)?,
                target_path: row.get(3)?,
                backup_path: row.get(4)?,
                before_sha256: row.get(5)?,
                reason: row.get(6)?,
                restored_at: row.get(7)?,
                created_at: row.get(8)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn append_log(
        &self,
        category: &str,
        target_summary: &str,
        trigger_reason: &str,
        result: &str,
        error_message: Option<&str>,
    ) -> AppResult<OperationLogEntry> {
        let entry = OperationLogEntry {
            id: Uuid::new_v4().to_string(),
            category: category.to_owned(),
            target_summary: target_summary.to_owned(),
            trigger_reason: trigger_reason.to_owned(),
            result: result.to_owned(),
            error_message: error_message.map(ToOwned::to_owned),
            created_at: Utc::now().to_rfc3339(),
        };
        self.conn.execute(
            "INSERT INTO operation_logs (id, category, target_summary, trigger_reason, result, error_message, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                entry.id,
                entry.category,
                entry.target_summary,
                entry.trigger_reason,
                entry.result,
                entry.error_message,
                entry.created_at
            ],
        )?;
        Ok(entry)
    }

    pub fn list_logs(&self, limit: usize) -> AppResult<Vec<OperationLogEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, category, target_summary, trigger_reason, result, error_message, created_at
             FROM operation_logs
             ORDER BY created_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| {
            Ok(OperationLogEntry {
                id: row.get(0)?,
                category: row.get(1)?,
                target_summary: row.get(2)?,
                trigger_reason: row.get(3)?,
                result: row.get(4)?,
                error_message: row.get(5)?,
                created_at: row.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn get_warmup_window_state(
        &self,
        account_id: &str,
        window_name: &str,
    ) -> AppResult<Option<WarmupWindowRecord>> {
        self.conn
            .query_row(
                "SELECT account_id, window_name, last_resets_at, last_used, warmed_at, last_daily_key,
                        pending, failed_count, idle_retries, next_retry_at, window_absent
                 FROM warmup_window_states
                 WHERE account_id = ?1 AND window_name = ?2",
                params![account_id, window_name],
                |row| {
                    Ok(WarmupWindowRecord {
                        account_id: row.get(0)?,
                        window_name: row.get(1)?,
                        last_resets_at: row.get(2)?,
                        last_used: row.get(3)?,
                        warmed_at: row.get(4)?,
                        last_daily_key: row.get(5)?,
                        pending: row.get::<_, i64>(6)? != 0,
                        failed_count: row.get(7)?,
                        idle_retries: row.get(8)?,
                        next_retry_at: row.get(9)?,
                        window_absent: row.get::<_, i64>(10)? != 0,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn save_warmup_window_state(&self, state: &WarmupWindowRecord) -> AppResult<()> {
        self.conn.execute(
            "INSERT INTO warmup_window_states (
                account_id, window_name, last_resets_at, last_used, warmed_at, last_daily_key,
                pending, failed_count, idle_retries, next_retry_at, window_absent
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(account_id, window_name) DO UPDATE SET
                last_resets_at = excluded.last_resets_at,
                last_used = excluded.last_used,
                warmed_at = excluded.warmed_at,
                last_daily_key = excluded.last_daily_key,
                pending = excluded.pending,
                failed_count = excluded.failed_count,
                idle_retries = excluded.idle_retries,
                next_retry_at = excluded.next_retry_at,
                window_absent = excluded.window_absent",
            params![
                state.account_id,
                state.window_name,
                state.last_resets_at,
                state.last_used,
                state.warmed_at,
                state.last_daily_key,
                i64::from(state.pending),
                state.failed_count,
                state.idle_retries,
                state.next_retry_at,
                i64::from(state.window_absent)
            ],
        )?;
        Ok(())
    }

    pub fn get_or_create_gateway_token(&self) -> AppResult<String> {
        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT value_json FROM app_settings WHERE key = 'gateway_bearer_token'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(raw) = existing {
            if let Ok(token) = serde_json::from_str::<String>(&raw) {
                if !token.trim().is_empty() {
                    return Ok(token);
                }
            }
        }
        let token = format!(
            "sy_gw_{}{}",
            Uuid::new_v4().simple(),
            Uuid::new_v4().simple()
        );
        let serialized = serde_json::to_string(&token)?;
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO app_settings (key, value_json, updated_at) VALUES ('gateway_bearer_token', ?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
            params![serialized, now],
        )?;
        Ok(token)
    }

    pub fn get_or_create_device_id(&self) -> AppResult<String> {
        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT value_json FROM app_settings WHERE key = 'device_id'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(raw) = existing {
            if let Ok(id) = serde_json::from_str::<String>(&raw) {
                if !id.trim().is_empty() {
                    return Ok(id);
                }
            }
        }
        let id = format!("swy-{}", &Uuid::new_v4().simple().to_string()[..12]);
        let now = Utc::now().to_rfc3339();
        let json = serde_json::to_string(&id)?;
        self.conn.execute(
            "INSERT INTO app_settings (key, value_json, updated_at) VALUES ('device_id', ?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
            params![json, now],
        )?;
        Ok(id)
    }

    pub fn list_paired_peers(&self) -> AppResult<Vec<PairedPeerSummary>> {
        let mut stmt = self.conn.prepare(
            "SELECT device_id, device_name, os, last_addr,
                    sync_providers, sync_secret_notes, sync_codex_oauth,
                    role, last_seen_at
             FROM paired_peers
             ORDER BY COALESCE(last_seen_at, '') DESC, device_name ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(PairedPeerSummary {
                device_id: row.get(0)?,
                device_name: row.get(1)?,
                os: row.get(2)?,
                last_addr: row.get(3)?,
                sync_providers: row.get::<_, i64>(4)? != 0,
                sync_secret_notes: row.get::<_, i64>(5)? != 0,
                sync_codex_oauth: row.get::<_, i64>(6)? != 0,
                role: row.get(7)?,
                last_seen_at: row.get(8)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn get_paired_peer(&self, device_id: &str) -> AppResult<PairedPeerSummary> {
        self.conn
            .query_row(
                "SELECT device_id, device_name, os, last_addr,
                        sync_providers, sync_secret_notes, sync_codex_oauth,
                        role, last_seen_at
                 FROM paired_peers WHERE device_id = ?1",
                params![device_id],
                |row| {
                    Ok(PairedPeerSummary {
                        device_id: row.get(0)?,
                        device_name: row.get(1)?,
                        os: row.get(2)?,
                        last_addr: row.get(3)?,
                        sync_providers: row.get::<_, i64>(4)? != 0,
                        sync_secret_notes: row.get::<_, i64>(5)? != 0,
                        sync_codex_oauth: row.get::<_, i64>(6)? != 0,
                        role: row.get(7)?,
                        last_seen_at: row.get(8)?,
                    })
                },
            )
            .optional()?
            .ok_or_else(|| AppError::NotFound(format!("配对设备 {device_id}")))
    }

    pub fn upsert_paired_peer(&self, peer: &PairedPeerSummary, key_ref: &str) -> AppResult<()> {
        self.conn.execute(
            "INSERT INTO paired_peers (
                device_id, device_name, os, public_key, last_addr,
                sync_providers, sync_secret_notes, sync_codex_oauth, role, last_seen_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(device_id) DO UPDATE SET
                device_name = excluded.device_name,
                os = excluded.os,
                public_key = excluded.public_key,
                last_addr = COALESCE(excluded.last_addr, paired_peers.last_addr),
                last_seen_at = excluded.last_seen_at",
            params![
                peer.device_id,
                peer.device_name,
                peer.os,
                key_ref,
                peer.last_addr,
                i64::from(peer.sync_providers),
                i64::from(peer.sync_secret_notes),
                i64::from(peer.sync_codex_oauth),
                peer.role,
                peer.last_seen_at
            ],
        )?;
        Ok(())
    }

    pub fn update_paired_peer_policy(
        &self,
        req: &UpdateLanPeerPolicyRequest,
    ) -> AppResult<PairedPeerSummary> {
        let mut peer = self.get_paired_peer(&req.device_id)?;
        if let Some(v) = req.sync_providers {
            peer.sync_providers = v;
        }
        if let Some(v) = req.sync_secret_notes {
            peer.sync_secret_notes = v;
        }
        if let Some(v) = req.sync_codex_oauth {
            peer.sync_codex_oauth = v;
        }
        if let Some(ref role) = req.role {
            let clean = role.trim();
            if clean == "leader" || clean == "follower" {
                peer.role = clean.to_owned();
            }
        }
        if let Some(ref addr) = req.last_addr {
            let trimmed = addr.trim();
            peer.last_addr = if trimmed.is_empty() {
                None
            } else {
                Some(crate::core::lan_sync::normalize_peer_addr(trimmed)?)
            };
        }

        self.conn.execute(
            "UPDATE paired_peers
             SET sync_providers = ?1,
                 sync_secret_notes = ?2,
                 sync_codex_oauth = ?3,
                 role = ?4,
                 last_addr = ?5
             WHERE device_id = ?6",
            params![
                i64::from(peer.sync_providers),
                i64::from(peer.sync_secret_notes),
                i64::from(peer.sync_codex_oauth),
                peer.role,
                peer.last_addr,
                peer.device_id
            ],
        )?;
        Ok(peer)
    }

    pub fn touch_paired_peer_seen(&self, device_id: &str) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "UPDATE paired_peers SET last_seen_at = ?1 WHERE device_id = ?2",
            params![now, device_id],
        )?;
        Ok(())
    }

    pub fn delete_paired_peer(&self, device_id: &str) -> AppResult<Option<String>> {
        let key_ref: Option<String> = self
            .conn
            .query_row(
                "SELECT public_key FROM paired_peers WHERE device_id = ?1",
                params![device_id],
                |row| row.get(0),
            )
            .optional()?;
        self.conn.execute(
            "DELETE FROM paired_peers WHERE device_id = ?1",
            params![device_id],
        )?;
        Ok(key_ref)
    }

    pub fn save_pelican_run(&self, run: &PelicanRunRecord) -> AppResult<()> {
        self.conn.execute(
            "INSERT INTO pelican_runs (
                id, target_type, target_id, target_label, requested_model, response_model,
                effort, prompt, status, html, raw_reply, error_message,
                ttft_ms, duration_ms, output_tokens, tokens_per_second, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
             ON CONFLICT(id) DO UPDATE SET
                response_model = excluded.response_model,
                status = excluded.status,
                html = excluded.html,
                raw_reply = excluded.raw_reply,
                error_message = excluded.error_message,
                ttft_ms = excluded.ttft_ms,
                duration_ms = excluded.duration_ms,
                output_tokens = excluded.output_tokens,
                tokens_per_second = excluded.tokens_per_second",
            params![
                run.id,
                run.target_type,
                run.target_id,
                run.target_label,
                run.requested_model,
                run.response_model,
                run.effort,
                run.prompt,
                run.status,
                run.html,
                run.raw_reply,
                run.error_message,
                run.ttft_ms.map(|v| v as i64),
                run.duration_ms as i64,
                run.output_tokens.map(|v| v as i64),
                run.tokens_per_second,
                run.created_at
            ],
        )?;
        Ok(())
    }

    pub fn update_pelican_run_if_exists(&self, run: &PelicanRunRecord) -> AppResult<()> {
        self.conn.execute(
            "UPDATE pelican_runs SET
                response_model = ?2,
                status = ?3,
                html = ?4,
                raw_reply = ?5,
                error_message = ?6,
                ttft_ms = ?7,
                duration_ms = ?8,
                output_tokens = ?9,
                tokens_per_second = ?10
             WHERE id = ?1",
            params![
                run.id,
                run.response_model,
                run.status,
                run.html,
                run.raw_reply,
                run.error_message,
                run.ttft_ms.map(|v| v as i64),
                run.duration_ms as i64,
                run.output_tokens.map(|v| v as i64),
                run.tokens_per_second,
            ],
        )?;
        Ok(())
    }

    pub fn list_pelican_runs(&self, limit: usize) -> AppResult<Vec<PelicanRunRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, target_type, target_id, target_label, requested_model, response_model,
                    effort, prompt, status, html, raw_reply, error_message,
                    ttft_ms, duration_ms, output_tokens, tokens_per_second, created_at
             FROM pelican_runs
             ORDER BY created_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| {
            Ok(PelicanRunRecord {
                id: row.get(0)?,
                target_type: row.get(1)?,
                target_id: row.get(2)?,
                target_label: row.get(3)?,
                requested_model: row.get(4)?,
                response_model: row.get(5)?,
                effort: row.get(6)?,
                prompt: row.get(7)?,
                status: row.get(8)?,
                html: row.get(9)?,
                raw_reply: row.get(10)?,
                error_message: row.get(11)?,
                ttft_ms: row.get::<_, Option<i64>>(12)?.map(|v| v.max(0) as u64),
                duration_ms: row.get::<_, i64>(13)?.max(0) as u64,
                output_tokens: row.get::<_, Option<i64>>(14)?.map(|v| v.max(0) as u64),
                tokens_per_second: row.get(15)?,
                created_at: row.get(16)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn delete_pelican_run(&self, id: &str) -> AppResult<()> {
        self.conn
            .execute("DELETE FROM pelican_runs WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn clear_pelican_runs(&self) -> AppResult<()> {
        self.conn.execute("DELETE FROM pelican_runs", [])?;
        Ok(())
    }

    pub fn upsert_codex_thread_migration(
        &self,
        thread_id: &str,
        original_provider: &str,
        current_provider: &str,
        rollout_path: &str,
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO codex_thread_migrations (
                thread_id, original_provider, current_provider, rollout_path, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(thread_id) DO UPDATE SET
                current_provider = excluded.current_provider,
                rollout_path = excluded.rollout_path,
                updated_at = excluded.updated_at",
            params![
                thread_id,
                original_provider,
                current_provider,
                rollout_path,
                now
            ],
        )?;
        Ok(())
    }

    pub fn mark_codex_thread_returned_official(&self, thread_id: &str) -> AppResult<()> {
        self.conn.execute(
            "DELETE FROM codex_thread_migrations WHERE thread_id = ?1",
            params![thread_id],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 两个平台同邮箱互不影响，退出保留备注，旧刷新不能复活授权，重新授权沿用原账号。
    #[test]
    fn logout_account_preserves_notes_and_rejects_stale_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("test.sqlite")).unwrap();
        let vault = crate::core::vault::LocalVault::open(dir.path(), false).unwrap();
        for platform in [PlatformKind::Codex, PlatformKind::AntigravityDesktop] {
            let (acc, key) = db.upsert_oauth_account(platform, "dev@example.com", None).unwrap();
            let (_, note) = db.get_account_note_meta(&acc.id).unwrap();
            db.update_account_note_summary(&acc.id, Some("保留"), &note, true, true, true).unwrap();
            vault.seal(&note, "notes", &"fixture").unwrap();
            vault.seal(&key, "oauth", &"fixture").unwrap();
            db.set_account_enabled(&acc.id, false).unwrap();
            assert!(db.logout_account(&acc.id, |_| Err(AppError::InvalidInput("失败".into()))).is_err());
            assert!(db.get_account_credential_meta(&acc.id).unwrap().1.is_some());
            db.logout_account(&acc.id, |r| vault.delete(r)).unwrap();
            assert!(vault.unseal::<String>(&key, "oauth").unwrap().is_none());
            assert!(vault.unseal::<String>(&note, "notes").unwrap().is_some());
            assert!(!db.bump_token_generation_if_current(&acc.id, acc.token_generation, None).unwrap());
            db.save_codex_quota_snapshots(&acc.id, None, &[], &[], "test").unwrap();
            let (out, reference) = db.get_account_credential_meta(&acc.id).unwrap();
            assert!(reference.is_none() && out.requires_reauth && !out.enabled);
            assert!(out.has_password && out.has_2fa && out.has_sensitive_note);
            assert_eq!(out.note.as_deref(), Some("保留"));
            let (again, _) = db.upsert_oauth_account(platform, "dev@example.com", None).unwrap();
            assert_eq!(again.id, acc.id);
            assert!(again.has_oauth_credential && !again.requires_reauth);
        }
        assert_eq!(db.list_accounts().unwrap().len(), 2);
    }

    #[test]
    fn db_should_prevent_duplicate_accounts_on_same_platform() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("switchyard.sqlite")).unwrap();

        let req = CreateAccountRequest {
            platform: PlatformKind::Codex,
            email: "Alice@Example.com".to_owned(),
            display_name: None,
            plan_type: Some("Plus".to_owned()),
            note: Some("main".to_owned()),
        };
        db.create_account(&req).unwrap();

        let dup = CreateAccountRequest {
            platform: PlatformKind::Codex,
            email: "alice@example.com".to_owned(),
            display_name: None,
            plan_type: None,
            note: None,
        };
        assert!(db.create_account(&dup).is_err());

        // Same email on Antigravity Desktop should be allowed independently.
        let agy = CreateAccountRequest {
            platform: PlatformKind::AntigravityDesktop,
            email: "alice@example.com".to_owned(),
            display_name: None,
            plan_type: Some("AI Pro".to_owned()),
            note: None,
        };
        db.create_account(&agy).unwrap();
        assert_eq!(db.list_accounts().unwrap().len(), 2);
    }

    #[test]
    fn model_preferences_should_isolate_same_slug_across_official_and_provider() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("switchyard.sqlite")).unwrap();

        db.create_model(&CreateModelRequest {
            source_type: "official".to_owned(),
            source_id: "codex_official".to_owned(),
            model_id: "gpt-6.3-astra".to_owned(),
            display_name: "GPT-6.3 Astra".to_owned(),
            context_window: Some(272_000),
        })
        .unwrap();

        let prv = db
            .create_provider(
                &CreateProviderRequest {
                    name: "Relay A".to_owned(),
                    protocol: "openai".to_owned(),
                    wire_api: "responses".to_owned(),
                    base_url: "https://relay.example.test/v1".to_owned(),
                    api_key: None,
                    models: None,
                    model_configs: None,
                },
                None,
            )
            .unwrap();

        let relay_model = db
            .create_model(&CreateModelRequest {
                source_type: "provider".to_owned(),
                source_id: prv.id,
                model_id: "gpt-6.3-astra".to_owned(),
                display_name: "GPT-6.3 Astra (Relay A)".to_owned(),
                context_window: Some(272_000),
            })
            .unwrap();

        db.update_model_preference(&UpdateModelPreferenceRequest {
            model_uid: relay_model.id.clone(),
            visible: Some(false),
            sort_order: None,
            favorite: None,
            group_name: None,
            is_default: None,
        })
        .unwrap();

        let models = db.list_models().unwrap();
        let official = models
            .iter()
            .find(|m| m.source_type == "official" && m.model_id == "gpt-6.3-astra")
            .unwrap();
        let relay = models.iter().find(|m| m.id == relay_model.id).unwrap();

        assert!(official.visible);
        assert!(!relay.visible);
    }

    #[test]
    fn gateway_token_should_persist_and_reuse_across_calls() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("gw.sqlite")).unwrap();
        let first = db.get_or_create_gateway_token().unwrap();
        let second = db.get_or_create_gateway_token().unwrap();
        assert!(first.starts_with("sy_gw_"));
        assert_eq!(first, second);
    }

    #[test]
    fn legacy_warmup_settings_should_migrate_cleanly_to_independent_scope_and_relay() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("settings.sqlite")).unwrap();
        let now = Utc::now().to_rfc3339();

        // Legacy with stagger threshold 70 -> relay enabled + scope active_only
        let legacy_stagger = serde_json::json!({
            "closeToTray": true,
            "hideAccountsMasked": false,
            "clipboardClearSeconds": 30,
            "useOsKeyringForMasterKey": false,
            "codexWarmupEnabled": true,
            "codexWarmupOnReset": false,
            "codexWarmupDailyTime": "06:30",
            "codexWarmupChainThreshold": 70,
            "codexWarmupSkipPaidCredits": true,
            "autoSwitchPolicy": "notify_only",
            "windowsAutoReopenCodex": false
        });
        db.conn
            .execute(
                "INSERT INTO app_settings (key, value_json, updated_at) VALUES ('global', ?1, ?2)",
                params![legacy_stagger.to_string(), now],
            )
            .unwrap();
        let migrated = db.get_settings().unwrap();
        assert!(migrated.codex_warmup_enabled);
        assert!(migrated.codex_warmup_relay_enabled);
        assert_eq!(migrated.codex_warmup_scope, "active_only");
        assert_eq!(migrated.codex_warmup_chain_threshold, 70);

        // Legacy with simultaneous warmup (threshold 0) -> relay disabled + scope all + default threshold 50
        let legacy_all = serde_json::json!({
            "closeToTray": true,
            "hideAccountsMasked": false,
            "clipboardClearSeconds": 30,
            "useOsKeyringForMasterKey": false,
            "codexWarmupEnabled": true,
            "codexWarmupOnReset": true,
            "codexWarmupDailyTime": "",
            "codexWarmupChainThreshold": 0,
            "codexWarmupSkipPaidCredits": true,
            "autoSwitchPolicy": "notify_only",
            "windowsAutoReopenCodex": false
        });
        db.conn
            .execute(
                "UPDATE app_settings SET value_json = ?1 WHERE key = 'global'",
                params![legacy_all.to_string()],
            )
            .unwrap();
        let migrated_all = db.get_settings().unwrap();
        assert!(migrated_all.codex_warmup_enabled);
        assert!(!migrated_all.codex_warmup_relay_enabled);
        assert_eq!(migrated_all.codex_warmup_scope, "all");
        assert_eq!(migrated_all.codex_warmup_chain_threshold, 50);
    }
}
