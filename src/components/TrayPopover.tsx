import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { ChevronRight, RefreshCw } from "lucide-react";
import { api, maskEmail } from "../lib/api";
import type {
  AccountSummary,
  BootstrapPayload,
  QuotaGroupSummary,
} from "../types/domain";

function clamp(v: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, v));
}

function formatResetCountdown(
  iso: string | null | undefined,
  nowMs: number,
): string {
  if (!iso) return "";
  const target = new Date(iso).getTime();
  if (Number.isNaN(target)) return "";
  const diffSec = Math.floor((target - nowMs) / 1000);
  if (diffSec <= 0) return "now";
  const days = Math.floor(diffSec / 86_400);
  const hours = Math.floor((diffSec % 86_400) / 3600);
  const mins = Math.floor((diffSec % 3600) / 60);
  if (days > 0) return hours > 0 ? `${days}d ${hours}h` : `${days}d`;
  if (hours > 0) return mins > 0 ? `${hours}h ${mins}m` : `${hours}h`;
  return `${Math.max(1, mins)}m`;
}

function shortenEmail(email: string, masked: boolean): string {
  const display = maskEmail(email, masked);
  if (display.length <= 18) return display;
  const at = display.indexOf("@");
  if (at > 7) {
    return `${display.slice(0, 7)}…${display.slice(at)}`;
  }
  return `${display.slice(0, 16)}…`;
}

function shortenPlan(plan: string | null | undefined): string {
  if (!plan) return "";
  const lower = plan.toLowerCase();
  if (lower.includes("ultra")) return "Ultra";
  if (lower.includes("pro")) return "Pro";
  if (lower.includes("plus")) return "Plus";
  if (lower.includes("team")) return "Team";
  if (lower.includes("free")) return "Free";
  return "";
}

interface QuotaRowProps {
  label: string;
  remainingPct: number | null | undefined;
  resetIso: string | null | undefined;
  nowMs: number;
}

function QuotaRow({ label, remainingPct, resetIso, nowMs }: QuotaRowProps) {
  const pct =
    remainingPct === null || remainingPct === undefined
      ? null
      : clamp(remainingPct, 0, 100);
  const resetText = formatResetCountdown(resetIso, nowMs);

  return (
    <div className="space-y-1">
      <div className="flex items-baseline justify-between gap-2">
        <span
          className="text-[11.5px] font-medium"
          style={{ color: "var(--fg-2)" }}
        >
          {label}
        </span>
        <div className="flex items-baseline gap-2 min-w-0">
          {resetText && (
            <span
              className="text-[10.5px] font-mono-num truncate"
              style={{ color: "var(--muted)" }}
            >
              {resetText}
            </span>
          )}
          <span
            className="text-[11.5px] font-semibold font-mono-num shrink-0"
            style={{ color: pct === null ? "var(--muted)" : "var(--fg)" }}
          >
            {pct === null ? "—" : `${pct}%`}
          </span>
        </div>
      </div>

      <div
        className="h-[4px] rounded-full overflow-hidden"
        style={{ background: "color-mix(in srgb, var(--fg) 10%, transparent)" }}
      >
        <div
          className="h-full rounded-full transition-all duration-300"
          style={{
            width: `${pct ?? 0}%`,
            background: "var(--fg)",
          }}
        />
      </div>
    </div>
  );
}

function extractGeminiQuota(groups: QuotaGroupSummary[]): {
  h5: QuotaGroupSummary | null;
  weekly: QuotaGroupSummary | null;
} {
  let h5: QuotaGroupSummary | null = null;
  let weekly: QuotaGroupSummary | null = null;
  for (const g of groups) {
    const lower = g.groupName.toLowerCase();
    if (lower.includes("claude") || lower.includes("gpt")) continue;
    if (lower.includes("5h")) {
      h5 = g;
    } else if (lower.includes("周") || lower.includes("week")) {
      weekly = g;
    } else if (!h5) {
      h5 = g;
    }
  }
  return { h5, weekly };
}

