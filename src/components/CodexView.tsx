import { useRef, useState } from "react";
import {
  AlertCircle,
  Check,
  Clock,
  Copy,
  Download,
  GripVertical,
  KeyRound,
  Layers,
  LogIn,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  RotateCw,
  Server,
  Square,
  Trash2,
  UserPlus,
  X,
} from "lucide-react";
import { api, maskEmail, maskUrl } from "../lib/api";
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
} from "../types/domain";
import { AutomationView } from "./AutomationView";
import { EmptyState } from "./EmptyState";
import { PelicanView } from "./PelicanView";
import { ProviderModal } from "./ProviderModal";
import { SegmentedControl } from "./SegmentedControl";

interface Props {
  probe: EnvironmentProbe;
  settings: AppSettings;
  accounts: AccountSummary[];
  providers: ProviderSummary[];
  models: ModelCatalogEntry[];
  instances: InstanceProfileSummary[];
  codexActiveProvider: string | null;
  masked: boolean;
  onUpdateSettings: (patch: Partial<AppSettings>) => void;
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

function formatResetTime(iso: string | null | undefined): string {
  if (!iso) return "";
  const target = new Date(iso).getTime();
  if (Number.isNaN(target)) return "";
  const diffSec = Math.floor((target - Date.now()) / 1000);
  if (diffSec <= 0) return "now";
  const days = Math.floor(diffSec / 86400);
  const hours = Math.floor((diffSec % 86400) / 3600);
  const mins = Math.floor((diffSec % 3600) / 60);
  if (days > 0) return hours > 0 ? `${days}d ${hours}h` : `${days}d`;
  if (hours > 0) return mins > 0 ? `${hours}h ${mins}m` : `${hours}h`;
  return `${mins}m`;
}

function statusDotColor(pct: number | null | undefined): string {
  if (pct === null || pct === undefined) return "var(--placeholder)";
  if (pct <= 15) return "var(--red)";
  if (pct <= 35) return "var(--amber)";
  return "var(--green)";
}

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
  const [editingProvider, setEditingProvider] = useState<ProviderSummary | null>(null);
  const [showAddInstance, setShowAddInstance] = useState(false);
  const [modelFilter, setModelFilter] = useState<"all" | "official" | "provider">("all");
  const [modelQuery, setModelQuery] = useState("");

  // Smooth pointer-based drag-and-drop for model ordering (100% reliable in WKWebView)
  const [draggingModelId, setDraggingModelId] = useState<string | null>(null);
  const [dragOverModel, setDragOverModel] = useState<{
    id: string;
    pos: "before" | "after";
  } | null>(null);
  const modelRowRefs = useRef<Map<string, HTMLDivElement>>(new Map());

  // Async action states
  const [discovering, setDiscovering] = useState(false);
  const [oauthPending, setOauthPending] = useState(false);
  const [switchingId, setSwitchingId] = useState<string | null>(null);
  const [refreshingIds, setRefreshingIds] = useState<Set<string>>(
    () => new Set(),
  );
  const [syncingOfficialModels, setSyncingOfficialModels] = useState(false);
  const [applyingRelayMode, setApplyingRelayMode] = useState(false);
  const [syncingCatalog, setSyncingCatalog] = useState(false);
  const [reloadAlert, setReloadAlert] = useState<CodexReloadResult | null>(null);
  const [restartingApp, setRestartingApp] = useState(false);
  const [busyInstId, setBusyInstId] = useState<string | null>(null);

  // Add instance form
  const [instName, setInstName] = useState("");
  const [instMode, setInstMode] = useState<"official_account" | "provider">("official_account");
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
  const isRelayGatewayActive = codexActiveProvider === "switchyard_gateway";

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

  const handleOAuthLogin = async () => {
    setOauthPending(true);
    try {
      const next = await api.startCodexOAuthLogin();
      onAccountsChange(next);
      onRefreshLogs();
      onNotify("已完成 Codex 官方账号登录授权");
    } catch (err) {
      const msg = String(err);
      if (!msg.includes("已取消")) {
        onNotify(msg);
      }
    } finally {
      setOauthPending(false);
    }
  };

  const handleCancelOAuth = async () => {
    try {
      await api.cancelCodexOAuthLogin();
    } catch {
      // ignore
    }
    setOauthPending(false);
    onNotify("已取消授权");
  };

