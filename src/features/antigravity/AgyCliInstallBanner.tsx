import { Copy, Download, ExternalLink, RefreshCw, X } from "lucide-react";
import { api } from "../../lib/api";
import { AgyCliProgressBar } from "./AgyCliProgressBar";
import { useAgyCliStatus } from "./useAgyCliStatus";

interface Props {
  onNotify: (msg: string) => void;
  onInstalled?: () => void;
}

/**
 * Quiet, Switchyard-aligned card rendered at the top of the Antigravity view
 * only when the official `agy` CLI is missing or currently being installed.
 */
export function AgyCliInstallBanner({ onNotify, onInstalled }: Props) {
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
            <div className="text-sm font-medium">
              需要安装官方 agy CLI 以登录及刷新额度
            </div>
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
                : "Switchyard 通过官方 agy CLI 安全完成 Google 登录与 Gemini / Claude 额度查询，可直接一键安装并校验 SHA-512"}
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

      {busy && <AgyCliProgressBar status={status} />}
    </div>
  );
}
