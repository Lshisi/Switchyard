import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import {
  Archive,
  Copy,
  Download,
  ExternalLink,
  FileText,
  KeyRound,
  Link2,
  RefreshCw,
  RotateCcw,
  Save,
  Search,
  Trash2,
} from "lucide-react";
import { api } from "../lib/api";
import type {
  AppSettings,
  ConfigBackupRecord,
  EnvironmentProbe,
  ImportPreview,
  LanSyncStatus,
  OperationLogEntry,
  PairedPeerSummary,
  UpdateCheckResult,
  UpdateLanPeerPolicyRequest,
  UpdateProgressEvent,
} from "../types/domain";
import { AgyCliSettingsRow } from "./AgyCliInstallCard";
import { EmptyState } from "./EmptyState";
import { SegmentedControl } from "./SegmentedControl";

interface Props {
  probe: EnvironmentProbe;
  settings: AppSettings;
  appVersion: string;
  updateInfo: UpdateCheckResult | null;
  onUpdateInfoChange: (next: UpdateCheckResult | null) => void;
  lanSync: LanSyncStatus;
  pairedPeers: PairedPeerSummary[];
  backups: ConfigBackupRecord[];
  logs: OperationLogEntry[];
  onUpdateSettings: (patch: Partial<AppSettings>) => void;
  onLanSyncChange: (next: LanSyncStatus) => void;
  onPairedPeersChange: (next: PairedPeerSummary[]) => void;
  onBackupsChange: (next: ConfigBackupRecord[]) => void;
  onRefreshAll: () => void;
  onRefreshLogs: () => void;
  onNotify: (msg: string) => void;
}

type SettingsSub = "general" | "lan" | "import" | "backups" | "logs";

function formatBytes(bytes: number): string {
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  return `${bytes} B`;
}

