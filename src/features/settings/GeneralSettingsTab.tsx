import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { Download, ExternalLink, RefreshCw } from "lucide-react";
import { api } from "../../lib/api";
import { formatBytes } from "../../lib/format";
import type {
  AppSettings,
  EnvironmentProbe,
  UpdateCheckResult,
  UpdateProgressEvent,
} from "../../types/domain";
import { AgyCliSettingsRow } from "../antigravity/AgyCliSettingsRow";

interface Props {
  probe: EnvironmentProbe;
  settings: AppSettings;
  appVersion: string;
  updateInfo: UpdateCheckResult | null;
  onUpdateInfoChange: (next: UpdateCheckResult | null) => void;
  onUpdateSettings: (patch: Partial<AppSettings>) => void;
  onRefreshAll: () => void;
  onRefreshLogs: () => void;
  onNotify: (msg: string) => void;
}

export function GeneralSettingsTab({
  probe,
  settings,
  appVersion,
  updateInfo,
  onUpdateInfoChange,
  onUpdateSettings,
  onRefreshAll,
  onRefreshLogs,
  onNotify,
}: Props) {
  const [checkingUpdate, setCheckingUpdate] = useState(false);
  const [installingUpdate, setInstallingUpdate] = useState(false);
  const [updateProgress, setUpdateProgress] =
    useState<UpdateProgressEvent | null>(null);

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

  return (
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
                  background: "color-mix(in srgb, var(--fg) 10%, transparent)",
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
                <span
                  className="font-medium"
                  style={{ color: "var(--fg-2)" }}
                >
                  v{updateInfo.latestVersion} 更新内容
                </span>
                <button
                  type="button"
                  className="inline-flex items-center gap-1 hover:underline"
                  style={{ color: "var(--muted)" }}
                  onClick={() =>
                    void api.openExternalUrl(updateInfo.releaseUrl)
                  }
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
              <div className="text-sm font-medium">
                复制密码 / 2FA 后自动清空剪贴板
              </div>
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
              <span
                className={
                  probe.codexAppInstalled || probe.codexHomeExists
                    ? "dot-live"
                    : "dot-idle"
                }
              />
              <div className="min-w-0">
                <div className="flex items-center gap-2">
                  <span className="text-sm font-medium">Codex</span>
                  {probe.codexCliVersion && (
                    <span
                      className="font-mono-num text-[11px] px-1.5 py-0.5 rounded"
                      style={{
                        background: "var(--pill)",
                        color: "var(--muted)",
                      }}
                    >
                      {probe.codexCliVersion}
                    </span>
                  )}
                </div>
                <div
                  className="font-mono-num truncate mt-0.5"
                  style={{ color: "var(--muted)" }}
                >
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
                  onClick={() =>
                    void api.openExternalUrl("https://openai.com/codex")
                  }
                >
                  <ExternalLink size={12.5} />
                </button>
              )}
            </div>
          </div>

          <div className="mg-row px-4 py-3 flex items-center justify-between gap-4">
            <div className="flex items-center gap-2.5 min-w-0">
              <span
                className={
                  probe.antigravityAppInstalled ? "dot-live" : "dot-idle"
                }
              />
              <div className="min-w-0">
                <div className="text-sm font-medium">Antigravity 桌面端</div>
                <div
                  className="font-mono-num truncate mt-0.5"
                  style={{ color: "var(--muted)" }}
                >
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
                  onClick={() =>
                    void api.openExternalUrl(
                      "https://antigravity.google/download",
                    )
                  }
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
  );
}
