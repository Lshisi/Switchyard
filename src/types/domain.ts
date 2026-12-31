export type PlatformKind = "codex" | "antigravity_desktop";

export interface QuotaGroupSummary {
  groupName: string;
  remainingPercent: number;
  resetAt: string | null;
  collectedAt: string;
}

export interface CodexQuotaSummary {
  hourlyRemainingPercent: number | null;
  hourlyResetAt: string | null;
  weeklyRemainingPercent: number | null;
  weeklyResetAt: string | null;
  collectedAt: string | null;
}

export interface AccountSummary {
  id: string;
  platform: PlatformKind;
  canonicalIdentity: string;
  displayName: string;
  email: string;
  note: string | null;
  hasPassword: boolean;
  has2fa: boolean;
  hasSensitiveNote: boolean;
  hasOauthCredential: boolean;
  isActive: boolean;
  planType: string | null;
  tokenGeneration: number;
  requiresReauth: boolean;
  reauthReason: string | null;
  enabled: boolean;
  lastCheckedAt: string | null;
  createdAt: string;
  quota: CodexQuotaSummary | null;
  quotaGroups: QuotaGroupSummary[];
}

export interface CreateAccountRequest {
  platform: PlatformKind;
  email: string;
  displayName?: string;
  planType?: string;
  note?: string;
}

export interface AccountSecretNote {
  accountPassword: string | null;
  twoFactorSecret: string | null;
  mailUrl: string | null;
  phoneNumber: string | null;
  auxEmail: string | null;
  updatedAt: string | null;
}

export interface AccountNotesPayload {
  accountId: string;
  note: string | null;
  secretNote: AccountSecretNote;
}

export interface SaveAccountNotesRequest {
  accountId: string;
  note: string | null;
  secretNote: AccountSecretNote;
}

export interface TotpCodeResult {
  code: string;
  remainingSeconds: number;
  period: number;
}

export interface ProviderSummary {
  id: string;
  name: string;
  protocol: string;
  wireApi: string;
  baseUrl: string;
  hasApiKey: boolean;
  isActive: boolean;
  enabled: boolean;
  createdAt: string;
}

export interface ProviderModelInput {
  modelId: string;
  contextWindow?: number | null;
}

export interface CreateProviderRequest {
  name: string;
  protocol: string;
  wireApi: string;
  baseUrl: string;
  apiKey?: string;
  models?: string[];
  modelConfigs?: ProviderModelInput[];
}

export interface UpdateProviderRequest {
  id: string;
  name: string;
  wireApi: string;
  baseUrl: string;
  apiKey?: string;
  models?: string[];
  modelConfigs?: ProviderModelInput[];
}

export interface SaveProviderResult {
  provider: ProviderSummary;
  providers: ProviderSummary[];
  models: ModelCatalogEntry[];
}

export interface ModelCatalogEntry {
  id: string;
  sourceType: string;
  sourceId: string;
  sourceName: string;
  modelId: string;
  displayName: string;
  contextWindow: number | null;
  available: boolean;
  visible: boolean;
  sortOrder: number;
  favorite: boolean;
  groupName: string | null;
  isDefault: boolean;
}

export interface CreateModelRequest {
  sourceType: string;
  sourceId: string;
  modelId: string;
  displayName: string;
  contextWindow?: number;
}

export interface UpdateModelPreferenceRequest {
  modelUid: string;
  visible?: boolean;
  sortOrder?: number;
  favorite?: boolean;
  groupName?: string;
  isDefault?: boolean;
}

export interface ConfigBackupRecord {
  id: string;
  platform: string;
  instanceId: string;
  targetPath: string;
  backupPath: string;
  beforeSha256: string;
  reason: string;
  restoredAt: string | null;
  createdAt: string;
}

export interface OperationLogEntry {
  id: string;
  category: string;
  targetSummary: string;
  triggerReason: string;
  result: string;
  errorMessage: string | null;
  createdAt: string;
}

