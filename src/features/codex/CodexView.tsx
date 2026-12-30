import { useState } from "react";
import { AlertCircle, Download, LogIn, Plus, RotateCw, X } from "lucide-react";
import { AutomationView } from "../../components/AutomationView";
import { PelicanView } from "../../components/PelicanView";
import { ProviderModal } from "../../components/ProviderModal";
import { SegmentedControl } from "../../components/SegmentedControl";
import { api } from "../../lib/api";
import { maskEmail } from "../../lib/format";
import type {
  AccountSummary,
  AppSettings,
  CodexReloadResult,
  ConfigBackupRecord,
  EnvironmentProbe,
  InstanceProfileSummary,
  ModelCatalogEntry,
  ProviderSummary,
  SaveProviderResult,
} from "../../types/domain";
import { OAuthLoginModal } from "../oauth/OAuthLoginModal";
import { CodexAccountsTab } from "./CodexAccountsTab";
import { CodexInstancesTab } from "./CodexInstancesTab";
import { CodexProvidersTab } from "./CodexProvidersTab";

interface Props {
  probe: EnvironmentProbe;
  settings: AppSettings;
  accounts: AccountSummary[];
  providers: ProviderSummary[];
  models: ModelCatalogEntry[];
  instances: InstanceProfileSummary[];
  codexActiveProvider: string | null;
  masked: boolean;
  onUpdateSettings: (patch: Partial<AppSettings>) => void | Promise<void>;
  onCodexActiveProviderChange: (slug: string | null) => void;
  onAccountsChange: (next: AccountSummary[]) => void;
  onProvidersChange: (next: ProviderSummary[]) => void;
  onModelsChange: (next: ModelCatalogEntry[]) => void;
  onInstancesChange: (next: InstanceProfileSummary[]) => void;
  onBackupsChange: (next: ConfigBackupRecord[]) => void;
  onReloadAll: () => void;
  onRefreshLogs: () => void;
  onOpenNotes: (account: AccountSummary) => void;
  onNotify: (msg: string) => void;
}

type CodexSub = "accounts" | "providers" | "instances" | "warmup" | "pelican";