export function TrayPopover() {
  const [data, setData] = useState<BootstrapPayload | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [autoRefreshing, setAutoRefreshing] = useState(false);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const cardRef = useRef<HTMLDivElement | null>(null);

  const loadData = useCallback(async () => {
    try {
      const payload = await api.bootstrapApp();
      setData(payload);
      setNowMs(Date.now());
    } catch {
      // Ignore transient bootstrap error in popover
    }
  }, []);

  useEffect(() => {
    void loadData();
  }, [loadData]);

  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];

    const bind = async () => {
      try {
        const u1 = await listen("switchyard://quotas-updated", () => {
          void loadData();
        });
        const u2 = await listen("switchyard://tray-opened", () => {
          setNowMs(Date.now());
          void loadData();
        });
        const u3 = await listen<boolean>(
          "switchyard://auto-refresh-state",
          (ev) => {
            setAutoRefreshing(Boolean(ev.payload));
          },
        );
        if (disposed) {
          u1();
          u2();
          u3();
        } else {
          unlisteners.push(u1, u2, u3);
        }
      } catch {
        // Ignore event listen errors
      }
    };
    void bind();

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        void api.hideTrayPopover();
      }
    };
    window.addEventListener("keydown", onKeyDown);

    return () => {
      disposed = true;
      for (const fn of unlisteners) fn();
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [loadData]);

  // Fit native popover window height snugly to card content
  const isMac = useMemo(
    () => navigator.platform.toLowerCase().includes("mac"),
    [],
  );

  useEffect(() => {
    const el = cardRef.current;
    if (!el) return;
    let lastHeight = 0;
    const minH = isMac ? 150 : 186;
    const maxH = isMac ? 360 : 396;
    const syncHeight = () => {
      const h = Math.ceil(el.getBoundingClientRect().height);
      if (h > 60 && Math.abs(h - lastHeight) >= 2) {
        lastHeight = h;
        void api.resizeTrayPopover(Math.min(maxH, Math.max(minH, h)));
      }
    };
    syncHeight();
    const ro = new ResizeObserver(syncHeight);
    ro.observe(el);
    return () => ro.disconnect();
  }, [data, isMac]);

  const handleRefresh = async () => {
    if (refreshing) return;
    setRefreshing(true);
    try {
      await api.refreshTrayQuotasNow();
      await loadData();
    } finally {
      setRefreshing(false);
    }
  };

  const masked = data?.settings.hideAccountsMasked ?? false;

  const { activeCodex, activeAgy, relayModeLabel } = useMemo(() => {
    if (!data) {
      return {
        activeCodex: null as AccountSummary | null,
        activeAgy: null as AccountSummary | null,
        relayModeLabel: null as string | null,
      };
    }
    const codexList = data.accounts.filter((a) => a.platform === "codex");
    const agyList = data.accounts.filter(
      (a) => a.platform === "antigravity_desktop",
    );

    const activeCodexAcc =
      codexList.find((a) => a.isActive) ??
      codexList.find((a) => a.enabled && a.hasOauthCredential) ??
      codexList[0] ??
      null;

    const activeAgyAcc =
      agyList.find((a) => a.isActive) ??
      agyList.find((a) => a.enabled && a.hasOauthCredential) ??
      agyList[0] ??
      null;

    let relayLabel: string | null = null;
    if (data.codexActiveMode === "provider") {
      if (
        data.codexActiveProvider === "swyard" ||
        data.codexActiveProvider === "switchyard_gateway"
      ) {
        const cnt = data.providers.filter(
          (p) => p.enabled && p.wireApi.toLowerCase() === "responses",
        ).length;
        relayLabel = cnt > 0 ? `中转 · ${cnt} 站` : "中转";
      } else {
        const activeP = data.providers.find((p) => p.isActive);
        relayLabel = activeP ? `中转 · ${activeP.name}` : "中转模式";
      }
    }

    return {
      activeCodex: activeCodexAcc,
      activeAgy: activeAgyAcc,
      relayModeLabel: relayLabel,
    };
  }, [data]);

  const geminiQuota = useMemo(
    () => extractGeminiQuota(activeAgy?.quotaGroups ?? []),
    [activeAgy],
  );

  const codexSubtitle = useMemo(() => {
    if (relayModeLabel) return relayModeLabel;
    if (!activeCodex) return "";
    const email = shortenEmail(activeCodex.email, masked);
    const plan = shortenPlan(activeCodex.planType);
    return plan ? `${email} · ${plan}` : email;
  }, [activeCodex, relayModeLabel, masked]);

  const agyEmailLabel = useMemo(() => {
    if (!activeAgy) return "";
    return shortenEmail(activeAgy.email, masked);
  }, [activeAgy, masked]);

  const spinning = refreshing || autoRefreshing;

  return (
    <div
      ref={cardRef}
      className={isMac ? "w-full" : "w-full pt-[14px] px-[18px] pb-[22px]"}
      style={{ background: "transparent" }}
      onClick={(e) => {
        if (e.target === e.currentTarget) {
          void api.hideTrayPopover();
        }
      }}
    >
      <div
        className="w-full rounded-[12px] overflow-hidden flex flex-col select-none"
        style={{
          background: "var(--card)",
          border: "1px solid var(--line)",
          color: "var(--fg)",
          boxShadow: isMac ? undefined : "var(--tray-shadow)",
        }}
      >
      {/* Header */}
      <div
        className="px-3.5 h-[34px] shrink-0 flex items-center justify-between"
        style={{ borderBottom: "1px solid var(--line-2)" }}
      >
        <span className="text-[12px] font-medium" style={{ color: "var(--fg-2)" }}>
          账号额度
        </span>
        <button
          type="button"
          className="mg-icon-btn -mr-1.5"
          style={{ width: 24, height: 24 }}
          title="立即刷新额度"
          disabled={refreshing}
          onClick={() => void handleRefresh()}
        >
          <RefreshCw size={12.5} className={spinning ? "animate-spin" : ""} />
        </button>
      </div>

      {/* Codex */}
      <section className="px-3.5 py-2.5 space-y-2">
        <div className="flex items-center justify-between gap-2">
          <span className="text-[12.5px] font-semibold tracking-tight shrink-0">
            Codex
          </span>
          {codexSubtitle && (
            <span
              className="text-[10.5px] truncate"
              style={{ color: "var(--muted)" }}
              title={activeCodex?.email}
            >
              {codexSubtitle}
            </span>
          )}
        </div>

        {!activeCodex ? (
          <div className="text-[11px]" style={{ color: "var(--muted)" }}>
            暂未登录账号
          </div>
        ) : activeCodex.requiresReauth ? (
          <div className="text-[11px]" style={{ color: "var(--muted)" }}>
            登录已失效，请重新登录
          </div>
        ) : !activeCodex.quota ||
          (activeCodex.quota.hourlyRemainingPercent === null &&
            activeCodex.quota.weeklyRemainingPercent === null) ? (
          <div className="text-[11px]" style={{ color: "var(--muted)" }}>
            暂无额度数据
          </div>
        ) : (
          <div className="space-y-2">
            {activeCodex.quota.hourlyRemainingPercent !== null && (
              <QuotaRow
                label="5h"
                remainingPct={activeCodex.quota.hourlyRemainingPercent}
                resetIso={activeCodex.quota.hourlyResetAt}
                nowMs={nowMs}
              />
            )}
            {activeCodex.quota.weeklyRemainingPercent !== null && (
              <QuotaRow
                label="周"
                remainingPct={activeCodex.quota.weeklyRemainingPercent}
                resetIso={activeCodex.quota.weeklyResetAt}
                nowMs={nowMs}
              />
            )}
          </div>
        )}
      </section>

      {/* Gemini */}
      <section
        className="px-3.5 py-2.5 space-y-2"
        style={{ borderTop: "1px solid var(--line-2)" }}
      >
        <div className="flex items-center justify-between gap-2">
          <span className="text-[12.5px] font-semibold tracking-tight shrink-0">
            Gemini
          </span>
          {agyEmailLabel && (
            <span
              className="text-[10.5px] truncate"
              style={{ color: "var(--muted)" }}
              title={activeAgy?.email}
            >
              {agyEmailLabel}
            </span>
          )}
        </div>

        {!activeAgy ? (
          <div className="text-[11px]" style={{ color: "var(--muted)" }}>
            暂未导入账号
          </div>
        ) : !geminiQuota.h5 && !geminiQuota.weekly ? (
          <div className="text-[11px]" style={{ color: "var(--muted)" }}>
            暂无额度数据
          </div>
        ) : (
          <div className="space-y-2">
            {geminiQuota.h5 && (
              <QuotaRow
                label="5h"
                remainingPct={geminiQuota.h5.remainingPercent}
                resetIso={geminiQuota.h5.resetAt}
                nowMs={nowMs}
              />
            )}
            {geminiQuota.weekly && (
              <QuotaRow
                label="周"
                remainingPct={geminiQuota.weekly.remainingPercent}
                resetIso={geminiQuota.weekly.resetAt}
                nowMs={nowMs}
              />
            )}
          </div>
        )}
      </section>

      {/* Footer */}
      <button
        type="button"
        onClick={() => void api.openMainWindow()}
        className="w-full px-3.5 h-[34px] shrink-0 flex items-center justify-between text-[12px] font-medium cursor-pointer transition-colors hover:bg-[color-mix(in_srgb,var(--fg)_4%,transparent)]"
        style={{
          borderTop: "1px solid var(--line-2)",
          background: "transparent",
          color: "var(--fg-2)",
        }}
      >
        <span>查看账号与额度</span>
        <ChevronRight size={13} style={{ color: "var(--muted)" }} />
      </button>
      </div>
    </div>
  );
}
