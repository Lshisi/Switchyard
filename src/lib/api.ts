import { invoke } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import type {
  AccountNotesPayload,
  AccountSummary,
  AccountWarmupStatus,
  AgyCliStatus,
  AntigravityAccountWarmupStatus,
  AppSettings,
  ApplyProviderResult,
  BootstrapPayload,
  CodexReloadResult,
  ConfigBackupRecord,
  ConnectivityTestResult,
  CreateAccountRequest,
  CreateInstanceRequest,
  CreateModelRequest,
  CreateProviderRequest,
  DiscoveredAgentMcp,
  DiscoveredAgentSkill,
  EnvironmentProbe,
  ImportCommitResult,
  ImportPreview,
  InstanceProfileSummary,
  LanSyncApplyReport,
  LanSyncStatus,
  LibraryMutationResult,
  LibraryOverview,
  McpHealthResult,
  McpServerDetail,
  ModelCatalogEntry,
  OperationLogEntry,
  PairedPeerSummary,
  PelicanRunRecord,
  PelicanRunRequest,
  PreparedOAuthFlow,
  ProviderSummary,
  SaveAccountNotesRequest,
  SaveMcpServerRequest,
  SaveProviderResult,
  SkillImportPreview,
  SwitchAccountResult,
  SyncProviderModelsResult,
  TotpCodeResult,
  UpdateCheckResult,
  UpdateInstallOutcome,
  UpdateLanPeerPolicyRequest,
  UpdateModelPreferenceRequest,
  UpdateProviderRequest,
  UsageSummaryPayload,
  WarmupRunOutcome,
} from "../types/domain";

