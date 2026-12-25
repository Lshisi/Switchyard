import { Copy, Download, ExternalLink, RefreshCw, X } from "lucide-react";
import { api } from "../../lib/api";
import { AgyCliProgressBar } from "./AgyCliProgressBar";
import { useAgyCliStatus } from "./useAgyCliStatus";

interface Props {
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
}: Props) {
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
            className={installed ? "dot-live" : busy ? "dot-warn" : "dot-idle"}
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
                  : "未检测到（官方登录与刷新 Antigravity 额度所需）"}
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

      {status && busy && <AgyCliProgressBar status={status} />}
    </>
  );
}
