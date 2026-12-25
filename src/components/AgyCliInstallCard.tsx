import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { Copy, Download, ExternalLink, RefreshCw, X } from "lucide-react";
import { api } from "../lib/api";
import type { AgyCliStatus } from "../types/domain";

function formatBytes(bytes: number): string {
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  return `${bytes} B`;
}

function isBusyPhase(phase: string | undefined): boolean {
  return (
    phase === "checking" ||
    phase === "downloading" ||
    phase === "verifying" ||
    phase === "installing"
  );
}

function phaseLabel(status: AgyCliStatus): string {
  switch (status.phase) {
    case "checking":
      return "正在获取官方 agy CLI 最新版本…";
    case "downloading":
      return status.targetVersion
        ? `正在下载官方 agy v${status.targetVersion}…`
        : "正在下载官方 agy CLI…";
    case "verifying":
      return "正在校验 SHA-512…";
    case "installing":
      return "正在安装并验证可执行文件…";
    default:
      return "";
  }
}

export function useAgyCliStatus(
  onNotify: (msg: string) => void,
  onInstalled?: (next: AgyCliStatus) => void,
) {
  const [status, setStatus] = useState<AgyCliStatus | null>(null);
  const [probing, setProbing] = useState(false);
  const wasBusyRef = useRef(false);
  const onNotifyRef = useRef(onNotify);
  const onInstalledRef = useRef(onInstalled);

  useEffect(() => {
    onNotifyRef.current = onNotify;
    onInstalledRef.current = onInstalled;
  }, [onNotify, onInstalled]);

  const refresh = useCallback(async (force = false, silent = true) => {
    setProbing(true);
    try {
      const next = await api.getAgyCliStatus(force);
      setStatus(next);
      if (!silent) {
        onNotifyRef.current(
          next.installed
            ? `已检测到官方 agy CLI${next.version ? ` v${next.version}` : ""}`
            : "尚未检测到官方 agy CLI",
        );
      }
    } catch (err) {
      if (!silent) onNotifyRef.current(String(err));
    } finally {
      setProbing(false);
    }
  }, []);

  useEffect(() => {
    void refresh(false, true);
  }, [refresh]);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void listen<AgyCliStatus>("switchyard://agy-cli-install-status", (ev) => {
      if (disposed) return;
      const next = ev.payload;
      const busyNow = isBusyPhase(next.phase);
      if (wasBusyRef.current && !busyNow) {
        if (next.phase === "installed" && next.installed) {
          onNotifyRef.current(
            `已安装官方 agy CLI${next.version ? ` v${next.version}` : ""}，现在可以刷新额度`,
          );
          onInstalledRef.current?.(next);
        } else if (next.phase === "failed" && next.error) {
          onNotifyRef.current(next.error);
        } else if (next.phase === "cancelled") {
          onNotifyRef.current("已取消安装官方 agy CLI");
        }
      }
      wasBusyRef.current = busyNow;
      setStatus(next);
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

  const startInstall = useCallback(async () => {
    try {
      wasBusyRef.current = true;
      const next = await api.startAgyCliInstall();
      wasBusyRef.current = isBusyPhase(next.phase);
      setStatus(next);
      if (next.installed) {
        onNotifyRef.current(
          `已检测到官方 agy CLI${next.version ? ` v${next.version}` : ""}`,
        );
        onInstalledRef.current?.(next);
      }
    } catch (err) {
      wasBusyRef.current = false;
      onNotifyRef.current(String(err));
    }
  }, []);

  const cancelInstall = useCallback(async () => {
    try {
      const next = await api.cancelAgyCliInstall();
      wasBusyRef.current = isBusyPhase(next.phase);
      setStatus(next);
    } catch (err) {
      onNotifyRef.current(String(err));
    }
  }, []);

  const copyInstallCommand = useCallback((cmd: string) => {
    void navigator.clipboard.writeText(cmd);
    onNotifyRef.current("已复制官方 agy CLI 安装命令");
  }, []);

  return {
    status,
    probing,
    busy: isBusyPhase(status?.phase),
    refresh,
    startInstall,
    cancelInstall,
    copyInstallCommand,
  };
}

function ProgressRow({ status }: { status: AgyCliStatus }) {
  return (
    <div className="mg-row px-4 py-2.5 space-y-1.5">
      <div className="flex items-center justify-between gap-2 font-mono-num">
        <span style={{ color: "var(--fg-2)" }}>{phaseLabel(status)}</span>
        <span style={{ color: "var(--muted)" }}>
          {status.phase === "downloading" ? (
            <>
              {formatBytes(status.receivedBytes)}
              {status.totalBytes ? ` / ${formatBytes(status.totalBytes)}` : ""}
              {status.percent !== null ? ` · ${status.percent}%` : ""}
            </>
          ) : status.percent !== null ? (
            `${status.percent}%`
          ) : (
            ""
          )}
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
            width: `${status.percent ?? (status.phase === "checking" ? 12 : 100)}%`,
            background: "var(--fg)",
          }}
        />
      </div>
    </div>
  );
}

interface BannerProps {
  onNotify: (msg: string) => void;
  onInstalled?: () => void;
}

/**
 * Quiet, Magpie-aligned card rendered at the top of the Antigravity view only when
 * the official `agy` CLI is missing or currently being installed.
 */