export function SettingsView({
  probe,
  settings,
  appVersion,
  updateInfo,
  onUpdateInfoChange,
  lanSync,
  pairedPeers,
  backups,
  logs,
  onUpdateSettings,
  onLanSyncChange,
  onPairedPeersChange,
  onBackupsChange,
  onRefreshAll,
  onRefreshLogs,
  onNotify,
}: Props) {
  const [sub, setSub] = useState<SettingsSub>("general");
  const [busy, setBusy] = useState(false);

  // Version update state
  const [checkingUpdate, setCheckingUpdate] = useState(false);
  const [installingUpdate, setInstallingUpdate] = useState(false);
  const [updateProgress, setUpdateProgress] = useState<UpdateProgressEvent | null>(
    null,
  );

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void listen<UpdateProgressEvent>("switchyard://update-progress", (ev) => {
      if (!disposed) setUpdateProgress(ev.payload);
    })
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      })
      .catch(() => {});
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  const handleCheckUpdates = async () => {
    setCheckingUpdate(true);
    try {
      const res = await api.checkForUpdates();
      onUpdateInfoChange(res);
      if (res.hasUpdate) {
        onNotify(`发现新版本 v${res.latestVersion}`);
      } else {
        onNotify(res.statusMessage ?? `当前已是最新版本 v${res.currentVersion}`);
      }
    } catch (err) {
      onNotify(String(err));
    } finally {
      setCheckingUpdate(false);
    }
  };

  const handleDownloadUpdate = async () => {
    if (!updateInfo) return;
    if (!updateInfo.assetUrl || !updateInfo.assetName) {
      await api.openExternalUrl(updateInfo.releaseUrl);
      return;
    }
    setInstallingUpdate(true);
    setUpdateProgress({
      stage: "downloading",
      downloadedBytes: 0,
      totalBytes: updateInfo.assetSize,
      percent: 0,
    });
    try {
      const outcome = await api.downloadAndInstallUpdate(
        updateInfo.assetUrl,
        updateInfo.assetName,
        updateInfo.checksumUrl,
      );
      onRefreshLogs();
      onNotify(outcome.message);
    } catch (err) {
      setUpdateProgress(null);
      onNotify(String(err));
    } finally {
      setInstallingUpdate(false);
    }
  };

  // LAN sync state
  const [lanBusy, setLanBusy] = useState(false);
  const [refreshingLanAddr, setRefreshingLanAddr] = useState(false);
  const [pairAddr, setPairAddr] = useState("");
  const [pairCode, setPairCode] = useState("");
  const [syncingPeerId, setSyncingPeerId] = useState<string | null>(null);
  const [editingPeerAddr, setEditingPeerAddr] = useState<Record<string, string>>({});
  const [editingPeerId, setEditingPeerId] = useState<string | null>(null);

  const handleRefreshLanStatus = async (silent = false) => {
    setRefreshingLanAddr(true);
    try {
      const next = await api.getLanSyncStatus();
      onLanSyncChange(next);
      if (!silent) {
        onNotify(`已刷新本机局域网地址 (${next.localAddress}:${next.port})`);
      }
    } catch (err) {
      if (!silent) onNotify(String(err));
    } finally {
      setRefreshingLanAddr(false);
    }
  };

  // Import state
  const [importSource, setImportSource] = useState<"magpie" | "cockpit_tools">("magpie");
  const [importPath, setImportPath] = useState("");
  const [preview, setPreview] = useState<ImportPreview | null>(null);
  const [importing, setImporting] = useState(false);

  const handleToggleLanServer = async () => {
    setLanBusy(true);
    try {
      const next = await api.toggleLanSyncServer(!lanSync.running);
      onLanSyncChange(next);
      onNotify(next.running ? `已开启局域网共享 (${next.localAddress}:${next.port})` : "已关闭局域网共享");
    } catch (err) {
      onNotify(String(err));
    } finally {
      setLanBusy(false);
    }
  };

  const handleGeneratePairCode = async () => {
    setLanBusy(true);
    try {
      const next = await api.generateLanPairingCode();
      onLanSyncChange(next);
      onNotify("已生成 6 位配对码，5 分钟内有效");
    } catch (err) {
      onNotify(String(err));
    } finally {
      setLanBusy(false);
    }
  };

  const handlePairPeer = async () => {
    if (!pairAddr.trim() || !pairCode.trim()) return;
    setLanBusy(true);
    try {
      const peers = await api.pairLanPeer(pairAddr, pairCode);
      onPairedPeersChange(peers);
      setPairAddr("");
      setPairCode("");
      onRefreshLogs();
      onNotify("局域网设备配对成功");
    } catch (err) {
      onNotify(String(err));
    } finally {
      setLanBusy(false);
    }
  };

  const handleSyncPeer = async (peer: PairedPeerSummary) => {
    setSyncingPeerId(peer.deviceId);
    try {
      const report = await api.syncWithLanPeer(peer.deviceId);
      onRefreshAll();
      onNotify(
        `已与 ${report.peerName} 同步：+${report.importedProviders} 中转、+${report.importedAccounts} 账号、${report.updatedNotes} 备注${
          report.updatedCodexOauth > 0 ? `、${report.updatedCodexOauth} Codex 登录态` : ""
        }`,
      );
    } catch (err) {
      onNotify(String(err));
    } finally {
      setSyncingPeerId(null);
    }
  };

  const handleUpdatePeerPolicy = async (req: UpdateLanPeerPolicyRequest) => {
    try {
      const peers = await api.updateLanPeerPolicy(req);
      onPairedPeersChange(peers);
      if (req.lastAddr !== undefined) {
        setEditingPeerId(null);
        onNotify("已更新设备地址");
      }
    } catch (err) {
      onNotify(String(err));
    }
  };

  const handleRemovePeer = async (peer: PairedPeerSummary) => {
    try {
      const peers = await api.removeLanPeer(peer.deviceId);
      onPairedPeersChange(peers);
      onRefreshLogs();
      onNotify(`已移除设备 ${peer.deviceName}`);
    } catch (err) {
      onNotify(String(err));
    }
  };

  const handleSuggestPath = async (src: "magpie" | "cockpit_tools") => {
    setImportSource(src);
    setPreview(null);
    try {
      const dir = await api.suggestImportDir(src);
      setImportPath(dir);
    } catch {
      // ignore
    }
  };

  const handlePreviewImport = async () => {
    let targetPath = importPath.trim();
    if (!targetPath) {
      targetPath = await api.suggestImportDir(importSource);
      setImportPath(targetPath);
    }
    setImporting(true);
    try {
      const res = await api.previewExternalImport(importSource, targetPath);
      setPreview(res);
      onNotify(
        `扫描完成：新增 ${res.addCount}、更新 ${res.updateCount}、跳过 ${res.skipCount}、无法读取 ${res.unreadableCount}`,
      );
    } catch (err) {
      setPreview(null);
      onNotify(String(err));
    } finally {
      setImporting(false);
    }
  };

  const handleCommitImport = async () => {
    if (!preview) return;
    setImporting(true);
    try {
      const res = await api.commitExternalImport(importSource, preview.sourceDir);
      setPreview(null);
      onRefreshAll();
      onNotify(
        `导入完成：${res.importedAccounts} 账号、${res.importedProviders} 中转站、${res.importedModels} 模型`,
      );
    } catch (err) {
      onNotify(String(err));
    } finally {
      setImporting(false);
    }
  };

  const handleSnapshot = async () => {
    setBusy(true);
    try {
      const record = await api.snapshotCodexConfig("手动备份 Codex 配置");
      onBackupsChange([record, ...backups]);
      onRefreshLogs();
      onNotify("已备份当前 Codex 配置");
    } catch (err) {
      onNotify(`备份失败: ${String(err)}`);
    } finally {
      setBusy(false);
    }
  };

  const handleRestore = async (backup: ConfigBackupRecord) => {
    setBusy(true);
    try {
      const updated = await api.restoreBackup(backup.id);
      onBackupsChange(updated);
      onRefreshLogs();
      onNotify("已恢复配置备份");
    } catch (err) {
      onNotify(`恢复失败: ${String(err)}`);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="flex-1 flex flex-col gap-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <SegmentedControl
          value={sub}
          onChange={(next) => {
            setSub(next);
            if (next === "import" && !importPath) {
              void handleSuggestPath(importSource);
            }
            if (next === "lan") {
              void handleRefreshLanStatus(true);
            }
          }}
          options={[
            { value: "general", label: "通用" },
            { value: "lan", label: "局域网", count: pairedPeers.length },
            { value: "import", label: "导入迁移" },
            { value: "backups", label: "配置备份", count: backups.length },
            { value: "logs", label: "日志", count: logs.length },
          ]}
        />
        {sub === "backups" && (
          <button
            type="button"
            disabled={busy || !probe.codexConfigExists}
            className="mg-pill"
            onClick={handleSnapshot}
          >
            <Save size={13} />
            立即备份
          </button>
        )}
      </div>

      {sub === "general" && (
        <div className="space-y-4">
          <div className="space-y-1.5">
            <div className="px-1 section-label">版本与更新</div>
            <div className="mg-group text-xs">
              <div className="mg-row px-4 py-3 flex items-center justify-between gap-4">
                <div className="min-w-0">
                  <div className="flex items-center gap-2">
                    <span className="text-sm font-medium">Switchyard</span>
                    <span
                      className="font-mono-num text-[11px] px-1.5 py-0.5 rounded"
                      style={{ background: "var(--pill)", color: "var(--muted)" }}
                    >
                      v{appVersion}
                    </span>
                    {updateInfo?.hasUpdate && (
                      <span
                        className="font-mono-num text-[11px] px-1.5 py-0.5 rounded font-medium"
                        style={{ background: "var(--fg)", color: "var(--bg)" }}
                      >
                        新版本 v{updateInfo.latestVersion}
                      </span>
                    )}
                  </div>
                  <div className="mt-0.5" style={{ color: "var(--muted)" }}>
                    {updateInfo?.hasUpdate
                      ? updateInfo.canSelfReplace
                        ? "支持应用内下载、SHA-256 校验并自动替换重启"
                        : "已匹配当前系统安装包，点击即可下载安装"
                      : updateInfo?.statusMessage ??
                        "通过 GitHub Releases 检查更新，默认后台静默检查"}
                  </div>
                </div>
                <div className="flex items-center gap-1.5 shrink-0">
                  {updateInfo?.hasUpdate && (
                    <button
                      type="button"
                      disabled={installingUpdate}
                      className="mg-pill mg-pill-primary"
                      onClick={() => void handleDownloadUpdate()}
                    >
                      <Download size={12} />
                      {installingUpdate
                        ? "更新中…"
                        : updateInfo.canSelfReplace
                          ? "下载并自动更新"
                          : "下载安装包"}
                    </button>
                  )}
                  <button
                    type="button"
                    disabled={checkingUpdate || installingUpdate}
                    className="mg-pill"
                    onClick={() => void handleCheckUpdates()}
                  >
                    <RefreshCw
                      size={12}
                      className={checkingUpdate ? "animate-spin" : ""}
                    />
                    {checkingUpdate ? "检查中…" : "检查更新"}
                  </button>
                </div>
              </div>

              {updateProgress && installingUpdate && (
                <div className="mg-row px-4 py-2.5 space-y-1.5">
                  <div className="flex items-center justify-between font-mono-num">
                    <span style={{ color: "var(--fg-2)" }}>
                      {updateProgress.stage === "verifying"
                        ? "正在校验 SHA-256…"
                        : updateProgress.stage === "installing"
                          ? "正在应用更新…"
                          : "正在下载安装包…"}
                    </span>
                    <span style={{ color: "var(--muted)" }}>
                      {formatBytes(updateProgress.downloadedBytes)}
                      {updateProgress.totalBytes
                        ? ` / ${formatBytes(updateProgress.totalBytes)}`
                        : ""}
                      {updateProgress.percent !== null
                        ? ` · ${updateProgress.percent}%`
                        : ""}
                    </span>
                  </div>
                  <div
                    className="h-[4px] rounded-full overflow-hidden"
                    style={{
                      background:
                        "color-mix(in srgb, var(--fg) 10%, transparent)",
                    }}
                  >
                    <div
                      className="h-full rounded-full transition-all duration-200"
                      style={{
                        width: `${updateProgress.percent ?? 100}%`,
                        background: "var(--fg)",
                      }}
                    />
                  </div>
                </div>
              )}

              {updateInfo?.hasUpdate && (
                <div className="mg-row px-4 py-2.5 space-y-1.5">
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-medium" style={{ color: "var(--fg-2)" }}>
                      v{updateInfo.latestVersion} 更新内容
                    </span>
                    <button
                      type="button"
                      className="inline-flex items-center gap-1 hover:underline"
                      style={{ color: "var(--muted)" }}
                      onClick={() => void api.openExternalUrl(updateInfo.releaseUrl)}
                    >
                      GitHub Release
                      <ExternalLink size={11} />
                    </button>
                  </div>
                  {updateInfo.releaseNotes && (
                    <pre
                      className="m-0 max-h-24 overflow-y-auto whitespace-pre-wrap font-sans text-[11.5px] leading-relaxed"
                      style={{ color: "var(--muted)" }}
                    >
                      {updateInfo.releaseNotes}
                    </pre>
                  )}
                </div>
              )}

              <div className="mg-row px-4 py-3 flex items-center justify-between gap-4">
                <div>
                  <div className="text-sm font-medium">启动时自动检查更新</div>
                  <div className="mt-0.5" style={{ color: "var(--muted)" }}>
                    仅在发现新版本时于顶栏轻提示，不打断使用
                  </div>
                </div>
                <button
                  type="button"
                  className={`mg-switch ${settings.autoCheckUpdates ? "on" : ""}`}
                  onClick={() =>
                    onUpdateSettings({
                      autoCheckUpdates: !settings.autoCheckUpdates,
                    })
                  }
                  aria-label="启动时自动检查更新"
                />
              </div>
            </div>
          </div>

          <div className="space-y-1.5">
            <div className="px-1 section-label">常规行为</div>
            <div className="mg-group text-xs">
              <div className="mg-row px-4 py-3 flex items-center justify-between gap-4">
                <div>
                  <div className="text-sm font-medium">关闭窗口时保留在菜单栏</div>
                  <div className="mt-0.5" style={{ color: "var(--muted)" }}>
                    保持后台定时刷新额度与自动预热
                  </div>
                </div>
                <button
                  type="button"
                  className={`mg-switch ${settings.closeToTray ? "on" : ""}`}
                  onClick={() =>
                    onUpdateSettings({ closeToTray: !settings.closeToTray })
                  }
                  aria-label="关闭窗口保留在菜单栏"
                />
              </div>

              <div className="mg-row px-4 py-3 flex items-center justify-between gap-4">
                <div>
                  <div className="text-sm font-medium">复制密码 / 2FA 后自动清空剪贴板</div>
                  <div className="mt-0.5" style={{ color: "var(--muted)" }}>
                    降低敏感信息留在剪贴板历史中的风险
                  </div>
                </div>
                <select
                  value={settings.clipboardClearSeconds}
                  onChange={(e) =>
                    onUpdateSettings({
                      clipboardClearSeconds: Number(e.target.value),
                    })
                  }
                  className="mg-select"
                >
                  <option value={15}>15 秒后清空</option>
                  <option value={30}>30 秒后清空</option>
                  <option value={60}>60 秒后清空</option>
                  <option value={0}>关闭</option>
                </select>
              </div>
            </div>
          </div>

          <div className="space-y-1.5">
            <div className="px-1 section-label">已检测到的本机客户端</div>
            <div className="mg-group text-xs">
              <div className="mg-row px-4 py-3 flex items-center justify-between gap-4">
                <div className="flex items-center gap-2.5 min-w-0">
                  <span className={probe.codexAppInstalled || probe.codexHomeExists ? "dot-live" : "dot-idle"} />
                  <div className="min-w-0">
                    <div className="flex items-center gap-2">
                      <span className="text-sm font-medium">Codex</span>
                      {probe.codexCliVersion && (
                        <span
                          className="font-mono-num text-[11px] px-1.5 py-0.5 rounded"
                          style={{ background: "var(--pill)", color: "var(--muted)" }}
                        >
                          {probe.codexCliVersion}
                        </span>
                      )}
                    </div>
                    <div className="font-mono-num truncate mt-0.5" style={{ color: "var(--muted)" }}>
                      {probe.codexHomeDir}
                    </div>
                  </div>
                </div>
                <div className="flex items-center gap-1.5 shrink-0">
                  <span style={{ color: "var(--muted)" }}>
                    {probe.codexAppInstalled || probe.codexCliVersion
                      ? "已安装"
                      : probe.codexHomeExists
                        ? "仅配置目录"
                        : "未检测到"}
                  </span>
                  {!probe.codexAppInstalled && !probe.codexCliVersion && (
                    <button
                      type="button"
                      className="mg-icon-btn"
                      title="打开 Codex 官方下载页（查额度无需安装 CLI）"
                      onClick={() => void api.openExternalUrl("https://openai.com/codex")}
                    >
                      <ExternalLink size={12.5} />
                    </button>
                  )}
                </div>
              </div>

              <div className="mg-row px-4 py-3 flex items-center justify-between gap-4">
                <div className="flex items-center gap-2.5 min-w-0">
                  <span className={probe.antigravityAppInstalled ? "dot-live" : "dot-idle"} />
                  <div className="min-w-0">
                    <div className="text-sm font-medium">Antigravity 桌面端</div>
                    <div className="font-mono-num truncate mt-0.5" style={{ color: "var(--muted)" }}>
                      {probe.antigravityDataDir}
                    </div>
                  </div>
                </div>
                <div className="flex items-center gap-1.5 shrink-0">
                  <span style={{ color: "var(--muted)" }}>
                    {probe.antigravityAppInstalled ? "已安装" : "未检测到"}
                  </span>
                  {!probe.antigravityAppInstalled && (
                    <button
                      type="button"
                      className="mg-icon-btn"
                      title="打开 Antigravity 官方下载页"
                      onClick={() => void api.openExternalUrl("https://antigravity.google/download")}
                    >
                      <ExternalLink size={12.5} />
                    </button>
                  )}
                </div>
              </div>

              <AgyCliSettingsRow
                fallbackInstalled={probe.agyCliInstalled}
                fallbackPath={probe.agyCliPath}
                onNotify={onNotify}
                onInstalled={() => {
                  onRefreshLogs();
                  onRefreshAll();
                }}
              />
            </div>
          </div>
        </div>
      )}

      {sub === "lan" && (
        <div className="space-y-4 text-xs">
          <div className="space-y-1.5">
            <div className="px-1 section-label">本机局域网共享</div>
            <div className="mg-group">
              <div className="mg-row px-4 py-3 flex items-center justify-between gap-4">
                <div className="min-w-0">
                  <div className="flex items-center gap-2">
                    <span className={lanSync.running ? "dot-live" : "dot-idle"} />
                    <span className="text-sm font-medium">允许局域网设备连接本机</span>
                  </div>
                  <div className="font-mono-num mt-0.5 flex flex-wrap items-center gap-2" style={{ color: "var(--muted)" }}>
                    <span>
                      {lanSync.localAddress}:{lanSync.port}
                    </span>
                    <button
                      type="button"
                      className="inline-flex items-center gap-1 hover:underline"
                      style={{ color: "var(--accent)" }}
                      onClick={() => {
                        void navigator.clipboard.writeText(
                          `${lanSync.localAddress}:${lanSync.port}`,
                        );
                        onNotify("已复制本机局域网地址");
                      }}
                    >
                      <Copy size={11} />
                      复制地址
                    </button>
                    <button
                      type="button"
                      disabled={refreshingLanAddr}
                      className="inline-flex items-center gap-1 hover:underline"
                      style={{ color: "var(--muted)" }}
                      onClick={() => void handleRefreshLanStatus(false)}
                    >
                      <RefreshCw
                        size={11}
                        className={refreshingLanAddr ? "animate-spin" : ""}
                      />
                      刷新
                    </button>
                  </div>
                  {(lanSync.candidateAddresses?.length ?? 0) > 1 && (
                    <div className="mt-1.5 flex flex-wrap items-center gap-1.5">
                      <span className="text-[11px]" style={{ color: "var(--muted)" }}>
                        其他可用地址:
                      </span>
                      {lanSync.candidateAddresses.slice(1, 5).map((cand) => (
                        <button
                          key={cand.address}
                          type="button"
                          className="font-mono-num text-[11px] px-2 py-0.5 rounded hover:underline"
                          style={{
                            background: "var(--pill)",
                            color: "var(--fg-2)",
                          }}
                          title={`点击复制 ${cand.address}:${lanSync.port} (${cand.interfaceName})`}
                          onClick={() => {
                            void navigator.clipboard.writeText(
                              `${cand.address}:${lanSync.port}`,
                            );
                            onNotify(`已复制 ${cand.address}:${lanSync.port}`);
                          }}
                        >
                          {cand.address}
                          {cand.interfaceName ? ` · ${cand.interfaceName}` : ""}
                        </button>
                      ))}
                    </div>
                  )}
                </div>
                <button
                  type="button"
                  disabled={lanBusy}
                  className={`mg-switch ${lanSync.running ? "on" : ""}`}
                  onClick={handleToggleLanServer}
                  aria-label="允许局域网设备连接本机"
                />
              </div>

              <div className="mg-row px-4 py-3 flex flex-wrap items-center justify-between gap-3">
                <div>
                  <div className="text-sm font-medium">一次性配对码</div>
                  <div className="mt-0.5" style={{ color: "var(--muted)" }}>
                    在另一台电脑输入本机地址与 6 位配对码即可建立加密同步
                  </div>
                </div>
                <div className="flex items-center gap-2.5">
                  {lanSync.activePairingCode && (
                    <span
                      className="font-mono-num text-base font-semibold tracking-widest px-3 py-1 rounded-lg"
                      style={{ background: "var(--pill)", color: "var(--accent)" }}
                    >
                      {lanSync.activePairingCode}
                    </span>
                  )}
                  <button
                    type="button"
                    disabled={lanBusy}
                    className="mg-pill mg-pill-primary"
                    onClick={handleGeneratePairCode}
                  >
                    <KeyRound size={12} />
                    {lanSync.activePairingCode ? "刷新配对码" : "生成配对码"}
                  </button>
                </div>
              </div>
            </div>
          </div>

          <div className="space-y-1.5">
            <div className="px-1 section-label">配对新设备</div>
            <div className="mg-group p-3.5 flex flex-wrap items-center gap-2">
              <input
                value={pairAddr}
                onChange={(e) => setPairAddr(e.target.value)}
                placeholder="对方地址，如 192.168.1.10（默认端口 38420）"
                className="mg-input flex-1 min-w-[200px] px-3 py-1.5 font-mono-num"
              />
              <input
                value={pairCode}
                onChange={(e) => setPairCode(e.target.value.replace(/\D/g, "").slice(0, 6))}
                placeholder="6 位配对码"
                className="mg-input w-28 px-3 py-1.5 font-mono-num text-center tracking-widest"
              />
              <button
                type="button"
                disabled={lanBusy || !pairAddr.trim() || pairCode.length !== 6}
                className="mg-pill mg-pill-primary px-3.5 shrink-0"
                onClick={handlePairPeer}
              >
                <Link2 size={12} />
                配对
              </button>
            </div>
          </div>

          <div className="space-y-1.5">
            <div className="px-1 section-label">已配对设备</div>
            <div className="mg-group">
              {pairedPeers.length === 0 ? (
                <div className="px-4 py-6 text-center" style={{ color: "var(--muted)" }}>
                  尚未配对任何局域网设备。可在另一台电脑生成配对码后在此配对。
                </div>
              ) : (
                pairedPeers.map((peer) => {
                  const draftAddr = editingPeerAddr[peer.deviceId] ?? peer.lastAddr ?? "";
                  return (
                    <div key={peer.deviceId} className="mg-row px-4 py-3 space-y-2.5">
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div className="min-w-0">
                          <div className="flex items-center gap-2">
                            <span className="dot-live" />
                            <span className="text-sm font-medium truncate">
                              {peer.deviceName}
                            </span>
                            <span
                              className="px-1.5 py-0.5 rounded text-[11px]"
                              style={{ background: "var(--pill)", color: "var(--muted)" }}
                            >
                              {peer.os}
                            </span>
                          </div>
                          <div className="mt-0.5 font-mono-num flex flex-wrap items-center gap-1.5" style={{ color: "var(--muted)" }}>
                            <span>{peer.lastAddr ? peer.lastAddr : "未记录主动地址"}</span>
                            <button
                              type="button"
                              className="text-[11px] hover:underline"
                              style={{ color: "var(--accent)" }}
                              onClick={() => {
                                if (editingPeerId === peer.deviceId) {
                                  setEditingPeerId(null);
                                } else {
                                  setEditingPeerAddr((prev) => ({
                                    ...prev,
                                    [peer.deviceId]: peer.lastAddr ?? "",
                                  }));
                                  setEditingPeerId(peer.deviceId);
                                }
                              }}
                            >
                              {editingPeerId === peer.deviceId ? "取消" : "修改地址"}
                            </button>
                            {peer.lastSeenAt && (
                              <span>
                                · 最近同步 {new Date(peer.lastSeenAt).toLocaleTimeString()}
                              </span>
                            )}
                          </div>
                        </div>

                        <div className="flex items-center gap-1.5 shrink-0">
                          <select
                            value={peer.role}
                            onChange={(e) =>
                              void handleUpdatePeerPolicy({
                                deviceId: peer.deviceId,
                                role: e.target.value,
                              })
                            }
                            className="mg-select"
                            title="对方设备角色：若对方为主节点，本机将跳过后台定时预热以免重复触发"
                          >
                            <option value="follower">对方为从节点</option>
                            <option value="leader">对方为主节点</option>
                          </select>
                          <button
                            type="button"
                            disabled={syncingPeerId === peer.deviceId || !peer.lastAddr}
                            className="mg-pill mg-pill-primary"
                            onClick={() => void handleSyncPeer(peer)}
                          >
                            <RefreshCw
                              size={12}
                              className={syncingPeerId === peer.deviceId ? "animate-spin" : ""}
                            />
                            {syncingPeerId === peer.deviceId ? "同步中…" : "立即同步"}
                          </button>
                          <button
                            type="button"
                            className="mg-icon-btn"
                            title="移除配对设备"
                            onClick={() => void handleRemovePeer(peer)}
                          >
                            <Trash2 size={13} />
                          </button>
                        </div>
                      </div>

                      {(!peer.lastAddr || editingPeerId === peer.deviceId) && (
                        <div className="flex items-center gap-2">
                          <input
                            value={draftAddr}
                            onChange={(e) =>
                              setEditingPeerAddr((prev) => ({
                                ...prev,
                                [peer.deviceId]: e.target.value,
                              }))
                            }
                            placeholder="填写对方局域网 IP（如 192.168.1.10，默认端口 38420）"
                            className="mg-input flex-1 px-2.5 py-1 font-mono-num"
                          />
                          <button
                            type="button"
                            className="mg-pill"
                            onClick={() =>
                              void handleUpdatePeerPolicy({
                                deviceId: peer.deviceId,
                                lastAddr: draftAddr,
                              })
                            }
                          >
                            保存地址
                          </button>
                        </div>
                      )}

                      <div className="flex flex-wrap items-center gap-4 pt-0.5">
                        <label className="inline-flex items-center gap-1.5 cursor-pointer">
                          <input
                            type="checkbox"
                            checked={peer.syncProviders}
                            onChange={(e) =>
                              void handleUpdatePeerPolicy({
                                deviceId: peer.deviceId,
                                syncProviders: e.target.checked,
                              })
                            }
                          />
                          <span>中转与模型</span>
                        </label>
                        <label className="inline-flex items-center gap-1.5 cursor-pointer">
                          <input
                            type="checkbox"
                            checked={peer.syncSecretNotes}
                            onChange={(e) =>
                              void handleUpdatePeerPolicy({
                                deviceId: peer.deviceId,
                                syncSecretNotes: e.target.checked,
                              })
                            }
                          />
                          <span>密码与 2FA 备注</span>
                        </label>
                        <label className="inline-flex items-center gap-1.5 cursor-pointer">
                          <input
                            type="checkbox"
                            checked={peer.syncCodexOauth}
                            onChange={(e) =>
                              void handleUpdatePeerPolicy({
                                deviceId: peer.deviceId,
                                syncCodexOauth: e.target.checked,
                              })
                            }
                          />
                          <span>Codex 登录态</span>
                        </label>
                      </div>

                      {peer.syncCodexOauth && (
                        <div style={{ color: "var(--amber)" }}>
                          建议仅在同一网络出口的个人设备间同步 Codex 登录态；Antigravity 桌面端登录态不会跨机复制。
                        </div>
                      )}
                    </div>
                  );
                })
              )}
            </div>
          </div>
        </div>
      )}

      {sub === "import" && (
        <div className="space-y-3 text-xs">
          <div className="mg-group p-4 space-y-3">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="text-sm font-medium">从外部工具预览导入</div>
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  className={`mg-pill ${importSource === "magpie" ? "mg-pill-primary" : ""}`}
                  onClick={() => void handleSuggestPath("magpie")}
                >
                  Magpie
                </button>
                <button
                  type="button"
                  className={`mg-pill ${importSource === "cockpit_tools" ? "mg-pill-primary" : ""}`}
                  onClick={() => void handleSuggestPath("cockpit_tools")}
                >
                  Cockpit Tools
                </button>
              </div>
            </div>
            <div className="flex items-center gap-2">
              <input
                value={importPath}
                onChange={(e) => setImportPath(e.target.value)}
                placeholder="输入源应用数据目录或导出 JSON 文件路径"
                className="mg-input flex-1 min-w-0 px-3 py-2 font-mono-num"
              />
              <button
                type="button"
                disabled={importing}
                className="mg-pill mg-pill-primary px-3.5 shrink-0"
                onClick={handlePreviewImport}
              >
                <Search size={13} />
                {importing ? "扫描中…" : "扫描预览"}
              </button>
            </div>
            <p className="m-0" style={{ color: "var(--muted)" }}>
              仅只读扫描你指定的路径，预览 新增 / 更新 / 跳过 / 无法读取 清单并按唯一身份去重，绝不上传任何本地数据。
            </p>
          </div>

          {preview && (
            <div className="mg-group">
              <div className="px-4 py-2.5 flex flex-wrap items-center justify-between gap-2" style={{ borderBottom: "1px solid var(--line-2)" }}>
                <span>
                  预览结果：新增 <strong>{preview.addCount}</strong> · 更新{" "}
                  <strong>{preview.updateCount}</strong> · 跳过{" "}
                  <strong>{preview.skipCount}</strong> · 无法读取{" "}
                  <strong>{preview.unreadableCount}</strong>
                </span>
                <button
                  type="button"
                  disabled={importing || (preview.addCount === 0 && preview.updateCount === 0)}
                  className="mg-pill mg-pill-primary px-3.5"
                  onClick={handleCommitImport}
                >
                  <Download size={13} />
                  确认导入
                </button>
              </div>
              {preview.items.length === 0 ? (
                <div className="px-4 py-6 text-center" style={{ color: "var(--muted)" }}>
                  该目录下未发现可识别的账号或供应商数据
                </div>
              ) : (
                preview.items.map((item, idx) => (
                  <div
                    key={`${item.kind}-${item.name}-${idx}`}
                    className="mg-row px-4 py-2.5 flex items-center justify-between gap-3"
                  >
                    <div className="min-w-0">
                      <div className="flex items-center gap-1.5 min-w-0">
                        <span
                          className="shrink-0 px-1.5 py-0.5 rounded text-[10px]"
                          style={{ background: "var(--pill)", color: "var(--muted)" }}
                        >
                          {item.kind === "provider"
                            ? "中转站"
                            : item.kind === "unreadable"
                              ? "受加密保护"
                              : item.platform === "codex"
                                ? "Codex"
                                : "Antigravity"}
                        </span>
                        <span className="font-medium truncate">{item.name}</span>
                      </div>
                      <div className="truncate mt-0.5" style={{ color: "var(--muted)" }}>
                        {item.detail}
                      </div>
                    </div>
                    <span
                      className="shrink-0 px-2 py-0.5 rounded-md"
                      style={{
                        background: "var(--pill)",
                        color:
                          item.action === "unreadable"
                            ? "var(--amber)"
                            : item.action === "add"
                              ? "var(--green)"
                              : "var(--muted)",
                      }}
                    >
                      {item.action === "add"
                        ? "新增"
                        : item.action === "update"
                          ? "更新"
                          : item.action === "skip"
                            ? "跳过"
                            : "无法读取"}
                    </span>
                  </div>
                ))
              )}
            </div>
          )}
        </div>
      )}

      {sub === "backups" && (
        <div
          className={`mg-group text-xs ${
            backups.length === 0 ? "flex-1 flex flex-col" : ""
          }`}
        >
          {backups.length === 0 ? (
            <EmptyState
              icon={<Archive size={18} />}
              title="暂无配置备份"
              description="切换账号或应用新配置前会自动保留可恢复副本，你也可以现在手动创建一份快照。"
              action={
                probe.codexConfigExists ? (
                  <button
                    type="button"
                    disabled={busy}
                    className="mg-pill mg-pill-primary px-3.5"
                    onClick={handleSnapshot}
                  >
                    <Save size={13} />
                    立即备份当前配置
                  </button>
                ) : undefined
              }
            />
          ) : (
            backups.map((b) => (
              <div
                key={b.id}
                className="mg-row px-4 py-3 flex flex-wrap items-center justify-between gap-3"
              >
                <div className="min-w-0 flex-1">
                  <div className="text-sm font-medium truncate">{b.reason}</div>
                  <div className="font-mono-num truncate mt-0.5" style={{ color: "var(--muted)" }}>
                    {new Date(b.createdAt).toLocaleString()} · {b.beforeSha256.slice(0, 8)}
                    {b.restoredAt ? " · 已恢复" : ""}
                  </div>
                </div>
                <button
                  type="button"
                  disabled={busy}
                  className="mg-pill shrink-0"
                  onClick={() => handleRestore(b)}
                >
                  <RotateCcw size={13} />
                  恢复
                </button>
              </div>
            ))
          )}
        </div>
      )}

      {sub === "logs" && (
        <div
          className={`mg-group text-xs ${
            logs.length === 0 ? "flex-1 flex flex-col" : ""
          }`}
        >
          {logs.length === 0 ? (
            <EmptyState
              icon={<FileText size={18} />}
              title="暂无操作记录"
              description="账号切换、配置备份与恢复等操作记录会显示在这里。"
            />
          ) : (
            logs.map((log) => (
              <div
                key={log.id}
                className="mg-row px-4 py-2.5 flex flex-wrap items-center justify-between gap-2"
              >
                <div className="min-w-0">
                  <span className="font-medium">{log.triggerReason}</span>{" "}
                  <span style={{ color: "var(--muted)" }}>· {log.targetSummary}</span>
                </div>
                <span className="font-mono-num shrink-0" style={{ color: "var(--muted)" }}>
                  {new Date(log.createdAt).toLocaleTimeString()}
                </span>
              </div>
            ))
          )}
        </div>
      )}
    </div>
  );
}