export interface AppSettings {
  closeToTray: boolean;
  hideAccountsMasked: boolean;
  clipboardClearSeconds: number;
  useOsKeyringForMasterKey: boolean;
  codexWarmupEnabled: boolean;
  codexWarmupOnReset: boolean;
  codexWarmupDailyTime: string;
  codexWarmupScope: "active_only" | "all" | string;
  codexWarmupRelayEnabled: boolean;
  codexWarmupChainThreshold: number;
  codexWarmupSkipPaidCredits: boolean;
  antigravityWarmupEnabled: boolean;
  antigravityWarmupMode: "on_reset" | "weekly_reset" | "daily" | string;
  antigravityWarmupDailyTime: string;
  antigravityWarmupScope: "active_only" | "all" | string;
  antigravityWarmupTargetGroup: "gemini" | "claude" | "both" | string;
  antigravityWarmupRelayEnabled: boolean;
  antigravityWarmupChainThreshold: number;
  autoSwitchPolicy: "notify_only" | "reload_appserver" | "next_session" | string;
  windowsAutoReopenCodex: boolean;
  autoCheckUpdates: boolean;
}

export interface VaultStatus {
  unlocked: boolean;
  keyBackend: string;
  vaultDir: string;
}

export interface EnvironmentProbe {
  os: string;
  arch: string;
  codexHomeDir: string;
  codexHomeExists: boolean;
  codexConfigExists: boolean;
  codexAuthFileExists: boolean;
  codexAppInstalled: boolean;
  codexCliVersion: string | null;
  antigravityAppInstalled: boolean;
  antigravityDataDir: string;
  antigravityDataExists: boolean;
  agyCliInstalled: boolean;
  agyCliPath: string | null;
}

export interface AgyCliStatus {
  supported: boolean;
  installed: boolean;
  path: string | null;
  version: string | null;
  defaultInstallPath: string | null;
  installCommand: string;
  guideUrl: string;
  phase:
    | "idle"
    | "checking"
    | "downloading"
    | "verifying"
    | "installing"
    | "installed"
    | "cancelled"
    | "failed"
    | string;
  targetVersion: string | null;
  receivedBytes: number;
  totalBytes: number | null;
  percent: number | null;
  error: string | null;
}

export interface CodexReloadResult {
  status: string;
  needsManualRestart: boolean;
  message: string;
}

export interface SwitchAccountResult {
  accounts: AccountSummary[];
  reload: CodexReloadResult;
  backups: ConfigBackupRecord[];
  migratedThreads?: number;
}

export interface ConnectivityTestResult {
  ok: boolean;
  sourceLabel: string;
  endpoint: string;
  httpStatus: number | null;
  latencyMs: number;
  message: string;
}

export interface ApplyProviderResult {
  accounts: AccountSummary[];
  providers: ProviderSummary[];
  codexActiveProvider: string | null;
  reload: CodexReloadResult;
  backups: ConfigBackupRecord[];
  migratedThreads?: number;
}

export interface SyncProviderModelsResult {
  addedCount: number;
  totalFetched: number;
  models: ModelCatalogEntry[];
}

export interface InstanceProfileSummary {
  id: string;
  platform: string;
  name: string;
  bindMode: "official_account" | "provider" | string;
  bindTargetId: string | null;
  bindTargetLabel: string;
  configDir: string;
  userDataDir: string | null;
  sharedAssets: string[];
  cliCommand: string;
  running: boolean;
  pid: number | null;
  createdAt: string;
}

export interface CreateInstanceRequest {
  name: string;
  bindMode: "official_account" | "provider";
  bindTargetId: string;
  sharedAssets: string[];
}

export interface WarmupDecision {
  shouldWarmup: boolean;
  reason: string;
  dailyKey: string | null;
  windows: string[];
}

export interface AccountWarmupStatus {
  accountId: string;
  email: string;
  isActive: boolean;
  hourlyRemainingPercent: number | null;
  decision: WarmupDecision;
  lastWarmedAt: string | null;
}

export interface AntigravityAccountWarmupStatus {
  accountId: string;
  email: string;
  isActive: boolean;
  geminiH5RemainingPercent: number | null;
  geminiWeeklyRemainingPercent: number | null;
  claudeH5RemainingPercent: number | null;
  claudeWeeklyRemainingPercent: number | null;
  decision: WarmupDecision;
  lastWarmedAt: string | null;
}

export interface WarmupRunOutcome {
  accountId: string;
  email: string;
  triggered: boolean;
  reason: string;
  error: string | null;
  executedAt: string;
}

export interface ImportPreviewItem {
  itemKey: string;
  kind: string;
  platform: string;
  name: string;
  action: "add" | "update" | "skip" | "unreadable" | string;
  detail: string;
  hasSensitive: boolean;
}

export interface ImportPreview {
  source: string;
  sourceDir: string;
  items: ImportPreviewItem[];
  addCount: number;
  updateCount: number;
  skipCount: number;
  unreadableCount: number;
}

