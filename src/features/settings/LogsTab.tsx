import { FileText } from "lucide-react";
import { EmptyState } from "../../components/EmptyState";
import type { OperationLogEntry } from "../../types/domain";

export function LogsTab({ logs }: { logs: OperationLogEntry[] }) {
  return (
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
        logs.map((log) => {
          const isError = log.result === "error";
          const isWarn =
            log.result === "blocked" || log.result === "needs_manual_restart";
          const statusColor = isError
            ? "var(--red)"
            : isWarn
              ? "var(--amber)"
              : "var(--muted)";
          return (
            <div key={log.id} className="mg-row px-4 py-2.5 flex flex-col gap-1">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="min-w-0 flex items-center gap-1.5 flex-wrap">
                  <span className="font-medium">{log.triggerReason}</span>
                  <span style={{ color: "var(--muted)" }}>
                    · {log.targetSummary}
                  </span>
                  {log.result !== "ok" && (
                    <span
                      className="text-[11px] font-mono-num"
                      style={{ color: statusColor }}
                    >
                      [{log.result}]
                    </span>
                  )}
                </div>
                <span
                  className="font-mono-num shrink-0"
                  style={{ color: "var(--muted)" }}
                >
                  {new Date(log.createdAt).toLocaleTimeString()}
                </span>
              </div>
              {log.errorMessage && (
                <div
                  className="text-[11px] break-words"
                  style={{ color: isError ? "var(--red)" : "var(--muted)" }}
                >
                  {log.errorMessage}
                </div>
              )}
            </div>
          );
        })
      )}
    </div>
  );
}
