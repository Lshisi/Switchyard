import { useCallback, useEffect, useMemo, useState } from "react";
import { BarChart3 } from "lucide-react";
import { api } from "../lib/api";
import type { UsageDailyPoint, UsageSummaryPayload } from "../types/domain";
import { EmptyState } from "./EmptyState";
import { SegmentedControl } from "./SegmentedControl";

type UsageRange = "today" | "7d" | "30d" | "all";
type UsagePlatformFilter = "all" | "codex" | "antigravity";
type Currency = "CNY" | "USD";
type SortBy = "cost" | "tokens";

const USD_TO_CNY = 7.25;
const CURRENCY_STORAGE_KEY = "switchyard_usage_currency";

interface Props {
  refreshSignal: number;
  onNotify: (msg: string) => void;
}

function formatTokens(n: number): string {
  if (n >= 1_000_000_000) return `${(n / 1_000_000_000).toFixed(2)}B`;
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(n >= 100_000_000 ? 1 : 2)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(n >= 100_000 ? 0 : 1)}K`;
  return String(n);
}

function formatCost(usd: number, currency: Currency): string {
  const val = currency === "CNY" ? usd * USD_TO_CNY : usd;
  const sym = currency === "CNY" ? "¥" : "$";
  if (val >= 1000) return `${sym}${val.toFixed(0)}`;
  if (val >= 10) return `${sym}${val.toFixed(2)}`;
  if (val >= 0.01) return `${sym}${val.toFixed(2)}`;
  if (val > 0) return `${sym}${val.toFixed(4)}`;
  return `${sym}0.00`;
}

function formatShortDay(isoDay: string): string {
  return isoDay.length >= 10 ? isoDay.slice(5) : isoDay;
}

export function UsageView({ refreshSignal, onNotify }: Props) {
  const [range, setRange] = useState<UsageRange>("7d");
  const [platform, setPlatform] = useState<UsagePlatformFilter>("all");
  const [sortBy, setSortBy] = useState<SortBy>("cost");
  const [currency, setCurrency] = useState<Currency>(() => {
    try {
      const saved = window.localStorage.getItem(CURRENCY_STORAGE_KEY);
      return saved === "USD" ? "USD" : "CNY";
    } catch {
      return "CNY";
    }
  });
  const [summary, setSummary] = useState<UsageSummaryPayload | null>(null);
  const [loading, setLoading] = useState(true);
  const [hoveredDay, setHoveredDay] = useState<UsageDailyPoint | null>(null);

  const loadSummary = useCallback(async () => {
    setLoading(true);
    try {
      const res = await api.getUsageSummary(range, platform);
      setSummary(res);
    } catch (err) {
      onNotify(`读取本地用量失败: ${String(err)}`);
    } finally {
      setLoading(false);
    }
  }, [range, platform, onNotify]);

  useEffect(() => {
    void loadSummary();
  }, [loadSummary, refreshSignal]);

  const toggleCurrency = () => {
    setCurrency((prev) => {
      const next: Currency = prev === "CNY" ? "USD" : "CNY";
      try {
        window.localStorage.setItem(CURRENCY_STORAGE_KEY, next);
      } catch {
        // Ignore storage error
      }
      return next;
    });
  };

  const sortedModels = useMemo(() => {
    if (!summary) return [];
    const list = [...summary.models];
    if (sortBy === "tokens") {
      list.sort((a, b) => b.totalTokens - a.totalTokens || b.costUsd - a.costUsd);
    } else {
      list.sort((a, b) => b.costUsd - a.costUsd || b.totalTokens - a.totalTokens);
    }
    return list;
  }, [summary, sortBy]);

  const cacheHitRate = useMemo(() => {
    if (!summary) return 0;
    const totalIn =
      summary.totals.inputTokens +
      summary.totals.cacheReadTokens +
      summary.totals.cacheWriteTokens;
    if (totalIn === 0) return 0;
    return (summary.totals.cacheReadTokens / totalIn) * 100;
  }, [summary]);

  const maxDailyTokens = useMemo(() => {
    if (!summary || summary.daily.length === 0) return 1;
    return Math.max(1, ...summary.daily.map((d) => d.totalTokens));
  }, [summary]);

  const displayedDaily = useMemo(() => {
    if (!summary) return [];
    // Keep at most 30 most recent days in bar chart for clean density
    if (summary.daily.length > 30) {
      return summary.daily.slice(-30);
    }
    return summary.daily;
  }, [summary]);

  const totalMetricBase = useMemo(() => {
    if (!summary) return 1;
    return Math.max(
      1e-9,
      sortBy === "cost" ? summary.totals.costUsd : summary.totals.totalTokens,
    );
  }, [summary, sortBy]);

  return (
    <div className="flex-1 flex flex-col gap-3">
      {/* Top Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <SegmentedControl
          value={range}
          onChange={setRange}
          options={[
            { value: "today", label: "今日" },
            { value: "7d", label: "7 天" },
            { value: "30d", label: "30 天" },
            { value: "all", label: "全部" },
          ]}
        />

        <div className="flex items-center gap-1.5">
          <div className="inline-flex items-center gap-1">
            {(
              [
                { value: "all", label: "全部" },
                { value: "codex", label: "Codex" },
                { value: "antigravity", label: "Gemini" },
              ] as const
            ).map((opt) => (
              <button
                key={opt.value}
                type="button"
                onClick={() => setPlatform(opt.value)}
                className={`mg-pill ${platform === opt.value ? "mg-pill-primary" : ""}`}
                style={{ height: 26, padding: "0 9px", fontSize: 11.5 }}
              >
                {opt.label}
              </button>
            ))}
          </div>

          <button
            type="button"
            onClick={toggleCurrency}
            className="mg-pill font-mono-num"
            style={{ height: 26, padding: "0 9px", fontSize: 11.5 }}
            title="切换人民币 / 美元显示"
          >
            {currency === "CNY" ? "¥ CNY" : "$ USD"}
          </button>
        </div>
      </div>

      {loading && !summary ? (
        <div className="mg-group flex-1 flex items-center justify-center text-xs" style={{ color: "var(--muted)" }}>
          正在统计本机 Codex 与 Antigravity 用量…
        </div>
      ) : !summary || summary.totals.requests === 0 ? (
        <div className="mg-group flex-1 flex flex-col">
          <EmptyState
            icon={<BarChart3 size={18} />}
            title="当前时间范围暂无用量记录"
            description="Switchyard 直接读取本机 Codex 与 Antigravity 会话日志统计 Token 消耗与参考金额，无需代理且零风控。"
          />
        </div>
      ) : (
        <>
          {/* Hero 4-Column Summary */}
          <div className="mg-group grid grid-cols-2 sm:grid-cols-4">
            <div className="px-3.5 py-3">
              <div className="text-[11px]" style={{ color: "var(--muted)" }}>
                参考金额
              </div>
              <div className="mt-1 text-[17px] font-semibold font-mono-num tracking-tight">
                {formatCost(summary.totals.costUsd, currency)}
              </div>
              <div className="mt-0.5 text-[10.5px]" style={{ color: "var(--muted)" }}>
                API 基准单价折算
              </div>
            </div>

            <div
              className="px-3.5 py-3"
              style={{ borderLeft: "1px solid var(--line-2)" }}
            >
              <div className="text-[11px]" style={{ color: "var(--muted)" }}>
                总 Token
              </div>
              <div className="mt-1 text-[17px] font-semibold font-mono-num tracking-tight">
                {formatTokens(summary.totals.totalTokens)}
              </div>
              <div
                className="mt-0.5 text-[10.5px] font-mono-num"
                style={{ color: "var(--muted)" }}
              >
                {summary.totals.requests.toLocaleString()} 次请求
              </div>
            </div>

            <div
              className="px-3.5 py-3"
              style={{ borderLeft: "1px solid var(--line-2)" }}
            >
              <div className="text-[11px]" style={{ color: "var(--muted)" }}>
                缓存命中率
              </div>
              <div className="mt-1 text-[17px] font-semibold font-mono-num tracking-tight">
                {cacheHitRate.toFixed(1)}%
              </div>
              <div
                className="mt-0.5 text-[10.5px] font-mono-num"
                style={{ color: "var(--muted)" }}
              >
                缓存读 {formatTokens(summary.totals.cacheReadTokens)}
              </div>
            </div>

            <div
              className="px-3.5 py-3"
              style={{ borderLeft: "1px solid var(--line-2)" }}
            >
              <div className="text-[11px]" style={{ color: "var(--muted)" }}>
                输出 Token
              </div>
              <div className="mt-1 text-[17px] font-semibold font-mono-num tracking-tight">
                {formatTokens(summary.totals.outputTokens)}
              </div>
              <div
                className="mt-0.5 text-[10.5px] font-mono-num"
                style={{ color: "var(--muted)" }}
              >
                新增输入 {formatTokens(summary.totals.inputTokens)}
              </div>
            </div>
          </div>

          {/* Platform Split (shown when viewing all platforms) */}
          {platform === "all" && summary.platforms.length > 0 && (
            <div className="mg-group px-3.5 py-2.5 space-y-2">
              {summary.platforms.map((p) => {
                const share =
                  summary.totals.totalTokens > 0
                    ? (p.totalTokens / summary.totals.totalTokens) * 100
                    : 0;
                const isCodex = p.platform === "codex";
                return (
                  <div key={p.platform} className="space-y-1">
                    <div className="flex items-center justify-between gap-2 text-xs">
                      <div className="flex items-center gap-2 min-w-0">
                        <span
                          className="w-2 h-2 rounded-[2px] shrink-0"
                          style={{
                            background: isCodex
                              ? "var(--fg)"
                              : "color-mix(in srgb, var(--fg) 38%, transparent)",
                          }}
                        />
                        <span className="font-medium">
                          {isCodex ? "Codex" : "Antigravity (Gemini)"}
                        </span>
                        <span
                          className="text-[11px] font-mono-num"
                          style={{ color: "var(--muted)" }}
                        >
                          {share.toFixed(0)}% · {p.requests.toLocaleString()} 次
                        </span>
                      </div>
                      <div className="flex items-center gap-3 font-mono-num shrink-0">
                        <span className="text-[11.5px]" style={{ color: "var(--muted)" }}>
                          {formatTokens(p.totalTokens)}
                        </span>
                        <span className="font-semibold text-[12px] w-[62px] text-right">
                          {formatCost(p.costUsd, currency)}
                        </span>
                      </div>
                    </div>
                    <div
                      className="h-[3.5px] rounded-full overflow-hidden"
                      style={{
                        background:
                          "color-mix(in srgb, var(--fg) 9%, transparent)",
                      }}
                    >
                      <div
                        className="h-full rounded-full transition-all duration-300"
                        style={{
                          width: `${Math.max(share > 0 ? 1.5 : 0, share)}%`,
                          background: isCodex
                            ? "var(--fg)"
                            : "color-mix(in srgb, var(--fg) 42%, transparent)",
                        }}
                      />
                    </div>
                  </div>
                );
              })}
            </div>
          )}

          {/* Daily Trend Mini Bar Chart */}
          {displayedDaily.length > 1 && (
            <div className="mg-group px-3.5 py-3 space-y-2">
              <div className="flex items-center justify-between gap-2 text-xs">
                <div className="flex items-center gap-2">
                  <span className="font-medium">每日趋势</span>
                  {platform === "all" && (
                    <div
                      className="flex items-center gap-2 text-[10.5px]"
                      style={{ color: "var(--muted)" }}
                    >
                      <span className="inline-flex items-center gap-1">
                        <span
                          className="w-1.5 h-1.5 rounded-[1.5px]"
                          style={{ background: "var(--fg)" }}
                        />
                        Codex
                      </span>
                      <span className="inline-flex items-center gap-1">
                        <span
                          className="w-1.5 h-1.5 rounded-[1.5px]"
                          style={{
                            background:
                              "color-mix(in srgb, var(--fg) 35%, transparent)",
                          }}
                        />
                        Gemini
                      </span>
                    </div>
                  )}
                </div>
                <span
                  className="text-[11px] font-mono-num"
                  style={{ color: "var(--muted)" }}
                >
                  {hoveredDay
                    ? `${hoveredDay.day} · ${formatTokens(hoveredDay.totalTokens)} · ${hoveredDay.requests} 次 · ${formatCost(hoveredDay.costUsd, currency)}`
                    : `${formatShortDay(displayedDaily[0].day)} — ${formatShortDay(displayedDaily[displayedDaily.length - 1].day)}`}
                </span>
              </div>

              <div
                className="h-[68px] flex items-end gap-[3px] pt-1"
                onMouseLeave={() => setHoveredDay(null)}
              >
                {displayedDaily.map((d) => {
                  const totalH =
                    d.totalTokens > 0
                      ? Math.max(4, Math.round((d.totalTokens / maxDailyTokens) * 62))
                      : 2;
                  const codexRatio =
                    d.totalTokens > 0 ? d.codexTokens / d.totalTokens : 0;
                  const codexH = Math.round(totalH * codexRatio);
                  const agyH = Math.max(0, totalH - codexH);
                  const isHover = hoveredDay?.day === d.day;

                  return (
                    <div
                      key={d.day}
                      onMouseEnter={() => setHoveredDay(d)}
                      className="flex-1 h-full flex flex-col justify-end items-stretch cursor-default"
                      title={`${d.day}\nToken: ${formatTokens(d.totalTokens)}\n请求: ${d.requests}\n参考金额: ${formatCost(d.costUsd, currency)}`}
                    >
                      <div
                        className="w-full rounded-t-[3px] overflow-hidden flex flex-col justify-end transition-opacity"
                        style={{
                          height: totalH,
                          opacity: hoveredDay && !isHover ? 0.45 : 1,
                          background:
                            d.totalTokens === 0
                              ? "color-mix(in srgb, var(--fg) 8%, transparent)"
                              : "transparent",
                        }}
                      >
                        {agyH > 0 && (
                          <div
                            style={{
                              height: agyH,
                              background:
                                platform === "antigravity"
                                  ? "var(--fg)"
                                  : "color-mix(in srgb, var(--fg) 35%, transparent)",
                            }}
                          />
                        )}
                        {codexH > 0 && (
                          <div
                            style={{
                              height: codexH,
                              background: "var(--fg)",
                            }}
                          />
                        )}
                      </div>
                    </div>
                  );
                })}
              </div>

              <div
                className="flex items-center justify-between text-[10px] font-mono-num"
                style={{ color: "var(--muted)" }}
              >
                <span>{formatShortDay(displayedDaily[0].day)}</span>
                {displayedDaily.length >= 5 && (
                  <span>
                    {formatShortDay(
                      displayedDaily[Math.floor(displayedDaily.length / 2)].day,
                    )}
                  </span>
                )}
                <span>
                  {formatShortDay(displayedDaily[displayedDaily.length - 1].day)}
                </span>
              </div>
            </div>
          )}

          {/* Model Breakdown */}
          <div className="space-y-1.5">
            <div className="flex items-center justify-between px-1 text-xs">
              <span className="section-label">
                模型与来源明细（{sortedModels.length}）
              </span>
              <div className="flex items-center gap-1">
                <button
                  type="button"
                  onClick={() => setSortBy("cost")}
                  className={`mg-pill ${sortBy === "cost" ? "mg-pill-primary" : ""}`}
                  style={{ height: 22, padding: "0 8px", fontSize: 11 }}
                >
                  按金额
                </button>
                <button
                  type="button"
                  onClick={() => setSortBy("tokens")}
                  className={`mg-pill ${sortBy === "tokens" ? "mg-pill-primary" : ""}`}
                  style={{ height: 22, padding: "0 8px", fontSize: 11 }}
                >
                  按 Token
                </button>
              </div>
            </div>

            <div className="mg-group">
              {sortedModels.map((m, idx) => {
                const metric = sortBy === "cost" ? m.costUsd : m.totalTokens;
                const share = Math.min(100, (metric / totalMetricBase) * 100);
                const mTotalIn = m.inputTokens + m.cacheReadTokens;
                const mCacheRate =
                  mTotalIn > 0 ? Math.round((m.cacheReadTokens / mTotalIn) * 100) : 0;
                return (
                  <div
                    key={`${m.platform}:${m.sourceLabel}:${m.model}`}
                    className="px-3.5 py-2.5 space-y-1.5"
                    style={
                      idx > 0 ? { borderTop: "1px solid var(--line-2)" } : undefined
                    }
                  >
                    <div className="flex items-center justify-between gap-2">
                      <div className="min-w-0 flex items-center gap-2">
                        <span className="font-mono-num text-[12.5px] font-medium truncate">
                          {m.model}
                        </span>
                        <span
                          className="shrink-0 text-[10.5px] px-1.5 py-0.5 rounded"
                          style={{
                            background: "var(--pill)",
                            color: "var(--muted)",
                          }}
                        >
                          {m.sourceLabel}
                        </span>
                      </div>
                      <span className="font-mono-num text-[12.5px] font-semibold shrink-0">
                        {formatCost(m.costUsd, currency)}
                      </span>
                    </div>

                    <div
                      className="flex items-center justify-between gap-2 text-[11px] font-mono-num"
                      style={{ color: "var(--muted)" }}
                    >
                      <span className="truncate">
                        总 {formatTokens(m.totalTokens)} · 输入{" "}
                        {formatTokens(m.inputTokens)} · 缓存 {mCacheRate}% · 输出{" "}
                        {formatTokens(m.outputTokens)} · {m.requests} 次
                      </span>
                      <span className="shrink-0">{share.toFixed(1)}%</span>
                    </div>

                    <div
                      className="h-[3px] rounded-full overflow-hidden"
                      style={{
                        background:
                          "color-mix(in srgb, var(--fg) 9%, transparent)",
                      }}
                    >
                      <div
                        className="h-full rounded-full"
                        style={{
                          width: `${Math.max(share > 0 ? 1.5 : 0, share)}%`,
                          background: "var(--fg)",
                        }}
                      />
                    </div>
                  </div>
                );
              })}
            </div>
          </div>

          <div
            className="px-1 text-[11px]"
            style={{ color: "var(--muted)" }}
          >
            基于本机 Codex 与 Antigravity 会话日志统计（已扫描 {summary.scannedFiles} 份）· 金额按公开 API 参考单价折算，订阅账号展示等效价值。
          </div>
        </>
      )}
    </div>
  );
}
