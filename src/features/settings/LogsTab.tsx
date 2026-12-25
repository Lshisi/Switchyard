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
        logs.map((log) => (
          <div
            key={log.id}
            className="mg-row px-4 py-2.5 flex flex-wrap items-center justify-between gap-2"
          >
            <div className="min-w-0">
              <span className="font-medium">{log.triggerReason}</span>{" "}
              <span style={{ color: "var(--muted)" }}>
                · {log.targetSummary}
              </span>
            </div>
            <span
              className="font-mono-num shrink-0"
              style={{ color: "var(--muted)" }}
            >
              {new Date(log.createdAt).toLocaleTimeString()}
            </span>
          </div>
        ))
      )}
    </div>
  );
}
