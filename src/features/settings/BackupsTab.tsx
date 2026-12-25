import { Archive, RotateCcw, Save } from "lucide-react";
import { EmptyState } from "../../components/EmptyState";
import type { ConfigBackupRecord } from "../../types/domain";

interface Props {
  backups: ConfigBackupRecord[];
  codexConfigExists: boolean;
  busy: boolean;
  onSnapshot: () => void;
  onRestore: (backup: ConfigBackupRecord) => void;
}

export function BackupsTab({
  backups,
  codexConfigExists,
  busy,
  onSnapshot,
  onRestore,
}: Props) {
  return (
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
            codexConfigExists ? (
              <button
                type="button"
                disabled={busy}
                className="mg-pill mg-pill-primary px-3.5"
                onClick={onSnapshot}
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
              <div
                className="font-mono-num truncate mt-0.5"
                style={{ color: "var(--muted)" }}
              >
                {new Date(b.createdAt).toLocaleString()} ·{" "}
                {b.beforeSha256.slice(0, 8)}
                {b.restoredAt ? " · 已恢复" : ""}
              </div>
            </div>
            <button
              type="button"
              disabled={busy}
              className="mg-pill shrink-0"
              onClick={() => onRestore(b)}
            >
              <RotateCcw size={13} />
              恢复
            </button>
          </div>
        ))
      )}
    </div>
  );
}
