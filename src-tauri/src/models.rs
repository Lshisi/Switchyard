use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlatformKind {
    Codex,
    AntigravityDesktop,
}

impl PlatformKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::AntigravityDesktop => "antigravity_desktop",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "codex" => Some(Self::Codex),
            "antigravity_desktop" => Some(Self::AntigravityDesktop),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaGroupSummary {
    pub group_name: String,
    pub remaining_percent: i32,
    pub reset_at: Option<String>,
    pub collected_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexQuotaSummary {
    pub hourly_remaining_percent: Option<i32>,
    pub hourly_reset_at: Option<String>,
    pub weekly_remaining_percent: Option<i32>,
    pub weekly_reset_at: Option<String>,
    pub collected_at: Option<String>,
}

/// Non-sensitive account metadata stored in SQLite index.
/// Secrets (OAuth tokens, password, 2FA, phone, mail URL, aux email) stay strictly in the encrypted vault.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountSummary {
    pub id: String,
    pub platform: PlatformKind,
    pub canonical_identity: String,
    pub display_name: String,
    pub email: String,
    pub note: Option<String>,
    pub has_password: bool,
    pub has_2fa: bool,
    pub has_sensitive_note: bool,
    pub has_oauth_credential: bool,
    pub is_active: bool,
    pub plan_type: Option<String>,
    pub token_generation: i64,
    pub requires_reauth: bool,
    pub reauth_reason: Option<String>,
    pub enabled: bool,
    pub last_checked_at: Option<String>,
    pub created_at: String,
    pub quota: Option<CodexQuotaSummary>,
    pub quota_groups: Vec<QuotaGroupSummary>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateAccountRequest {
    pub platform: PlatformKind,
    pub email: String,
    pub display_name: Option<String>,
    pub plan_type: Option<String>,
    pub note: Option<String>,
}

/// Encrypted per-account sensitive details stored exclusively inside LocalVault (AES-256-GCM).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountSecretNote {
    pub account_password: Option<String>,
    pub two_factor_secret: Option<String>,
    pub mail_url: Option<String>,
    pub phone_number: Option<String>,
    pub aux_email: Option<String>,
    pub updated_at: Option<String>,
}

impl AccountSecretNote {
    pub fn normalized(mut self) -> Self {
        fn clean(opt: Option<String>) -> Option<String> {
            opt.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
        }
        self.account_password = clean(self.account_password);
        self.two_factor_secret = clean(self.two_factor_secret);
        self.mail_url = clean(self.mail_url);
        self.phone_number = clean(self.phone_number);
        self.aux_email = clean(self.aux_email);
        self
    }

    pub fn has_password(&self) -> bool {
        self.account_password.is_some()
    }

    pub fn has_2fa(&self) -> bool {
        self.two_factor_secret.is_some()
    }