export function CodexView({
  probe,
  settings,
  accounts,
  providers,
  models,
  instances,
  codexActiveProvider,
  masked,
  onUpdateSettings,
  onCodexActiveProviderChange,
  onAccountsChange,
  onProvidersChange,
  onModelsChange,
  onInstancesChange,
  onBackupsChange,
  onReloadAll,
  onRefreshLogs,
  onOpenNotes,
  onNotify,
}: Props) {
  const [sub, setSub] = useState<CodexSub>("accounts");
  const [providerModalOpen, setProviderModalOpen] = useState(false);
  const [editingProvider, setEditingProvider] =
    useState<ProviderSummary | null>(null);
  const [oauthModal, setOauthModal] = useState<{
    open: boolean;
    expectedEmail?: string | null;
  }>({ open: false, expectedEmail: null });
  const [showAddInstance, setShowAddInstance] = useState(false);

  const [discovering, setDiscovering] = useState(false);
  const [switchingId, setSwitchingId] = useState<string | null>(null);
  const [refreshingIds, setRefreshingIds] = useState<Set<string>>(
    () => new Set(),
  );
  const [syncingOfficialModels, setSyncingOfficialModels] = useState(false);
  const [applyingRelayMode, setApplyingRelayMode] = useState(false);
  const [syncingCatalog, setSyncingCatalog] = useState(false);
  const [reloadAlert, setReloadAlert] = useState<CodexReloadResult | null>(
    null,
  );
  const [restartingApp, setRestartingApp] = useState(false);
  const [busyInstId, setBusyInstId] = useState<string | null>(null);

  const [instName, setInstName] = useState("");
  const [instMode, setInstMode] = useState<"official_account" | "provider">(
    "official_account",
  );
  const [instTargetId, setInstTargetId] = useState("");
  const [instShared, setInstShared] = useState<string[]>([
    "projects_sessions",
    "skills",
    "rules",
    "AGENTS.md",
  ]);

  const codexAccounts = accounts.filter((a) => a.platform === "codex");
  const runningCount = instances.filter((i) => i.running).length;
  const enabledRelayProviders = providers.filter(
    (p) => p.enabled && p.wireApi === "responses",
  );
  const isRelayGatewayActive =
    codexActiveProvider === "swyard" ||
    codexActiveProvider === "switchyard_gateway";

  const handleDiscoverLocal = async () => {
    setDiscovering(true);
    try {
      const next = await api.discoverLocalCodexAccount();
      onAccountsChange(next);
      onRefreshLogs();
      onNotify("已导入本机当前 Codex 登录账号");
    } catch (err) {
      onNotify(String(err));
    } finally {
      setDiscovering(false);
    }
  };

  const handleSwitchAccount = async (acc: AccountSummary) => {
    if (!acc.hasOauthCredential) {
      setOauthModal({ open: true, expectedEmail: acc.email });
      return;
    }
    setSwitchingId(acc.id);
    try {
      const res = await api.switchCodexOfficialAccount(acc.id);
      onAccountsChange(res.accounts);
      onBackupsChange(res.backups);
      onCodexActiveProviderChange(null);
      const updatedProviders = await api.listProviders();
      onProvidersChange(updatedProviders);
      onRefreshLogs();
      setReloadAlert(res.reload.needsManualRestart ? res.reload : null);
      const migratedNote =
        res.migratedThreads && res.migratedThreads > 0
          ? `（已迁回 ${res.migratedThreads} 个旧会话）`
          : "";
      onNotify(
        `已切至 ${maskEmail(acc.email, masked)}${migratedNote} · ${res.reload.message}`,
      );
    } catch (err) {
      onRefreshLogs();
      void api
        .listAccounts()
        .then(onAccountsChange)
        .catch(() => {});
      onNotify(String(err));
    } finally {
      setSwitchingId(null);
    }
  };

  const handleApplyRelayMode = async () => {
    setApplyingRelayMode(true);
    try {
      const res = await api.applyCodexRelayMode();
      onAccountsChange(res.accounts);
      onProvidersChange(res.providers);
      onCodexActiveProviderChange(res.codexActiveProvider);
      onBackupsChange(res.backups);
      onRefreshLogs();
      setReloadAlert(res.reload.needsManualRestart ? res.reload : null);
      const migratedNote =
        res.migratedThreads && res.migratedThreads > 0
          ? `，已同步迁移 ${res.migratedThreads} 个旧会话`
          : "";
      onNotify(
        `已切至中转模式（聚合 ${enabledRelayProviders.length} 个已启用中转站${migratedNote}）· ${res.reload.message}`,
      );
    } catch (err) {
      onNotify(String(err));
    } finally {
      setApplyingRelayMode(false);
    }
  };

  const handleSyncOfficialModels = async () => {
    setSyncingOfficialModels(true);
    try {
      const res = await api.syncOfficialCodexModels();
      onModelsChange(res.models);
      onRefreshLogs();
      onNotify(
        `已从 OpenAI 官方拉取 ${res.totalFetched} 个模型，新增 ${res.addedCount} 个`,
      );
    } catch (err) {
      onNotify(String(err));
    } finally {
      setSyncingOfficialModels(false);
    }
  };

  const handleToggleAccountEnabled = async (acc: AccountSummary) => {
    try {
      const next = await api.setAccountEnabled(acc.id, !acc.enabled);
      onAccountsChange(next);
      onNotify(
        !acc.enabled
          ? `已启用 ${maskEmail(acc.email, masked)}`
          : `已禁用 ${maskEmail(acc.email, masked)}（保留登录态，不参与自动刷新与预热）`,
      );
    } catch (err) {
      onNotify(String(err));
    }
  };

  const handleToggleProviderEnabled = async (p: ProviderSummary) => {
    try {
      const next = await api.setProviderEnabled(p.id, !p.enabled);
      onProvidersChange(next);
      onNotify(
        !p.enabled
          ? `已启用中转站 ${p.name}`
          : `已停用中转站 ${p.name}（保留密钥与配置，开启即可恢复）`,
      );
    } catch (err) {
      onNotify(String(err));
    }
  };

  const handleSyncCatalogToCodex = async () => {
    setSyncingCatalog(true);
    try {
      const reload = await api.syncCodexModelCatalog();
      onRefreshLogs();
      setReloadAlert(reload.needsManualRestart ? reload : null);
      onNotify(`已将模型顺序与显隐同步至 Codex · ${reload.message}`);
    } catch (err) {
      onNotify(String(err));
    } finally {
      setSyncingCatalog(false);
    }
  };

  const handleRefreshOne = async (acc: AccountSummary) => {
    setRefreshingIds((prev) => {
      const next = new Set(prev);
      next.add(acc.id);
      return next;
    });
    try {
      const next = await api.refreshCodexQuota(acc.id);
      onAccountsChange(next);
      onNotify(`已更新 ${maskEmail(acc.email, masked)} 额度`);
    } catch (err) {
      onNotify(String(err));
    } finally {
      setRefreshingIds((prev) => {
        const next = new Set(prev);
        next.delete(acc.id);
        return next;
      });
    }
  };

  const handleRestartDesktop = async () => {
    setRestartingApp(true);
    try {
      await api.restartCodexDesktop();
      setReloadAlert(null);
      onRefreshLogs();
      onNotify("已重启 Codex 桌面端");
    } catch (err) {
      onNotify(String(err));
    } finally {
      setRestartingApp(false);
    }
  };

  // 退出只移除 Switchyard 保存的授权，保留账号和独立客户端会话。
  const handleLogout = async (acc: AccountSummary) => {
    const email = maskEmail(acc.email, masked);
    if (!window.confirm(`退出 ${email} 在 Switchyard 中的登录？\n账号、密码、2FA 和备注会保留，官方客户端不受影响。`)) return;
    try {
      onAccountsChange(await api.logoutAccount(acc.id));
      onRefreshLogs();
      onNotify(`${email} 已退出登录，可随时重新授权`);
    } catch (err) {
      onNotify(String(err));
    }
  };

  const handleDeleteAccount = async (id: string, email: string) => {
    try {
      await api.deleteAccount(id);
      onAccountsChange(accounts.filter((a) => a.id !== id));
      onNotify(`已移除账号 ${email}`);
    } catch (err) {
      onNotify(String(err));
    }
  };

  const openAddProviderModal = () => {
    setEditingProvider(null);
    setProviderModalOpen(true);
  };

  const openEditProviderModal = (p: ProviderSummary) => {
    setEditingProvider(p);
    setProviderModalOpen(true);
  };

  const handleProviderSaved = (res: SaveProviderResult, isEdit: boolean) => {
    onProvidersChange(res.providers);
    onModelsChange(res.models);
    onRefreshLogs();
    onNotify(
      isEdit
        ? `已更新中转站 ${res.provider.name}`
        : `已添加中转站 ${res.provider.name}`,
    );
  };

  const handleDeleteProvider = async (id: string, name: string) => {
    try {
      await api.deleteProvider(id);
      onProvidersChange(providers.filter((p) => p.id !== id));
      onModelsChange(
        models.filter(
          (m) => !(m.sourceType === "provider" && m.sourceId === id),
        ),
      );
      onNotify(`已删除中转站 ${name}`);
    } catch (err) {
      onNotify(String(err));
    }
  };

  const defaultInstanceTarget = (mode: "official_account" | "provider") =>
    mode === "official_account"
      ? codexAccounts.find(
          (a) => a.hasOauthCredential && a.enabled && !a.requiresReauth,
        )?.id ?? ""
      : providers.find((p) => p.wireApi === "responses" && p.enabled)?.id ?? "";

  const openCreateInstanceForm = (
    presetMode?: "official_account" | "provider",
    presetTargetId?: string,
    presetName?: string,
  ) => {
    const mode =
      presetMode ?? (codexAccounts.length > 0 ? "official_account" : "provider");
    setInstMode(mode);
    setInstTargetId(presetTargetId ?? defaultInstanceTarget(mode));
    setInstName(presetName ?? "");
    setSub("instances");
    setShowAddInstance(true);
  };

  const handleCreateInstance = async () => {
    if (!instTargetId) {
      onNotify("请选择要绑定的官方账号或中转站");
      return;
    }
    try {
      const next = await api.createCodexInstance({
        name:
          instName ||
          (instMode === "official_account"
            ? "Codex 官方独立窗"
            : "Codex 中转独立窗"),
        bindMode: instMode,
        bindTargetId: instTargetId,
        sharedAssets: instShared,
      });
      onInstancesChange(next);
      onRefreshLogs();
      setInstName("");
      setShowAddInstance(false);
      onNotify("已创建独立运行实例");
    } catch (err) {
      onNotify(String(err));
    }
  };

  const handleLaunchInstance = async (inst: InstanceProfileSummary) => {
    setBusyInstId(inst.id);
    try {
      const next = await api.launchCodexInstance(inst.id);
      onInstancesChange(next);
      onRefreshLogs();
      onNotify(`已启动独立实例 ${inst.name}`);
    } catch (err) {
      onNotify(String(err));
    } finally {
      setBusyInstId(null);
    }
  };

  const handleStopInstance = async (inst: InstanceProfileSummary) => {
    setBusyInstId(inst.id);
    try {
      const next = await api.stopCodexInstance(inst.id);
      onInstancesChange(next);
      onRefreshLogs();
      onNotify(`已停止独立实例 ${inst.name}`);
    } catch (err) {
      onNotify(String(err));
    } finally {
      setBusyInstId(null);
    }
  };

  const handleSyncInstanceWorkspace = async (inst: InstanceProfileSummary) => {
    setBusyInstId(inst.id);
    try {
      const next = await api.syncCodexInstanceWorkspace(inst.id);
      onInstancesChange(next);
      onRefreshLogs();
      onNotify(`已将主 Codex 的项目与会话安全同步到 ${inst.name}`);
    } catch (err) {
      onNotify(String(err));
    } finally {
      setBusyInstId(null);
    }
  };

  const handleDeleteInstance = async (inst: InstanceProfileSummary) => {
    try {
      const next = await api.deleteCodexInstance(inst.id);
      onInstancesChange(next);
      onRefreshLogs();
      onNotify(`已删除独立实例 ${inst.name}`);
    } catch (err) {
      onNotify(String(err));
    }
  };

  const toggleSharedAsset = (asset: string) => {
    setInstShared((prev) =>
      prev.includes(asset) ? prev.filter((a) => a !== asset) : [...prev, asset],
    );
  };

  const copyCommand = async (cmd: string) => {
    try {
      await navigator.clipboard.writeText(cmd);
      onNotify("已复制终端独立启动命令");
    } catch {
      onNotify("复制失败");
    }
  };

  return (
    <div className="flex-1 flex flex-col gap-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <SegmentedControl
          value={sub}
          onChange={setSub}
          options={[
            { value: "accounts", label: "账号", count: codexAccounts.length },
            { value: "providers", label: "中转", count: providers.length },
            {
              value: "instances",
              label: "实例",
              count:
                runningCount > 0
                  ? `${runningCount}/${instances.length}`
                  : instances.length,
            },
            { value: "warmup", label: "预热" },
            { value: "pelican", label: "测鹈鹕" },
          ]}
        />
        {sub === "accounts" && (
          <div className="flex items-center gap-1.5">
            <button
              type="button"
              disabled={discovering}
              className="mg-pill"
              onClick={handleDiscoverLocal}
            >
              <Download size={12} />
              {discovering ? "导入中…" : "导入本机"}
            </button>
            <button
              type="button"
              className="mg-pill"
              onClick={() => setOauthModal({ open: true, expectedEmail: null })}
            >
              <LogIn size={12} />
              官方登录
            </button>
          </div>
        )}
        {sub === "providers" && (
          <div className="flex items-center gap-1.5">
            {providers.length > 0 && (
              <button
                type="button"
                disabled={applyingRelayMode || enabledRelayProviders.length === 0}
                className={`mg-pill ${isRelayGatewayActive ? "mg-pill-primary" : ""}`}
                onClick={handleApplyRelayMode}
                title="通过本机 127.0.0.1 轻路由聚合所有已启用中转站模型（官方账号始终纯直连）"
              >
                {applyingRelayMode
                  ? "切换中…"
                  : isRelayGatewayActive
                    ? "中转活跃中"
                    : "切换为中转"}
              </button>
            )}
            <button
              type="button"
              className="mg-pill"
              onClick={openAddProviderModal}
            >
              <Plus size={12} />
              添加中转站
            </button>
          </div>
        )}
        {sub === "instances" && (
          <button
            type="button"
            className="mg-pill"
            onClick={() =>
              showAddInstance
                ? setShowAddInstance(false)
                : openCreateInstanceForm()
            }
          >
            <Plus size={12} />
            新建实例
          </button>
        )}
      </div>

      {reloadAlert && reloadAlert.needsManualRestart && (
        <div
          className="mg-group px-4 py-2.5 flex flex-wrap items-center justify-between gap-3 text-xs"
          style={{ borderColor: "var(--amber)" }}
        >
          <div className="flex items-center gap-2 min-w-0">
            <AlertCircle
              size={14}
              className="shrink-0"
              style={{ color: "var(--amber)" }}
            />
            <span className="truncate">{reloadAlert.message}</span>
          </div>
          <div className="flex items-center gap-1.5 shrink-0">
            <button
              type="button"
              disabled={restartingApp}
              className="mg-pill mg-pill-primary"
              onClick={handleRestartDesktop}
            >
              <RotateCw
                size={12}
                className={restartingApp ? "animate-spin" : ""}
              />
              {restartingApp ? "重启中…" : "重启 Codex"}
            </button>
            <button
              type="button"
              className="mg-icon-btn"
              title="忽略"
              onClick={() => setReloadAlert(null)}
            >
              <X size={13} />
            </button>
          </div>
        </div>
      )}

      {sub === "accounts" && (
        <CodexAccountsTab
          accounts={codexAccounts}
          masked={masked}
          discovering={discovering}
          switchingId={switchingId}
          refreshingIds={refreshingIds}
          onDiscoverLocal={handleDiscoverLocal}
          onOpenOAuth={(expectedEmail) =>
            setOauthModal({ open: true, expectedEmail })
          }
          onToggleEnabled={handleToggleAccountEnabled}
          onRefreshOne={handleRefreshOne}
          onOpenNotes={onOpenNotes}
          onCreateInstanceForAccount={(acc) =>
            openCreateInstanceForm(
              "official_account",
              acc.id,
              `Codex · ${acc.email.split("@")[0]}`,
            )
          }
          onLogout={handleLogout}
          onDeleteAccount={handleDeleteAccount}
          onSwitchAccount={handleSwitchAccount}
        />
      )}

      {sub === "providers" && (
        <CodexProvidersTab
          providers={providers}
          models={models}
          hasCodexOauthAccount={codexAccounts.some((a) => a.hasOauthCredential)}
          isRelayGatewayActive={isRelayGatewayActive}
          enabledRelayCount={enabledRelayProviders.length}
          masked={masked}
          syncingOfficialModels={syncingOfficialModels}
          syncingCatalog={syncingCatalog}
          onOpenAddProvider={openAddProviderModal}
          onOpenEditProvider={openEditProviderModal}
          onToggleProviderEnabled={handleToggleProviderEnabled}
          onDeleteProvider={handleDeleteProvider}
          onCreateInstanceForProvider={(p) =>
            openCreateInstanceForm("provider", p.id, `Codex · ${p.name}`)
          }
          onSyncOfficialModels={handleSyncOfficialModels}
          onSyncCatalogToCodex={handleSyncCatalogToCodex}
          onModelsChange={onModelsChange}
          onNotify={onNotify}
        />
      )}

      {sub === "instances" && (
        <CodexInstancesTab
          instances={instances}
          codexAccounts={codexAccounts}
          providers={providers}
          masked={masked}
          showAddInstance={showAddInstance}
          busyInstId={busyInstId}
          instName={instName}
          instMode={instMode}
          instTargetId={instTargetId}
          instShared={instShared}
          onInstNameChange={setInstName}
          onInstModeChange={(nextMode) => {
            setInstMode(nextMode);
            setInstTargetId(defaultInstanceTarget(nextMode));
          }}
          onInstTargetIdChange={setInstTargetId}
          onToggleSharedAsset={toggleSharedAsset}
          onCancelCreate={() => setShowAddInstance(false)}
          onCreateInstance={handleCreateInstance}
          onOpenCreateForm={() => openCreateInstanceForm()}
          onSyncWorkspace={handleSyncInstanceWorkspace}
          onCopyCommand={copyCommand}
          onLaunch={handleLaunchInstance}
          onStop={handleStopInstance}
          onDelete={handleDeleteInstance}
        />
      )}

      {sub === "warmup" && (
        <AutomationView
          probe={probe}
          settings={settings}
          accounts={codexAccounts}
          masked={masked}
          onUpdate={onUpdateSettings}
          onAfterWarmup={onReloadAll}
          onNotify={onNotify}
        />
      )}

      {sub === "pelican" && (
        <PelicanView
          accounts={accounts}
          providers={providers}
          models={models}
          masked={masked}
          presetTarget={null}
          onRefreshLogs={onRefreshLogs}
          onNotify={onNotify}
        />
      )}

      <ProviderModal
        open={providerModalOpen}
        editing={editingProvider}
        existingModels={models}
        onClose={() => {
          setProviderModalOpen(false);
          setEditingProvider(null);
        }}
        onSaved={handleProviderSaved}
        onNotify={onNotify}
      />

      <OAuthLoginModal
        open={oauthModal.open}
        provider="codex"
        expectedEmail={oauthModal.expectedEmail}
        targetAccount={
          oauthModal.expectedEmail
            ? (codexAccounts.find(
                (a) =>
                  a.email.trim().toLowerCase() ===
                  oauthModal.expectedEmail?.trim().toLowerCase(),
              ) ?? null)
            : null
        }
        clipboardClearSeconds={settings.clipboardClearSeconds}
        onOpenNotes={onOpenNotes}
        onClose={() => setOauthModal({ open: false, expectedEmail: null })}
        onSuccess={(_, email) => {
          onReloadAll();
          onRefreshLogs();
          onNotify(
            email
              ? `已完成 ${maskEmail(email, masked)} 的 Codex 官方登录授权`
              : "已完成 Codex 官方账号登录授权",
          );
        }}
        onNotify={onNotify}
      />
    </div>
  );
}