export interface ImportCommitResult {
  importedAccounts: number;
  importedProviders: number;
  importedModels: number;
  importedMcpServers?: number;
  importedSkills?: number;
  skipped: number;
  unreadable: number;
}

export interface LanAddressCandidate {
  address: string;
  interfaceName: string;
  isVirtual: boolean;
}

export interface LanSyncStatus {
  running: boolean;
  deviceId: string;
  deviceName: string;
  localAddress: string;
  candidateAddresses: LanAddressCandidate[];
  port: number;
  activePairingCode: string | null;
  pairingExpiresAt: string | null;
}

export interface PairedPeerSummary {
  deviceId: string;
  deviceName: string;
  os: string;
  lastAddr: string | null;
  syncProviders: boolean;
  syncSecretNotes: boolean;
  syncCodexOauth: boolean;
  role: "leader" | "follower" | string;
  lastSeenAt: string | null;
}

export interface LanSyncApplyReport {
  peerName: string;
  importedProviders: number;
  importedAccounts: number;
  updatedNotes: number;
  updatedCodexOauth: number;
  peerActiveCodex: string | null;
}

export interface UpdateLanPeerPolicyRequest {
  deviceId: string;
  syncProviders?: boolean;
  syncSecretNotes?: boolean;
  syncCodexOauth?: boolean;
  role?: string;
  lastAddr?: string;
}

export interface PelicanRunRequest {
  targetType: "official_account" | "provider";
  targetId: string;
  model: string;
  effort: "low" | "medium" | "high" | string;
  prompt: string;
}

export interface PelicanRunRecord {
  id: string;
  targetType: "official_account" | "provider" | string;
  targetId: string;
  targetLabel: string;
  requestedModel: string;
  responseModel: string | null;
  effort: string;
  prompt: string;
  status: "running" | "ok" | "error" | string;
  html: string | null;
  rawReply: string;
  errorMessage: string | null;
  ttftMs: number | null;
  durationMs: number;
  outputTokens: number | null;
  tokensPerSecond: number | null;
  createdAt: string;
}

export type UsagePlatform = "codex" | "antigravity";

export interface UsageTotals {
  requests: number;
  inputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  outputTokens: number;
  reasoningTokens: number;
  totalTokens: number;
  costUsd: number;
}

export interface UsagePlatformBreakdown {
  platform: UsagePlatform;
  label: string;
  requests: number;
  inputTokens: number;
  cacheReadTokens: number;
  outputTokens: number;
  totalTokens: number;
  costUsd: number;
}

export interface UsageModelBreakdown {
  platform: UsagePlatform;
  sourceLabel: string;
  model: string;
  requests: number;
  inputTokens: number;
  cacheReadTokens: number;
  outputTokens: number;
  totalTokens: number;
  costUsd: number;
}

export interface UsageDailyPoint {
  day: string;
  requests: number;
  totalTokens: number;
  codexTokens: number;
  antigravityTokens: number;
  costUsd: number;
}

export interface UsageSummaryPayload {
  range: "today" | "7d" | "30d" | "all" | string;
  platformFilter: "all" | "codex" | "antigravity" | string;
  totals: UsageTotals;
  platforms: UsagePlatformBreakdown[];
  models: UsageModelBreakdown[];
  daily: UsageDailyPoint[];
  scannedFiles: number;
  updatedAt: string;
}

export interface UpdateCheckResult {
  currentVersion: string;
  latestVersion: string;
  hasUpdate: boolean;
  releaseUrl: string;
  releaseNotes: string;
  publishedAt: string | null;
  assetName: string | null;
  assetUrl: string | null;
  assetSize: number | null;
  checksumUrl: string | null;
  canSelfReplace: boolean;
  statusMessage: string | null;
}

export interface UpdateProgressEvent {
  stage: "downloading" | "verifying" | "installing" | "ready" | string;
  downloadedBytes: number;
  totalBytes: number | null;
  percent: number | null;
}

export interface UpdateInstallOutcome {
  mode: "self_restarting" | "opened_installer" | string;
  message: string;
  filePath: string;
}

export interface PreparedOAuthFlow {
  flowId: string;
  authUrl: string;
  expectedEmail: string | null;
}

export interface CodexOAuthFinishedEvent {
  flowId: string;
  ok: boolean;
  email: string | null;
  error: string | null;
}

