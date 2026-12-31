//! Domain-organized Tauri IPC command controllers and shared runtime state.

pub mod accounts;
pub mod antigravity_cli;
pub mod instances;
pub mod lan_sync;
pub mod library;
pub mod models;
pub mod oauth;
pub mod pelican;
pub mod providers;
pub mod quota_scheduler;
pub mod state;
pub mod system;
pub mod tray;
pub mod updater;
pub mod usage;
pub mod warmup;

pub use quota_scheduler::{
    account_needs_auto_refresh, auto_refresh_stale_quotas, refresh_all_quotas_for_tray,
    AutoRefreshScope, AUTO_REFRESH_INTERACTIVE_STALE_SECS,
};
pub use state::{refresh_gateway_routes, AppState, CoreState};
pub use warmup::{AccountWarmupStatus, AntigravityAccountWarmupStatus};

pub(crate) use quota_scheduler::refresh_single_antigravity_quota_inner;
pub(crate) use state::{
    decorate_accounts_with_agy, ensure_fresh_codex_credential, lock_state,
    refresh_single_codex_quota,
};
pub(crate) use warmup::{execute_antigravity_account_warmup, observe_antigravity_weekly_boundaries};