export const api = {
  bootstrapApp: () => invoke<BootstrapPayload>("bootstrap_app"),
  probeEnvironment: () => invoke<EnvironmentProbe>("probe_environment"),

  listAccounts: () => invoke<AccountSummary[]>("list_accounts"),
  createAccount: (req: CreateAccountRequest) =>
    invoke<AccountSummary>("create_account", { req }),
  setAccountEnabled: (accountId: string, enabled: boolean) =>
    invoke<AccountSummary[]>("set_account_enabled", { accountId, enabled }),
  // 仅退出管理器中的授权，保留原账号用于重新登录。
  logoutAccount: (accountId: string) =>
    invoke<AccountSummary[]>("logout_account", { accountId }),
  deleteAccount: (accountId: string) =>
    invoke<void>("delete_account", { accountId }),
  discoverLocalCodexAccount: () =>
    invoke<AccountSummary[]>("discover_local_codex_account"),
  openUrlInIncognito: (url: string) =>
    invoke<string>("open_url_in_incognito", { url }),
  prepareCodexOAuthLogin: (expectedEmail?: string | null) =>
    invoke<PreparedOAuthFlow>("prepare_codex_oauth_login", {
      expectedEmail: expectedEmail ?? null,
    }),
  submitCodexOAuthCallback: (flowId: string, callbackUrl: string) =>
    invoke<void>("submit_codex_oauth_callback", { flowId, callbackUrl }),
  cancelCodexOAuthLogin: (flowId?: string | null) =>
    invoke<void>("cancel_codex_oauth_login", { flowId: flowId ?? null }),
  refreshCodexQuota: (accountId?: string) =>
    invoke<AccountSummary[]>("refresh_codex_quota", {
      accountId: accountId ?? null,
    }),
  switchCodexOfficialAccount: (accountId: string) =>
    invoke<SwitchAccountResult>("switch_codex_official_account", { accountId }),
  restartCodexDesktop: () => invoke<void>("restart_codex_desktop"),

  discoverLocalAntigravityAccount: () =>
    invoke<AccountSummary[]>("discover_local_antigravity_account"),
  // 本机统一登录和管理器隔离授权分别查询。
  antigravityLocalLoginEmail: () => invoke<string | null>("antigravity_local_login_email"),
  // 官方授权自动选择环境，手动回调只改变授权码提交方式。
  prepareAntigravityOAuthLogin: (expectedEmail?: string | null, manual = false) =>
    invoke<PreparedOAuthFlow>("prepare_antigravity_oauth_login", {
      manual,
      expectedEmail: expectedEmail ?? null,
    }),
  // 空值表示等待官方进程完成，手动提交时传入回调或授权码。
  submitAntigravityOAuthCallback: (flowId: string, callbackInput: string | null) =>
    invoke<AccountSummary[]>("submit_antigravity_oauth_callback", {
      flowId,
      callbackInput,
    }),
  cancelAntigravityOAuthLogin: (flowId?: string | null) =>
    invoke<void>("cancel_antigravity_oauth_login", { flowId: flowId ?? null }),
  refreshAntigravityQuota: (accountId: string) =>
    invoke<AccountSummary[]>("refresh_antigravity_quota", { accountId }),
  switchAntigravityAccount: (accountId: string, forceIfBusy = false) =>
    invoke<SwitchAccountResult>("switch_antigravity_account", {
      accountId,
      forceIfBusy,
    }),
  openAntigravityDesktop: () => invoke<void>("open_antigravity_desktop"),

  getAccountNotes: (accountId: string) =>
    invoke<AccountNotesPayload>("get_account_notes", { accountId }),
  saveAccountNotes: (req: SaveAccountNotesRequest) =>
    invoke<AccountSummary>("save_account_notes", { req }),
  computeTotp: (rawInput: string) =>
    invoke<TotpCodeResult>("compute_totp", { rawInput }),

  listProviders: () => invoke<ProviderSummary[]>("list_providers"),
  probeProviderModels: (
    baseUrl: string,
    apiKey?: string,
    providerId?: string,
  ) =>
    invoke<string[]>("probe_provider_models", {
      baseUrl,
      apiKey: apiKey ?? null,
      providerId: providerId ?? null,
    }),
  createProvider: (req: CreateProviderRequest) =>
    invoke<SaveProviderResult>("create_provider", { req }),
  updateProvider: (req: UpdateProviderRequest) =>
    invoke<SaveProviderResult>("update_provider", { req }),
  setProviderEnabled: (providerId: string, enabled: boolean) =>
    invoke<ProviderSummary[]>("set_provider_enabled", { providerId, enabled }),
  deleteProvider: (providerId: string) =>
    invoke<void>("delete_provider", { providerId }),
  applyCodexRelayMode: () =>
    invoke<ApplyProviderResult>("apply_codex_relay_mode"),
  applyCodexProvider: (providerId: string, modelId?: string) =>
    invoke<ApplyProviderResult>("apply_codex_provider", {
      providerId,
      modelId: modelId ?? null,
    }),
  syncOfficialCodexModels: () =>
    invoke<SyncProviderModelsResult>("sync_official_codex_models"),
  syncProviderModels: (providerId: string) =>
    invoke<SyncProviderModelsResult>("sync_provider_models", { providerId }),
  probeProviderConnectivity: (
    name: string,
    baseUrl: string,
    apiKey?: string,
    providerId?: string,
  ) =>
    invoke<ConnectivityTestResult>("probe_provider_connectivity", {
      name,
      baseUrl,
      apiKey: apiKey ?? null,
      providerId: providerId ?? null,
    }),
  testCodexProvider: (providerId: string) =>
    invoke<ConnectivityTestResult>("test_codex_provider", { providerId }),
  testCodexOfficialAccount: (accountId: string) =>
    invoke<ConnectivityTestResult>("test_codex_official_account", { accountId }),

  listInstances: () => invoke<InstanceProfileSummary[]>("list_instances"),
  createCodexInstance: (req: CreateInstanceRequest) =>
    invoke<InstanceProfileSummary[]>("create_codex_instance", { req }),
  launchCodexInstance: (instanceId: string) =>
    invoke<InstanceProfileSummary[]>("launch_codex_instance", { instanceId }),
  syncCodexInstanceWorkspace: (instanceId: string) =>
    invoke<InstanceProfileSummary[]>("sync_codex_instance_workspace", {
      instanceId,
    }),
  stopCodexInstance: (instanceId: string) =>
    invoke<InstanceProfileSummary[]>("stop_codex_instance", { instanceId }),
  deleteCodexInstance: (instanceId: string) =>
    invoke<InstanceProfileSummary[]>("delete_codex_instance", { instanceId }),

  listModels: () => invoke<ModelCatalogEntry[]>("list_models"),
  createModel: (req: CreateModelRequest) =>
    invoke<ModelCatalogEntry>("create_model", { req }),
  updateModelPreference: (req: UpdateModelPreferenceRequest) =>
    invoke<ModelCatalogEntry[]>("update_model_preference", { req }),
  reorderModels: (orderedUids: string[]) =>
    invoke<ModelCatalogEntry[]>("reorder_models", { orderedUids }),
  syncCodexModelCatalog: () =>
    invoke<CodexReloadResult>("sync_codex_model_catalog"),

  snapshotCodexConfig: (reason: string) =>
    invoke<ConfigBackupRecord>("snapshot_codex_config", { reason }),
  listBackups: () => invoke<ConfigBackupRecord[]>("list_backups"),
  restoreBackup: (backupId: string) =>
    invoke<ConfigBackupRecord[]>("restore_backup", { backupId }),

  getSettings: () => invoke<AppSettings>("get_settings"),
  saveSettings: (settings: AppSettings) =>
    invoke<AppSettings>("save_settings", { settings }),
  listOperationLogs: () => invoke<OperationLogEntry[]>("list_operation_logs"),

  evaluateCodexWarmupStatus: () =>
    invoke<AccountWarmupStatus[]>("evaluate_codex_warmup_status"),
  runCodexWarmupNow: (accountId?: string) =>
    invoke<WarmupRunOutcome[]>("run_codex_warmup_now", {
      accountId: accountId ?? null,
    }),
  evaluateAntigravityWarmupStatus: () =>
    invoke<AntigravityAccountWarmupStatus[]>(
      "evaluate_antigravity_warmup_status",
    ),
  runAntigravityWarmupNow: (accountId?: string) =>
    invoke<WarmupRunOutcome[]>("run_antigravity_warmup_now", {
      accountId: accountId ?? null,
    }),
  suggestImportDir: (source: "magpie" | "cockpit_tools") =>
    invoke<string>("suggest_import_dir", { source }),
  previewExternalImport: (source: "magpie" | "cockpit_tools", sourceDir: string) =>
    invoke<ImportPreview>("preview_external_import", { source, sourceDir }),
  commitExternalImport: (
    source: "magpie" | "cockpit_tools",
    sourceDir: string,
    selectedKeys?: string[] | null,
  ) =>
    invoke<ImportCommitResult>("commit_external_import", {
      source,
      sourceDir,
      selectedKeys: selectedKeys ?? null,
    }),

  getLanSyncStatus: () => invoke<LanSyncStatus>("get_lan_sync_status"),
  toggleLanSyncServer: (enable: boolean, port?: number) =>
    invoke<LanSyncStatus>("toggle_lan_sync_server", {
      enable,
      port: port ?? null,
    }),
  generateLanPairingCode: () =>
    invoke<LanSyncStatus>("generate_lan_pairing_code"),
  pairLanPeer: (peerAddr: string, code: string) =>
    invoke<PairedPeerSummary[]>("pair_lan_peer", { peerAddr, code }),
  syncWithLanPeer: (deviceId: string) =>
    invoke<LanSyncApplyReport>("sync_with_lan_peer", { deviceId }),
  updateLanPeerPolicy: (req: UpdateLanPeerPolicyRequest) =>
    invoke<PairedPeerSummary[]>("update_lan_peer_policy", { req }),
  removeLanPeer: (deviceId: string) =>
    invoke<PairedPeerSummary[]>("remove_lan_peer", { deviceId }),

  runPelicanBenchmark: (req: PelicanRunRequest) =>
    invoke<PelicanRunRecord>("run_pelican_benchmark", { req }),
  listPelicanRuns: () => invoke<PelicanRunRecord[]>("list_pelican_runs"),
  deletePelicanRun: (id: string) =>
    invoke<PelicanRunRecord[]>("delete_pelican_run", { id }),
  clearPelicanRuns: () => invoke<void>("clear_pelican_runs"),

  openMainWindow: () => invoke<void>("open_main_window"),
  hideTrayPopover: () => invoke<void>("hide_tray_popover"),
  resizeTrayPopover: (height: number) =>
    invoke<void>("resize_tray_popover", { height }),
  refreshTrayQuotasNow: () => invoke<void>("refresh_tray_quotas_now"),
  getUsageSummary: (
    range: "today" | "7d" | "30d" | "all" = "7d",
    platform: "all" | "codex" | "antigravity" = "all",
  ) => invoke<UsageSummaryPayload>("get_usage_summary", { range, platform }),
  getAppVersion: () => invoke<string>("get_app_version"),
  checkForUpdates: () => invoke<UpdateCheckResult>("check_for_updates"),
  downloadAndInstallUpdate: (
    assetUrl: string,
    assetName: string,
    checksumUrl?: string | null,
  ) =>
    invoke<UpdateInstallOutcome>("download_and_install_update", {
      assetUrl,
      assetName,
      checksumUrl: checksumUrl ?? null,
    }),
  getAgyCliStatus: (force = false) =>
    invoke<AgyCliStatus>("get_agy_cli_status", { force }),
  startAgyCliInstall: () => invoke<AgyCliStatus>("start_agy_cli_install"),
  cancelAgyCliInstall: () => invoke<AgyCliStatus>("cancel_agy_cli_install"),

  getLibraryOverview: () => invoke<LibraryOverview>("get_library_overview"),
  getMcpServerDetail: (serverId: string) =>
    invoke<McpServerDetail>("get_mcp_server_detail", { serverId }),
  parseMcpJson: (raw: string) =>
    invoke<SaveMcpServerRequest[]>("parse_mcp_json", { raw }),
  saveMcpServer: (req: SaveMcpServerRequest) =>
    invoke<LibraryMutationResult>("save_mcp_server", { req }),
  toggleMcpServerEnabled: (serverId: string, enabled: boolean) =>
    invoke<LibraryMutationResult>("toggle_mcp_server_enabled", {
      serverId,
      enabled,
    }),
  setMcpServerAgents: (serverId: string, agents: string[]) =>
    invoke<LibraryMutationResult>("set_mcp_server_agents", {
      serverId,
      agents,
    }),
  deleteMcpServer: (serverId: string) =>
    invoke<LibraryMutationResult>("delete_mcp_server", { serverId }),
  scanAgentMcpServers: () =>
    invoke<DiscoveredAgentMcp[]>("scan_agent_mcp_servers"),
  adoptAgentMcpServers: (names: string[]) =>
    invoke<LibraryMutationResult>("adopt_agent_mcp_servers", { names }),
  checkMcpServerHealth: (serverId: string) =>
    invoke<McpHealthResult>("check_mcp_server_health", { serverId }),
  checkAllMcpServersHealth: (onlyEnabled = true, force = true) =>
    invoke<McpHealthResult[]>("check_all_mcp_servers_health", {
      onlyEnabled,
      force,
    }),

  scanAgentSkills: () => invoke<DiscoveredAgentSkill[]>("scan_agent_skills"),
  adoptAgentSkills: (names: string[]) =>
    invoke<LibraryMutationResult>("adopt_agent_skills", { names }),
  previewLocalSkillSource: (dirPath: string) =>
    invoke<SkillImportPreview>("preview_local_skill_source", { dirPath }),
  importSkillsFromLocal: (
    dirPath: string,
    selectedRelPaths: string[],
    agents: string[],
  ) =>
    invoke<LibraryMutationResult>("import_skills_from_local", {
      dirPath,
      selectedRelPaths,
      agents,
    }),
  previewGithubSkillSource: (url: string) =>
    invoke<SkillImportPreview>("preview_github_skill_source", { url }),
  importSkillsFromGithub: (
    url: string,
    selectedRelPaths: string[],
    agents: string[],
  ) =>
    invoke<LibraryMutationResult>("import_skills_from_github", {
      url,
      selectedRelPaths,
      agents,
    }),
  toggleSkillEnabled: (skillId: string, enabled: boolean) =>
    invoke<LibraryMutationResult>("toggle_skill_enabled", { skillId, enabled }),
  setSkillAgents: (skillId: string, agents: string[]) =>
    invoke<LibraryMutationResult>("set_skill_agents", { skillId, agents }),
  updateSkillNote: (skillId: string, note: string | null) =>
    invoke<LibraryOverview>("update_skill_note", { skillId, note }),
  deleteSkill: (skillId: string) =>
    invoke<LibraryMutationResult>("delete_skill", { skillId }),

  addLibraryProject: (rootPath: string, name?: string | null) =>
    invoke<LibraryOverview>("add_library_project", {
      rootPath,
      name: name ?? null,
    }),
  removeLibraryProject: (projectId: string) =>
    invoke<LibraryMutationResult>("remove_library_project", { projectId }),
  setProjectMcpBinding: (
    projectId: string,
    serverId: string,
    agents: string[],
  ) =>
    invoke<LibraryMutationResult>("set_project_mcp_binding", {
      projectId,
      serverId,
      agents,
    }),
  setProjectSkillBinding: (
    projectId: string,
    skillId: string,
    agents: string[],
  ) =>
    invoke<LibraryMutationResult>("set_project_skill_binding", {
      projectId,
      skillId,
      agents,
    }),
  syncLibraryAll: () => invoke<LibraryMutationResult>("sync_library_all"),
  openPathInFileManager: (path?: string | null) =>
    invoke<void>("open_path_in_file_manager", { path: path ?? null }),
  pickDirectory: (title?: string | null) =>
    invoke<string | null>("pick_directory", { title: title ?? null }),

  openExternalUrl: async (url: string) => {
    await openUrl(url);
  },
};

export { maskEmail, maskUrl } from "./format";