export interface LibraryAgentInfo {
  id: string;
  name: string;
  shortLabel: string;
  primary: boolean;
  detected: boolean;
  supportsSse: boolean;
  requiresSkillCopy: boolean;
  mcpPath: string;
  skillsDir: string;
  projectMcpRel: string;
  projectSkillsRel: string;
}

export interface McpServerSummary {
  id: string;
  name: string;
  transport: "stdio" | "http" | "sse" | string;
  command: string | null;
  args: string[];
  url: string | null;
  envKeys: string[];
  headerKeys: string[];
  hasSecrets: boolean;
  enabled: boolean;
  agents: string[];
  note: string | null;
  startupTimeoutSec: number | null;
  toolTimeoutSec: number | null;
  sortOrder: number;
  createdAt: string;
  updatedAt: string;
}

export interface McpServerDetail {
  summary: McpServerSummary;
  env: Record<string, string>;
  headers: Record<string, string>;
}

export interface SaveMcpServerRequest {
  id?: string | null;
  name: string;
  transport: "stdio" | "http" | "sse" | string;
  command?: string | null;
  args: string[];
  url?: string | null;
  env: Record<string, string>;
  headers: Record<string, string>;
  enabled: boolean;
  agents: string[];
  note?: string | null;
  startupTimeoutSec?: number | null;
  toolTimeoutSec?: number | null;
}

export interface McpToolInfo {
  name: string;
  description: string | null;
}

export interface McpHealthResult {
  serverId: string;
  serverName: string;
  state: "ok" | "auth" | "error" | string;
  toolsCount: number;
  tools: McpToolInfo[];
  why: string | null;
  detail: string | null;
  latencyMs: number;
  checkedAt: string;
}

export interface McpHealthEvent {
  serverId: string;
  status: "checking" | "done" | string;
  result: McpHealthResult | null;
}

export interface DiscoveredAgentMcp {
  name: string;
  transport: string;
  command: string | null;
  args: string[];
  url: string | null;
  envKeys: string[];
  headerKeys: string[];
  foundInAgents: string[];
  sourcePaths: string[];
  alreadyInLibrary: boolean;
}

export interface SkillSummary {
  id: string;
  name: string;
  description: string | null;
  sourceType: "local" | "github" | "adopted" | "magpie" | string;
  sourceUrl: string | null;
  sourceRef: string | null;
  sourceSubpath: string | null;
  storagePath: string;
  contentHash: string;
  enabled: boolean;
  agents: string[];
  note: string | null;
  createdAt: string;
  updatedAt: string;
}

export interface DiscoveredAgentSkill {
  name: string;
  description: string | null;
  foundInAgents: string[];
  sourcePath: string;
  alreadyInLibrary: boolean;
}

export interface SkillImportCandidate {
  name: string;
  description: string | null;
  relativePath: string;
  alreadyExists: boolean;
}

export interface SkillImportPreview {
  sourceType: "local" | "github" | string;
  sourceLabel: string;
  resolvedRef: string | null;
  candidates: SkillImportCandidate[];
}

export interface LibraryProjectSummary {
  id: string;
  name: string;
  rootPath: string;
  exists: boolean;
  mcpBindings: Record<string, string[]>;
  skillBindings: Record<string, string[]>;
  createdAt: string;
  updatedAt: string;
}

export interface LibrarySyncReport {
  writtenFiles: string[];
  backupsCreated: number;
  skipped: string[];
  warnings: string[];
}

export interface LibraryOverview {
  libraryDir: string;
  agents: LibraryAgentInfo[];
  mcpServers: McpServerSummary[];
  mcpHealth: Record<string, McpHealthResult>;
  mcpCheckingIds: string[];
  skills: SkillSummary[];
  projects: LibraryProjectSummary[];
}

export interface LibraryMutationResult {
  overview: LibraryOverview;
  syncReport: LibrarySyncReport;
}

export interface BootstrapPayload {
  probe: EnvironmentProbe;
  vault: VaultStatus;
  settings: AppSettings;
  codexActiveMode: string;
  codexActiveProvider: string | null;
  accounts: AccountSummary[];
  providers: ProviderSummary[];
  models: ModelCatalogEntry[];
  instances: InstanceProfileSummary[];
  pairedPeers: PairedPeerSummary[];
  lanSync: LanSyncStatus;
  backups: ConfigBackupRecord[];
  logs: OperationLogEntry[];
}
