import { formatBytes } from "../../lib/format";
import type { AgyCliStatus } from "../../types/domain";
import { agyCliPhaseLabel } from "./useAgyCliStatus";

export function AgyCliProgressBar({ status }: { status: AgyCliStatus }) {
  return (
    <div className="mg-row px-4 py-2.5 space-y-1.5">
      <div className="flex items-center justify-between gap-2 font-mono-num">
        <span style={{ color: "var(--fg-2)" }}>{agyCliPhaseLabel(status)}</span>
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