    pub fn has_any_sensitive(&self) -> bool {
        self.account_password.is_some()
            || self.two_factor_secret.is_some()
            || self.mail_url.is_some()
            || self.phone_number.is_some()
            || self.aux_email.is_some()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountNotesPayload {
    pub account_id: String,
    pub note: Option<String>,
    pub secret_note: AccountSecretNote,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveAccountNotesRequest {
    pub account_id: String,
    pub note: Option<String>,
    pub secret_note: AccountSecretNote,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TotpCodeResult {
    pub code: String,
    pub remaining_seconds: u64,
    pub period: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSummary {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub wire_api: String,
    pub base_url: String,
    pub has_api_key: bool,
    pub is_active: bool,
    pub enabled: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModelInput {
    pub model_id: String,
    #[serde(default)]
    pub context_window: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateProviderRequest {
    pub name: String,
    pub protocol: String,
    pub wire_api: String,
    pub base_url: String,
    pub api_key: Option<String>,
    #[serde(default)]
    pub models: Option<Vec<String>>,
    #[serde(default)]
    pub model_configs: Option<Vec<ProviderModelInput>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProviderRequest {
    pub id: String,
    pub name: String,
    pub wire_api: String,
    pub base_url: String,
    pub api_key: Option<String>,
    #[serde(default)]
    pub models: Option<Vec<String>>,
    #[serde(default)]
    pub model_configs: Option<Vec<ProviderModelInput>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveProviderResult {
    pub provider: ProviderSummary,
    pub providers: Vec<ProviderSummary>,
    pub models: Vec<ModelCatalogEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCatalogEntry {
    pub id: String,
    pub source_type: String,
    pub source_id: String,
    pub source_name: String,
    pub model_id: String,
    pub display_name: String,
    pub context_window: Option<i64>,
    pub available: bool,
    pub visible: bool,
    pub sort_order: i64,
    pub favorite: bool,
    pub group_name: Option<String>,
    pub is_default: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateModelRequest {
    pub source_type: String,
    pub source_id: String,
    pub model_id: String,
    pub display_name: String,
    pub context_window: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateModelPreferenceRequest {
    pub model_uid: String,
    pub visible: Option<bool>,
    pub sort_order: Option<i64>,
    pub favorite: Option<bool>,
    pub group_name: Option<String>,
    pub is_default: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigBackupRecord {
    pub id: String,
    pub platform: String,
    pub instance_id: String,
    pub target_path: String,
    pub backup_path: String,
    pub before_sha256: String,
    pub reason: String,
    pub restored_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationLogEntry {
    pub id: String,
    pub category: String,
    pub target_summary: String,
    pub trigger_reason: String,
    pub result: String,
    pub error_message: Option<String>,
    pub created_at: String,
}

fn default_true() -> bool {
    true
}

fn default_warmup_scope() -> String {
    "active_only".to_owned()
}

fn default_antigravity_warmup_mode() -> String {
    "on_reset".to_owned()
}

fn default_antigravity_warmup_daily_time() -> String {
    "08:30".to_owned()
}

fn default_antigravity_warmup_target_group() -> String {
    "gemini".to_owned()
}

fn default_chain_threshold() -> u32 {
    50
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub close_to_tray: bool,
    pub hide_accounts_masked: bool,
    pub clipboard_clear_seconds: u32,
    pub use_os_keyring_for_master_key: bool,
    pub codex_warmup_enabled: bool,
    pub codex_warmup_on_reset: bool,
    pub codex_warmup_daily_time: String,
    #[serde(default = "default_warmup_scope")]
    pub codex_warmup_scope: String,
    #[serde(default)]
    pub codex_warmup_relay_enabled: bool,
    pub codex_warmup_chain_threshold: u32,
    pub codex_warmup_skip_paid_credits: bool,
    #[serde(default)]
    pub antigravity_warmup_enabled: bool,
    #[serde(default = "default_antigravity_warmup_mode")]
    pub antigravity_warmup_mode: String,
    #[serde(default = "default_antigravity_warmup_daily_time")]
    pub antigravity_warmup_daily_time: String,
    #[serde(default = "default_warmup_scope")]
    pub antigravity_warmup_scope: String,
    #[serde(default = "default_antigravity_warmup_target_group")]
    pub antigravity_warmup_target_group: String,
    #[serde(default)]
    pub antigravity_warmup_relay_enabled: bool,
    #[serde(default = "default_chain_threshold")]
    pub antigravity_warmup_chain_threshold: u32,
    pub auto_switch_policy: String,
    pub windows_auto_reopen_codex: bool,
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            hide_accounts_masked: false,
            clipboard_clear_seconds: 30,
            use_os_keyring_for_master_key: false,
            codex_warmup_enabled: false,
            codex_warmup_on_reset: true,
            codex_warmup_daily_time: "08:30".to_owned(),
            codex_warmup_scope: default_warmup_scope(),
            codex_warmup_relay_enabled: false,
            codex_warmup_chain_threshold: 50,
            codex_warmup_skip_paid_credits: true,
            antigravity_warmup_enabled: false,
            antigravity_warmup_mode: default_antigravity_warmup_mode(),
            antigravity_warmup_daily_time: default_antigravity_warmup_daily_time(),
            antigravity_warmup_scope: default_warmup_scope(),
            antigravity_warmup_target_group: default_antigravity_warmup_target_group(),
            antigravity_warmup_relay_enabled: false,
            antigravity_warmup_chain_threshold: default_chain_threshold(),
            auto_switch_policy: "notify_only".to_owned(),
            windows_auto_reopen_codex: false,
            auto_check_updates: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultStatus {
    pub unlocked: bool,
    pub key_backend: String,
    pub vault_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentProbe {
    pub os: String,
    pub arch: String,
    pub codex_home_dir: String,
    pub codex_home_exists: bool,
    pub codex_config_exists: bool,
    pub codex_auth_file_exists: bool,
    pub codex_app_installed: bool,
    pub codex_cli_version: Option<String>,
    pub antigravity_app_installed: bool,
    pub antigravity_data_dir: String,
    pub antigravity_data_exists: bool,
    pub agy_cli_installed: bool,
    pub agy_cli_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexReloadResult {
    pub status: String,
    pub needs_manual_restart: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwitchAccountResult {
    pub accounts: Vec<AccountSummary>,
    pub reload: CodexReloadResult,
    pub backups: Vec<ConfigBackupRecord>,
    #[serde(default)]
    pub migrated_threads: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectivityTestResult {
    pub ok: bool,
    pub source_label: String,
    pub endpoint: String,
    pub http_status: Option<u16>,
    pub latency_ms: u64,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyProviderResult {
    pub accounts: Vec<AccountSummary>,
    pub providers: Vec<ProviderSummary>,
    pub codex_active_provider: Option<String>,
    pub reload: CodexReloadResult,
    pub backups: Vec<ConfigBackupRecord>,
    #[serde(default)]
    pub migrated_threads: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncProviderModelsResult {
    pub added_count: usize,
    pub total_fetched: usize,
    pub models: Vec<ModelCatalogEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceProfileSummary {
    pub id: String,
    pub platform: String,
    pub name: String,
    pub bind_mode: String,
    pub bind_target_id: Option<String>,
    pub bind_target_label: String,
    pub config_dir: String,
    pub user_data_dir: Option<String>,
    pub shared_assets: Vec<String>,
    pub cli_command: String,
    pub running: bool,
    pub pid: Option<u32>,
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateInstanceRequest {
    pub name: String,
    pub bind_mode: String,
    pub bind_target_id: String,
    pub shared_assets: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedPeerSummary {
    pub device_id: String,
    pub device_name: String,
    pub os: String,
    pub last_addr: Option<String>,
    pub sync_providers: bool,
    pub sync_secret_notes: bool,
    pub sync_codex_oauth: bool,
    pub role: String,
    pub last_seen_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateLanPeerPolicyRequest {
    pub device_id: String,
    pub sync_providers: Option<bool>,
    pub sync_secret_notes: Option<bool>,
    pub sync_codex_oauth: Option<bool>,
    pub role: Option<String>,
    pub last_addr: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapPayload {
    pub probe: EnvironmentProbe,
    pub vault: VaultStatus,
    pub settings: AppSettings,
    pub codex_active_mode: String,
    pub codex_active_provider: Option<String>,
    pub accounts: Vec<AccountSummary>,
    pub providers: Vec<ProviderSummary>,
    pub models: Vec<ModelCatalogEntry>,
    pub instances: Vec<InstanceProfileSummary>,
    pub paired_peers: Vec<PairedPeerSummary>,
    pub lan_sync: crate::core::lan_sync::LanSyncStatus,
    pub backups: Vec<ConfigBackupRecord>,
    pub logs: Vec<OperationLogEntry>,
}