export function AgyCliInstallBanner({ onNotify, onInstalled }: BannerProps) {
  const {
    status,
    probing,
    busy,
    refresh,
    startInstall,
    cancelInstall,
    copyInstallCommand,
  } = useAgyCliStatus(onNotify, () => onInstalled?.());

  if (!status || (status.installed && !busy)) {
    return null;
  }

  return (
    <div className="mg-group text-xs">
      <div className="mg-row px-4 py-3 flex flex-wrap items-center justify-between gap-3">
        <div className="flex items-start gap-2.5 min-w-0 flex-1">
          <span className="dot-warn mt-1.5" />
          <div className="min-w-0">
            <div className="text-sm font-medium">需要安装官方 agy CLI 以刷新额度</div>
            <div
              className="mt-0.5 leading-relaxed"
              style={{
                color:
                  status.phase === "failed" && status.error
                    ? "var(--red)"
                    : "var(--muted)",
              }}
            >
              {status.phase === "failed" && status.error
                ? status.error
                : "Switchyard 通过官方 agy CLI 安全查询 Gemini / Claude 额度，可直接一键安装并校验 SHA-512"}
            </div>
          </div>
        </div>

        <div className="flex items-center gap-1.5 shrink-0">
          {busy ? (
            <button
              type="button"
              className="mg-pill"
              onClick={() => void cancelInstall()}
            >
              <X size={12} />
              取消
            </button>
          ) : (
            <>
              {status.supported && (
                <button
                  type="button"
                  className="mg-pill mg-pill-primary"
                  onClick={() => void startInstall()}
                >
                  <Download size={12} />
                  {status.phase === "failed" ? "重试安装" : "一键安装"}
                </button>
              )}
              <button
                type="button"
                className="mg-pill"
                title={status.installCommand}
                onClick={() => copyInstallCommand(status.installCommand)}
              >
                <Copy size={12} />
                复制命令
              </button>
              <button
                type="button"
                disabled={probing}
                className="mg-icon-btn"
                title="重新检测本机 agy CLI"
                onClick={() => void refresh(true, false)}
              >
                <RefreshCw
                  size={13}
                  className={probing ? "animate-spin" : ""}
                />
              </button>
              <button
                type="button"
                className="mg-icon-btn"
                title="打开官方 agy CLI 安装说明"
                onClick={() => void api.openExternalUrl(status.guideUrl)}
              >
                <ExternalLink size={13} />
              </button>
            </>
          )}
        </div>
      </div>

      {busy && <ProgressRow status={status} />}
    </div>
  );
}

interface SettingsRowProps {
  fallbackInstalled: boolean;
  fallbackPath: string | null;
  onNotify: (msg: string) => void;
  onInstalled?: () => void;
}

/**
 * Inline row inside Settings -> General -> Detected Local Clients for `agy` CLI.
 */
export function AgyCliSettingsRow({
  fallbackInstalled,
  fallbackPath,
  onNotify,
  onInstalled,
}: SettingsRowProps) {
  const {
    status,
    probing,
    busy,
    refresh,
    startInstall,
    cancelInstall,
    copyInstallCommand,
  } = useAgyCliStatus(onNotify, () => onInstalled?.());

  const installed = status ? status.installed : fallbackInstalled;
  const resolvedPath = status?.path ?? fallbackPath;

  return (
    <>
      <div className="mg-row px-4 py-3 flex items-center justify-between gap-4">
        <div className="flex items-center gap-2.5 min-w-0">
          <span
            className={
              installed ? "dot-live" : busy ? "dot-warn" : "dot-idle"
            }
          />
          <div className="min-w-0">
            <div className="flex items-center gap-2">
              <span className="text-sm font-medium">Antigravity CLI (agy)</span>
              {status?.version && (
                <span
                  className="font-mono-num text-[11px] px-1.5 py-0.5 rounded"
                  style={{ background: "var(--pill)", color: "var(--muted)" }}
                >
                  v{status.version}
                </span>
              )}
            </div>
            <div
              className="font-mono-num truncate mt-0.5"
              style={{
                color:
                  status?.phase === "failed" && status.error
                    ? "var(--red)"
                    : "var(--muted)",
              }}
            >
              {status?.phase === "failed" && status.error
                ? status.error
                : resolvedPath
                  ? resolvedPath
                  : "未检测到（刷新 Antigravity 额度所需）"}
            </div>
          </div>
        </div>

        <div className="flex items-center gap-1.5 shrink-0">
          {busy ? (
            <button
              type="button"
              className="mg-pill"
              onClick={() => void cancelInstall()}
            >
              <X size={12} />
              取消
            </button>
          ) : installed ? (
            <>
              <span style={{ color: "var(--muted)" }}>已安装</span>
              <button
                type="button"
                disabled={probing}
                className="mg-icon-btn"
                title="重新检测 agy CLI"
                onClick={() => void refresh(true, false)}
              >
                <RefreshCw
                  size={12.5}
                  className={probing ? "animate-spin" : ""}
                />
              </button>
            </>
          ) : (
            <>
              {status?.supported !== false && (
                <button
                  type="button"
                  className="mg-pill mg-pill-primary"
                  onClick={() => void startInstall()}
                >
                  <Download size={12} />
                  一键安装
                </button>
              )}
              {status && (
                <button
                  type="button"
                  className="mg-pill"
                  title={status.installCommand}
                  onClick={() => copyInstallCommand(status.installCommand)}
                >
                  <Copy size={12} />
                  复制命令
                </button>
              )}
              <button
                type="button"
                className="mg-icon-btn"
                title="打开官方 agy CLI 安装说明"
                onClick={() =>
                  void api.openExternalUrl(
                    status?.guideUrl ??
                      "https://antigravity.google/download#antigravity-cli",
                  )
                }
              >
                <ExternalLink size={12.5} />
              </button>
            </>
          )}
        </div>
      </div>

      {status && busy && <ProgressRow status={status} />}
    </>
  );
}