  const handleSwitchAccount = async (acc: AccountSummary) => {
    if (!acc.hasOauthCredential) {
      onNotify("该账号缺少登录凭据，请先通过官方登录授权");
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
      onNotify(`已切至 ${maskEmail(acc.email, masked)} · ${res.reload.message}`);
    } catch (err) {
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
      onNotify(
        `已切至中转模式（聚合 ${enabledRelayProviders.length} 个已启用中转站）· ${res.reload.message}`,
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
      isEdit ? `已更新中转站 ${res.provider.name}` : `已添加中转站 ${res.provider.name}`,
    );
  };

  const handleDeleteProvider = async (id: string, name: string) => {
    try {
      await api.deleteProvider(id);
      onProvidersChange(providers.filter((p) => p.id !== id));
      onModelsChange(
        models.filter((m) => !(m.sourceType === "provider" && m.sourceId === id)),
      );
      onNotify(`已删除中转站 ${name}`);
    } catch (err) {
      onNotify(String(err));
    }
  };

  const handleToggleModel = async (
    model: ModelCatalogEntry,
    patch: { visible?: boolean; favorite?: boolean; isDefault?: boolean },
  ) => {
    try {
      const next = await api.updateModelPreference({
        modelUid: model.id,
        ...patch,
      });
      onModelsChange(next);
    } catch (err) {
      onNotify(String(err));
    }
  };

  const handleStartModelDrag = (
    e: React.PointerEvent<HTMLElement>,
    sourceId: string,
  ) => {
    if (e.button !== 0) return;
    e.preventDefault();
    setDraggingModelId(sourceId);

    let currentTarget: { id: string; pos: "before" | "after" } | null = null;

    const onMove = (ev: PointerEvent) => {
      let best: { id: string; pos: "before" | "after" } | null = null;
      for (const [id, el] of modelRowRefs.current.entries()) {
        const rect = el.getBoundingClientRect();
        if (ev.clientY >= rect.top && ev.clientY <= rect.bottom) {
          const mid = rect.top + rect.height / 2;
          best = { id, pos: ev.clientY < mid ? "before" : "after" };
          break;
        }
      }
      currentTarget = best;
      setDragOverModel(best);
    };

    const onUp = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onUp);
      setDraggingModelId(null);
      setDragOverModel(null);

      if (!currentTarget || currentTarget.id === sourceId) return;
      const fromIdx = models.findIndex((m) => m.id === sourceId);
      if (fromIdx < 0) return;

      const copy = [...models];
      const [moved] = copy.splice(fromIdx, 1);
      const targetIdx = copy.findIndex((m) => m.id === currentTarget!.id);
      if (targetIdx < 0) return;
      const insertIdx =
        currentTarget.pos === "after" ? targetIdx + 1 : targetIdx;
      copy.splice(insertIdx, 0, moved);

      // Optimistic reorder for zero-lag drag feel
      onModelsChange(copy);
      api
        .reorderModels(copy.map((m) => m.id))
        .then(onModelsChange)
        .catch((err) => onNotify(String(err)));
    };

    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onUp);
  };

  const openCreateInstanceForm = (
    presetMode?: "official_account" | "provider",
    presetTargetId?: string,
    presetName?: string,
  ) => {
    const mode = presetMode ?? (codexAccounts.length > 0 ? "official_account" : "provider");
    const defaultTarget =
      presetTargetId ??
      (mode === "official_account"
        ? codexAccounts.find(
            (a) => a.hasOauthCredential && a.enabled && !a.requiresReauth,
          )?.id ?? ""
        : providers.find((p) => p.wireApi === "responses" && p.enabled)?.id ?? "");
    setInstMode(mode);
    setInstTargetId(defaultTarget);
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
        name: instName || (instMode === "official_account" ? "Codex 官方独立窗" : "Codex 中转独立窗"),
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

  const filteredModels = models.filter((m) => {
    if (modelFilter !== "all" && m.sourceType !== modelFilter) return false;
    if (
      modelQuery.trim() &&
      !`${m.displayName} ${m.modelId} ${m.sourceName}`
        .toLowerCase()
        .includes(modelQuery.toLowerCase())
    ) {
      return false;
    }
    return true;
  });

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
              count: runningCount > 0 ? `${runningCount}/${instances.length}` : instances.length,
            },
            { value: "warmup", label: "预热" },
            { value: "pelican", label: "测鹈鹕" },
          ]}
        />
        {sub === "accounts" && (
          <div className="flex items-center gap-1.5">
            {probe.codexAuthFileExists && (
              <button
                type="button"
                disabled={discovering || oauthPending}
                className="mg-pill"
                onClick={handleDiscoverLocal}
              >
                <Download size={13} />
                {discovering ? "导入中…" : "导入本机"}
              </button>
            )}
            <button
              type="button"
              disabled={oauthPending}
              className="mg-pill"
              onClick={handleOAuthLogin}
            >
              <LogIn size={13} />
              {oauthPending ? "等待授权…" : "官方登录"}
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
              <Plus size={14} />
              添加中转站
            </button>
          </div>
        )}
        {sub === "instances" && (
          <button
            type="button"
            className="mg-pill"
            onClick={() =>
              showAddInstance ? setShowAddInstance(false) : openCreateInstanceForm()
            }
          >
            <Plus size={14} />
            新建实例
          </button>
        )}
      </div>

      {oauthPending && (
        <div className="mg-group px-4 py-2.5 flex items-center justify-between gap-3 text-xs">
          <div className="flex items-center gap-2 min-w-0">
            <RefreshCw size={13} className="animate-spin shrink-0" />
            <span className="truncate">
              已在浏览器打开 OpenAI 官方登录页，完成授权后会自动返回…
            </span>
          </div>
          <button
            type="button"
            className="mg-pill shrink-0"
            onClick={handleCancelOAuth}
          >
            <X size={13} />
            取消
          </button>
        </div>
      )}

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
              <RotateCw size={12} className={restartingApp ? "animate-spin" : ""} />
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
        <div
          className={`mg-group ${
            codexAccounts.length === 0 ? "flex-1 flex flex-col" : ""
          }`}
        >
          {codexAccounts.length === 0 ? (
            <EmptyState
              icon={<UserPlus size={18} />}
              title="还没有 Codex 账号"
              description="导入本机当前登录的 Codex 账号，或通过官方登录新增多个账号，实时查看 5 小时与周额度。"
              action={
                <>
                  {probe.codexAuthFileExists && (
                    <button
                      type="button"
                      disabled={discovering}
                      className="mg-pill mg-pill-primary px-3.5"
                      onClick={handleDiscoverLocal}
                    >
                      <Download size={13} />
                      {discovering ? "导入中…" : "导入本机已登录账号"}
                    </button>
                  )}
                  <button
                    type="button"
                    disabled={oauthPending}
                    className={`mg-pill px-3.5 ${
                      probe.codexAuthFileExists ? "" : "mg-pill-primary"
                    }`}
                    onClick={handleOAuthLogin}
                  >
                    <LogIn size={13} />
                    官方登录添加
                  </button>
                </>
              }
            />
          ) : (
            codexAccounts.map((acc) => {
              const isSwitching = switchingId === acc.id;
              const isRefreshing = refreshingIds.has(acc.id);
              const h5 = acc.quota?.hourlyRemainingPercent ?? null;
              const wk = acc.quota?.weeklyRemainingPercent ?? null;
              const hasQuota = h5 !== null || wk !== null;
              const tags = [
                acc.note ?? "",
                acc.hasPassword ? "密码" : "",
                acc.has2fa ? "2FA" : "",
              ]
                .filter(Boolean)
                .join(" · ");

              const dotClass = acc.requiresReauth
                ? "dot-warn"
                : acc.isActive
                  ? "dot-live"
                  : h5 !== null && h5 <= 15
                    ? "dot-warn"
                    : "dot-idle";

              const r5 = formatResetTime(acc.quota?.hourlyResetAt);
              const rWk = formatResetTime(acc.quota?.weeklyResetAt);
              const resetParts = [r5, rWk].filter(Boolean);
              const resetTip = [
                r5 ? `5h 窗口 ${r5}后重置` : "",
                rWk ? `周窗口 ${rWk}后重置` : "",
                acc.quota?.collectedAt
                  ? `更新 ${new Date(acc.quota.collectedAt).toLocaleTimeString()}`
                  : "",
              ]
                .filter(Boolean)
                .join(" · ");

              return (
                <div
                  key={acc.id}
                  className={`mg-row px-4 py-3 space-y-2.5 transition-opacity ${
                    acc.enabled ? "" : "opacity-60"
                  }`}
                >
                  <div className="flex items-center justify-between gap-3">
                    <div className="flex items-center gap-2.5 min-w-0 flex-1">
                      <button
                        type="button"
                        role="checkbox"
                        aria-checked={acc.enabled}
                        title={acc.enabled ? "已启用，点击禁用" : "已禁用，点击启用"}
                        onClick={() => handleToggleAccountEnabled(acc)}
                        className="w-4 h-4 rounded-full flex items-center justify-center shrink-0 transition-colors cursor-pointer"
                        style={{
                          background: acc.enabled ? "var(--fg)" : "transparent",
                          border: acc.enabled
                            ? "1.5px solid var(--fg)"
                            : "1.5px solid var(--line)",
                          color: "var(--bg)",
                        }}
                      >
                        {acc.enabled && <Check size={10} strokeWidth={3} />}
                      </button>
                      <span className={dotClass} />
                      <span className="text-sm font-medium truncate">
                        {maskEmail(acc.email, masked)}
                      </span>
                      {acc.planType && (
                        <span
                          className="text-xs shrink-0 capitalize"
                          style={{ color: "var(--muted)" }}
                        >
                          {acc.planType}
                        </span>
                      )}
                      {tags && (
                        <span
                          className="text-xs truncate hidden sm:inline"
                          style={{ color: "var(--placeholder)" }}
                        >
                          · {tags}
                        </span>
                      )}
                    </div>

                    <div className="flex items-center gap-1 shrink-0">
                      <button
                        type="button"
                        disabled={isRefreshing || !acc.hasOauthCredential}
                        className="mg-icon-btn"
                        title={isRefreshing ? "正在刷新额度…" : "刷新额度"}
                        onClick={() => handleRefreshOne(acc)}
                      >
                        <RefreshCw
                          size={13}
                          className={isRefreshing ? "animate-spin" : ""}
                        />
                      </button>
                      <button
                        type="button"
                        className="mg-icon-btn"
                        title="密码 / 2FA 备注"
                        onClick={() => onOpenNotes(acc)}
                      >
                        <KeyRound size={13} />
                      </button>
                      <button
                        type="button"
                        disabled={!acc.hasOauthCredential || !acc.enabled}
                        className="mg-icon-btn"
                        title="创建独立实例"
                        onClick={() =>
                          openCreateInstanceForm(
                            "official_account",
                            acc.id,
                            `Codex · ${acc.email.split("@")[0]}`,
                          )
                        }
                      >
                        <Layers size={13} />
                      </button>
                      <button
                        type="button"
                        className="mg-icon-btn"
                        title="删除账号"
                        onClick={() => handleDeleteAccount(acc.id, acc.email)}
                      >
                        <Trash2 size={13} />
                      </button>
                      {acc.requiresReauth ? (
                        <button
                          type="button"
                          disabled={oauthPending}
                          className="mg-pill ml-0.5"
                          onClick={handleOAuthLogin}
                        >
                          重新登录
                        </button>
                      ) : (
                        <button
                          type="button"
                          disabled={isSwitching || !acc.hasOauthCredential || !acc.enabled}
                          className={`mg-pill ml-0.5 ${acc.isActive ? "mg-pill-primary" : ""}`}
                          onClick={() => handleSwitchAccount(acc)}
                        >
                          {isSwitching
                            ? "切换中…"
                            : acc.isActive
                              ? "活跃中"
                              : "切换"}
                        </button>
                      )}
                    </div>
                  </div>

                  <div className="pl-[26px] flex flex-wrap items-center justify-between gap-2 text-xs">
                    <div className="flex flex-wrap items-center gap-2 min-w-0">
                      {isRefreshing ? (
                        <span style={{ color: "var(--muted)" }}>
                          正在刷新额度…
                        </span>
                      ) : !acc.enabled ? (
                        <span style={{ color: "var(--muted)" }}>
                          已禁用 · 不参与自动刷新与预热
                        </span>
                      ) : acc.requiresReauth ? (
                        <span
                          className="truncate"
                          style={{ color: "var(--amber)" }}
                        >
                          {acc.reauthReason ?? "登录已失效，请重新授权"}
                        </span>
                      ) : hasQuota ? (
                        <>
                          <span
                            title={`5h 剩余 ${h5 ?? "—"}%${r5 ? ` · 重置 ${r5}` : ""}`}
                            className="inline-flex items-center gap-1.5 px-2.5 py-0.5 rounded-full font-mono-num"
                            style={{
                              background: "var(--card-2)",
                              border: "1px solid var(--line-2)",
                              color: "var(--fg)",
                            }}
                          >
                            <span
                              className="w-1.5 h-1.5 rounded-full shrink-0"
                              style={{ background: statusDotColor(h5) }}
                            />
                            <span style={{ color: "var(--muted)" }}>5h</span>
                            <strong className="font-medium">
                              {h5 !== null ? `${h5}%` : "—"}
                            </strong>
                          </span>
                          <span
                            title={`周剩余 ${wk ?? "—"}%${rWk ? ` · 重置 ${rWk}` : ""}`}
                            className="inline-flex items-center gap-1.5 px-2.5 py-0.5 rounded-full font-mono-num"
                            style={{
                              background: "var(--card-2)",
                              border: "1px solid var(--line-2)",
                              color: "var(--fg)",
                            }}
                          >
                            <span
                              className="w-1.5 h-1.5 rounded-full shrink-0"
                              style={{ background: statusDotColor(wk) }}
                            />
                            <span style={{ color: "var(--muted)" }}>周</span>
                            <strong className="font-medium">
                              {wk !== null ? `${wk}%` : "—"}
                            </strong>
                          </span>
                          {acc.quotaGroups.map((g) => (
                            <span
                              key={g.groupName}
                              title={`${g.groupName}${g.resetAt ? ` · ${formatResetTime(g.resetAt)}后重置` : ""}`}
                              className="inline-flex items-center gap-1.5 px-2.5 py-0.5 rounded-full font-mono-num"
                              style={{
                                background: "var(--card-2)",
                                border: "1px solid var(--line-2)",
                                color: "var(--fg)",
                              }}
                            >
                              <span
                                className="w-1.5 h-1.5 rounded-full shrink-0"
                                style={{ background: statusDotColor(g.remainingPercent) }}
                              />
                              <span style={{ color: "var(--muted)" }}>
                                {g.groupName}
                              </span>
                              {!g.groupName.startsWith("Credits") && (
                                <strong className="font-medium">
                                  {g.remainingPercent}%
                                </strong>
                              )}
                            </span>
                          ))}
                        </>
                      ) : (
                        <span style={{ color: "var(--muted)" }}>
                          尚未读取额度
                        </span>
                      )}
                    </div>

                    {hasQuota &&
                      !isRefreshing &&
                      acc.enabled &&
                      !acc.requiresReauth &&
                      resetParts.length > 0 && (
                        <span
                          className="inline-flex items-center gap-1 font-mono-num text-[11px] shrink-0"
                          style={{ color: "var(--muted)" }}
                          title={resetTip || "预计重置倒计时"}
                        >
                          <Clock size={11} className="shrink-0 opacity-70" />
                          <span>{resetParts.join(" · ")}</span>
                        </span>
                      )}
                  </div>
                </div>
              );
            })
          )}
        </div>
      )}

      {sub === "providers" && (
        <>
          <div className="space-y-2">
            <div className="px-1 flex items-center justify-between gap-2">
              <span className="section-label">中转站</span>
              {providers.length > 0 && (
                <span className="text-[11px]" style={{ color: "var(--placeholder)" }}>
                  {isRelayGatewayActive
                    ? `已聚合 ${enabledRelayProviders.length} 个已启用中转站 · 官方账号始终直连`
                    : `勾选启用后点右上「切换为中转」，一个窗口共用全部中转模型`}
                </span>
              )}
            </div>
            <div className="mg-group">
              {providers.length === 0 ? (
                <EmptyState
                  compact
                  icon={<Server size={16} />}
                  title="还没有中转站"
                  description="添加自定义中转站地址与 API Key，勾选启用后一键切至中转模式共用全部中转模型。"
                  action={
                    <button
                      type="button"
                      className="mg-pill"
                      onClick={openAddProviderModal}
                    >
                      <Plus size={13} />
                      添加中转站
                    </button>
                  }
                />
              ) : (
                providers.map((p) => {
                  const compatible = p.wireApi === "responses";
                  const isLiveInGateway =
                    (isRelayGatewayActive && p.enabled && compatible) || p.isActive;
                  return (
                    <div
                      key={p.id}
                      className={`mg-row transition-opacity ${
                        p.enabled ? "" : "opacity-55"
                      }`}
                    >
                      <div className="mg-row-head px-4 py-3 flex flex-wrap sm:flex-nowrap items-center justify-between gap-3 text-xs">
                        <div className="flex items-center gap-2.5 min-w-0 flex-1">
                          <button
                            type="button"
                            role="checkbox"
                            aria-checked={p.enabled}
                            title={p.enabled ? "已启用，点击停用" : "已停用，点击启用"}
                            onClick={() => handleToggleProviderEnabled(p)}
                            className="w-4 h-4 rounded-full flex items-center justify-center shrink-0 transition-colors cursor-pointer"
                            style={{
                              background: p.enabled ? "var(--fg)" : "transparent",
                              border: p.enabled
                                ? "1.5px solid var(--fg)"
                                : "1.5px solid var(--line)",
                              color: "var(--bg)",
                            }}
                          >
                            {p.enabled && <Check size={10} strokeWidth={3} />}
                          </button>
                          <span
                            className={
                              isLiveInGateway
                                ? "dot-live"
                                : compatible
                                  ? "dot-idle"
                                  : "dot-warn"
                            }
                          />
                          <div className="min-w-0">
                            <div className="flex items-center gap-2">
                              <span className="text-sm font-medium truncate">
                                {p.name}
                              </span>
                              <span
                                style={{
                                  color: compatible ? "var(--muted)" : "var(--amber)",
                                }}
                              >
                                {compatible ? "Responses API" : "仅 Chat"}
                              </span>
                              {!p.enabled && (
                                <span style={{ color: "var(--muted)" }}>· 已停用</span>
                              )}
                            </div>
                            <div
                              className="font-mono-num truncate mt-0.5"
                              style={{ color: "var(--muted)" }}
                            >
                              {maskUrl(p.baseUrl, masked)} ·{" "}
                              {p.hasApiKey ? "已配置 Key" : "未填 Key"}
                            </div>
                          </div>
                        </div>
                        <div className="flex flex-wrap items-center gap-1 shrink-0">
                          <button
                            type="button"
                            className="mg-icon-btn"
                            title="编辑中转站 / 上下文 / 测试 / 拉取模型"
                            onClick={() => openEditProviderModal(p)}
                          >
                            <Pencil size={13} />
                          </button>
                          <button
                            type="button"
                            className="mg-icon-btn"
                            title="创建独立实例"
                            disabled={!compatible || !p.enabled}
                            onClick={() =>
                              openCreateInstanceForm("provider", p.id, `Codex · ${p.name}`)
                            }
                          >
                            <Layers size={13} />
                          </button>
                          <button
                            type="button"
                            className="mg-icon-btn"
                            title="删除中转站"
                            onClick={() => handleDeleteProvider(p.id, p.name)}
                          >
                            <Trash2 size={13} />
                          </button>
                        </div>
                      </div>
                    </div>
                  );
                })
              )}
            </div>
          </div>

          <div className="space-y-2 pt-1">
            <div className="flex flex-wrap items-center justify-between gap-2 px-1">
              <div className="flex items-center gap-2">
                <span className="section-label">模型目录与排序</span>
                {(
                  [
                    ["all", "全部"],
                    ["official", "官方"],
                    ["provider", "中转"],
                  ] as const
                ).map(([k, label]) => (
                  <button
                    key={k}
                    type="button"
                    onClick={() => setModelFilter(k)}
                    className={`mg-pill ${modelFilter === k ? "mg-pill-primary" : ""}`}
                    style={{ height: 24, padding: "0 9px" }}
                  >
                    {label}
                  </button>
                ))}
              </div>
              <div className="flex items-center gap-1.5">
                {codexAccounts.some((a) => a.hasOauthCredential) && (
                  <button
                    type="button"
                    disabled={syncingOfficialModels}
                    className="mg-pill"
                    style={{ height: 26, padding: "0 9px" }}
                    title="通过已登录的 Codex 官方账号从 OpenAI 拉取真实官方模型列表"
                    onClick={handleSyncOfficialModels}
                  >
                    <RefreshCw
                      size={11}
                      className={syncingOfficialModels ? "animate-spin" : ""}
                    />
                    {syncingOfficialModels ? "拉取中…" : "拉取官方模型"}
                  </button>
                )}
                <button
                  type="button"
                  disabled={syncingCatalog}
                  className="mg-pill"
                  style={{ height: 26, padding: "0 9px" }}
                  title="将当前模型排序、隐藏状态与默认模型立即写入 Codex 并重载"
                  onClick={handleSyncCatalogToCodex}
                >
                  {syncingCatalog ? (
                    <RefreshCw size={11} className="animate-spin" />
                  ) : (
                    <Check size={11} />
                  )}
                  {syncingCatalog ? "同步中…" : "同步顺序到 Codex"}
                </button>
                <input
                  value={modelQuery}
                  onChange={(e) => setModelQuery(e.target.value)}
                  placeholder="筛选模型…"
                  className="mg-input px-2.5 py-1 text-xs w-32"
                />
              </div>
            </div>

            <div className="mg-group">
              {filteredModels.length === 0 ? (
                <div
                  className="px-4 py-6 text-center text-xs"
                  style={{ color: "var(--muted)" }}
                >
                  没有匹配的模型条目
                </div>
              ) : (
                filteredModels.map((m) => {
                  const isDragging = draggingModelId === m.id;
                  const dropBefore =
                    dragOverModel?.id === m.id &&
                    dragOverModel.pos === "before" &&
                    draggingModelId !== m.id;
                  const dropAfter =
                    dragOverModel?.id === m.id &&
                    dragOverModel.pos === "after" &&
                    draggingModelId !== m.id;

                  return (
                    <div
                      key={m.id}
                      ref={(el) => {
                        if (el) {
                          modelRowRefs.current.set(m.id, el);
                        } else {
                          modelRowRefs.current.delete(m.id);
                        }
                      }}
                      className={`mg-row group relative transition-opacity ${
                        isDragging ? "opacity-45" : ""
                      }`}
                      style={{
                        boxShadow: dropBefore
                          ? "inset 0 2px 0 0 var(--fg)"
                          : dropAfter
                            ? "inset 0 -2px 0 0 var(--fg)"
                            : undefined,
                      }}
                    >
                      <div className="mg-row-head px-3.5 py-2.5 flex items-center justify-between gap-2.5 text-xs select-none">
                        <div className="flex items-center gap-2.5 min-w-0 flex-1">
                          <span
                            onPointerDown={(e) => handleStartModelDrag(e, m.id)}
                            className="cursor-grab active:cursor-grabbing p-1 -ml-1 rounded shrink-0 opacity-40 group-hover:opacity-90 transition-opacity touch-none"
                            style={{ color: "var(--muted)" }}
                            title="按住上下拖动排序"
                          >
                            <GripVertical size={14} />
                          </span>

                          <button
                            type="button"
                            role="checkbox"
                            aria-checked={m.visible}
                            title={m.visible ? "已勾选：在 Codex 中显示" : "未勾选：不在 Codex 中显示"}
                            onClick={() =>
                              handleToggleModel(m, { visible: !m.visible })
                            }
                            className="w-4 h-4 rounded-[5px] flex items-center justify-center shrink-0 transition-colors cursor-pointer"
                            style={{
                              background: m.visible ? "var(--fg)" : "transparent",
                              border: m.visible
                                ? "1.5px solid var(--fg)"
                                : "1.5px solid var(--line)",
                              color: "var(--bg)",
                            }}
                          >
                            {m.visible && <Check size={11} strokeWidth={2.75} />}
                          </button>

                          <div
                            onPointerDown={(e) => handleStartModelDrag(e, m.id)}
                            className={`min-w-0 flex-1 cursor-grab active:cursor-grabbing touch-none ${
                              m.visible ? "" : "opacity-45"
                            }`}
                          >
                            <div className="flex items-center gap-1.5">
                              <span className="text-sm font-medium truncate">
                                {m.displayName}
                              </span>
                              {m.isDefault && (
                                <span
                                  className="px-1.5 py-0.5 rounded text-[10px] shrink-0"
                                  style={{
                                    background: "var(--pill)",
                                    color: "var(--fg)",
                                  }}
                                >
                                  默认
                                </span>
                              )}
                            </div>
                            <div
                              className="font-mono-num truncate"
                              style={{ color: "var(--muted)" }}
                            >
                              {m.sourceName} · {m.modelId}
                              {m.contextWindow
                                ? ` · ${Math.round(m.contextWindow / 1000)}K`
                                : ""}
                            </div>
                          </div>
                        </div>

                        <div className="flex items-center gap-1 shrink-0">
                          {!m.isDefault && (
                            <button
                              type="button"
                              className="mg-pill opacity-0 group-hover:opacity-100 focus:opacity-100 transition-opacity"
                              style={{ height: 24, padding: "0 9px" }}
                              onClick={() =>
                                handleToggleModel(m, { isDefault: true })
                              }
                            >
                              设为默认
                            </button>
                          )}
                        </div>
                      </div>
                    </div>
                  );
                })
              )}
            </div>
          </div>
        </>
      )}

      {sub === "instances" && (
        <>
          {showAddInstance && (
            <div className="mg-group p-4 space-y-3 text-xs">
              <div className="font-medium text-sm">新建 Codex 独立运行实例</div>
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
                <input
                  value={instName}
                  onChange={(e) => setInstName(e.target.value)}
                  placeholder="实例名称（如 主力官方号 / 自建中转窗）"
                  className="mg-input px-3 py-2"
                />
                <select
                  value={instMode}
                  onChange={(e) => {
                    const nextMode = e.target.value as "official_account" | "provider";
                    setInstMode(nextMode);
                    setInstTargetId(
                      nextMode === "official_account"
                        ? codexAccounts.find(
                            (a) => a.hasOauthCredential && a.enabled && !a.requiresReauth,
                          )?.id ?? ""
                        : providers.find(
                            (p) => p.wireApi === "responses" && p.enabled,
                          )?.id ?? "",
                    );
                  }}
                  className="mg-select h-[34px]"
                >
                  <option value="official_account">绑定官方账号（直连官方）</option>
                  <option value="provider">绑定中转站（单中转直连）</option>
                </select>
              </div>
              <select
                value={instTargetId}
                onChange={(e) => setInstTargetId(e.target.value)}
                className="mg-select w-full h-[34px]"
              >
                <option value="">请选择目标…</option>
                {instMode === "official_account"
                  ? codexAccounts
                      .filter((a) => a.hasOauthCredential && a.enabled && !a.requiresReauth)
                      .map((a) => (
                        <option key={a.id} value={a.id}>
                          {a.email}
                        </option>
                      ))
                  : providers
                      .filter((p) => p.wireApi === "responses" && p.enabled)
                      .map((p) => (
                        <option key={p.id} value={p.id}>
                          {p.name}
                        </option>
                      ))}
              </select>
              <div className="flex flex-wrap items-center gap-3">
                <span style={{ color: "var(--muted)" }}>同步/共享：</span>
                {(
                  [
                    ["projects_sessions", "项目与会话"],
                    ["skills", "skills"],
                    ["rules", "rules"],
                    ["AGENTS.md", "AGENTS.md"],
                  ] as const
                ).map(([asset, label]) => (
                  <label
                    key={asset}
                    className="inline-flex items-center gap-1.5 cursor-pointer"
                  >
                    <input
                      type="checkbox"
                      checked={instShared.includes(asset)}
                      onChange={() => toggleSharedAsset(asset)}
                      style={{ accentColor: "var(--fg)" }}
                    />
                    <span className="font-mono-num">{label}</span>
                  </label>
                ))}
              </div>
              <div className="flex justify-end gap-2">
                <button
                  type="button"
                  className="mg-pill"
                  onClick={() => setShowAddInstance(false)}
                >
                  取消
                </button>
                <button
                  type="button"
                  className="mg-pill mg-pill-primary px-4"
                  onClick={handleCreateInstance}
                >
                  创建实例
                </button>
              </div>
            </div>
          )}

          <div
            className={`mg-group ${
              instances.length === 0 ? "flex-1 flex flex-col" : ""
            }`}
          >
            {instances.length === 0 ? (
              <EmptyState
                icon={<Layers size={18} />}
                title="还没有独立实例"
                description="为不同官方账号或中转站分配隔离的 CODEX_HOME，实现多个窗口与终端并行互不干扰。"
                action={
                  <button
                    type="button"
                    className="mg-pill mg-pill-primary px-3.5"
                    onClick={() => openCreateInstanceForm()}
                  >
                    <Plus size={14} />
                    新建独立实例
                  </button>
                }
              />
            ) : (
              instances.map((inst) => {
                const busy = busyInstId === inst.id;
                const targetDisplay =
                  inst.bindMode === "official_account"
                    ? maskEmail(inst.bindTargetLabel, masked)
                    : inst.bindTargetLabel;
                return (
                  <div key={inst.id} className="mg-row">
                    <div className="mg-row-head px-4 py-3 flex flex-wrap sm:flex-nowrap items-center justify-between gap-3 text-xs">
                      <div className="flex items-center gap-3 min-w-0 flex-1">
                        <span
                          className={inst.running ? "dot-live" : "dot-idle"}
                        />
                        <div className="min-w-0">
                          <div className="flex flex-wrap items-center gap-2">
                            <span className="text-sm font-medium truncate">
                              {inst.name}
                            </span>
                            <span style={{ color: "var(--muted)" }}>
                              {inst.bindMode === "official_account"
                                ? "官方直连"
                                : "中转直连"}{" "}
                              · {targetDisplay}
                            </span>
                          </div>
                          <div
                            className="font-mono-num truncate mt-0.5"
                            style={{ color: "var(--muted)" }}
                          >
                            {inst.running && inst.pid
                              ? `运行中 (PID ${inst.pid}) · `
                              : ""}
                            共享{" "}
                            {inst.sharedAssets
                              .map((a) => (a === "projects_sessions" ? "项目与会话" : a))
                              .join(", ") || "无"}
                          </div>
                        </div>
                      </div>
                      <div className="flex items-center gap-1 shrink-0">
                        <button
                          type="button"
                          disabled={busy || inst.running}
                          className="mg-icon-btn"
                          title={
                            inst.running
                              ? "请先停止实例再同步主 Codex 的项目与会话"
                              : "从主 Codex 同步项目与会话"
                          }
                          onClick={() => handleSyncInstanceWorkspace(inst)}
                        >
                          <RefreshCw size={13} className={busy ? "animate-spin" : ""} />
                        </button>
                        <button
                          type="button"
                          className="mg-pill"
                          onClick={() => copyCommand(inst.cliCommand)}
                        >
                          <Copy size={12} />
                          复制 CLI
                        </button>
                        {inst.running ? (
                          <button
                            type="button"
                            disabled={busy}
                            className="mg-pill"
                            onClick={() => handleStopInstance(inst)}
                          >
                            <Square size={12} />
                            停止
                          </button>
                        ) : (
                          <button
                            type="button"
                            disabled={busy}
                            className="mg-pill mg-pill-primary"
                            onClick={() => handleLaunchInstance(inst)}
                          >
                            <Play size={12} />
                            {busy ? "启动中…" : "启动"}
                          </button>
                        )}
                        <button
                          type="button"
                          className="mg-icon-btn"
                          title="删除实例"
                          onClick={() => handleDeleteInstance(inst)}
                        >
                          <Trash2 size={14} />
                        </button>
                      </div>
                    </div>
                  </div>
                );
              })
            )}
          </div>
        </>
      )}

      {sub === "warmup" && (
        <AutomationView
          probe={probe}
          settings={settings}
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
    </div>
  );
}
