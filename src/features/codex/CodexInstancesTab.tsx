import { Copy, Layers, Play, Plus, RefreshCw, Square, Trash2 } from "lucide-react";
import { EmptyState } from "../../components/EmptyState";
import { maskEmail } from "../../lib/format";
import type {
  AccountSummary,
  InstanceProfileSummary,
  ProviderSummary,
} from "../../types/domain";

interface Props {
  instances: InstanceProfileSummary[];
  codexAccounts: AccountSummary[];
  providers: ProviderSummary[];
  masked: boolean;
  showAddInstance: boolean;
  busyInstId: string | null;
  instName: string;
  instMode: "official_account" | "provider";
  instTargetId: string;
  instShared: string[];
  onInstNameChange: (v: string) => void;
  onInstModeChange: (v: "official_account" | "provider") => void;
  onInstTargetIdChange: (v: string) => void;
  onToggleSharedAsset: (asset: string) => void;
  onCancelCreate: () => void;
  onCreateInstance: () => void;
  onOpenCreateForm: () => void;
  onSyncWorkspace: (inst: InstanceProfileSummary) => void;
  onCopyCommand: (cmd: string) => void;
  onLaunch: (inst: InstanceProfileSummary) => void;
  onStop: (inst: InstanceProfileSummary) => void;
  onDelete: (inst: InstanceProfileSummary) => void;
}

export function CodexInstancesTab({
  instances,
  codexAccounts,
  providers,
  masked,
  showAddInstance,
  busyInstId,
  instName,
  instMode,
  instTargetId,
  instShared,
  onInstNameChange,
  onInstModeChange,
  onInstTargetIdChange,
  onToggleSharedAsset,
  onCancelCreate,
  onCreateInstance,
  onOpenCreateForm,
  onSyncWorkspace,
  onCopyCommand,
  onLaunch,
  onStop,
  onDelete,
}: Props) {
  return (
    <>
      {showAddInstance && (
        <div className="mg-group p-4 space-y-3 text-xs">
          <div className="font-medium text-sm">新建 Codex 独立运行实例</div>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
            <input
              value={instName}
              onChange={(e) => onInstNameChange(e.target.value)}
              placeholder="实例名称（如 主力官方号 / 自建中转窗）"
              className="mg-input px-3 py-2"
            />
            <select
              value={instMode}
              onChange={(e) =>
                onInstModeChange(
                  e.target.value as "official_account" | "provider",
                )
              }
              className="mg-select h-[34px]"
            >
              <option value="official_account">绑定官方账号（直连官方）</option>
              <option value="provider">绑定中转站（单中转直连）</option>
            </select>
          </div>
          <select
            value={instTargetId}
            onChange={(e) => onInstTargetIdChange(e.target.value)}
            className="mg-select w-full h-[34px]"
          >
            <option value="">请选择目标…</option>
            {instMode === "official_account"
              ? codexAccounts
                  .filter(
                    (a) =>
                      a.hasOauthCredential && a.enabled && !a.requiresReauth,
                  )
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
                  onChange={() => onToggleSharedAsset(asset)}
                  style={{ accentColor: "var(--fg)" }}
                />
                <span className="font-mono-num">{label}</span>
              </label>
            ))}
          </div>
          <div className="flex justify-end gap-2">
            <button type="button" className="mg-pill" onClick={onCancelCreate}>
              取消
            </button>
            <button
              type="button"
              className="mg-pill mg-pill-primary px-4"
              onClick={onCreateInstance}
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
                onClick={onOpenCreateForm}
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
                    <span className={inst.running ? "dot-live" : "dot-idle"} />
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
                          .map((a) =>
                            a === "projects_sessions" ? "项目与会话" : a,
                          )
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
                      onClick={() => onSyncWorkspace(inst)}
                    >
                      <RefreshCw
                        size={13}
                        className={busy ? "animate-spin" : ""}
                      />
                    </button>
                    <button
                      type="button"
                      className="mg-pill"
                      onClick={() => onCopyCommand(inst.cliCommand)}
                    >
                      <Copy size={12} />
                      复制 CLI
                    </button>
                    {inst.running ? (
                      <button
                        type="button"
                        disabled={busy}
                        className="mg-pill"
                        onClick={() => onStop(inst)}
                      >
                        <Square size={12} />
                        停止
                      </button>
                    ) : (
                      <button
                        type="button"
                        disabled={busy}
                        className="mg-pill mg-pill-primary"
                        onClick={() => onLaunch(inst)}
                      >
                        <Play size={12} />
                        {busy ? "启动中…" : "启动"}
                      </button>
                    )}
                    <button
                      type="button"
                      className="mg-icon-btn"
                      title="删除实例"
                      onClick={() => onDelete(inst)}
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
  );
}
