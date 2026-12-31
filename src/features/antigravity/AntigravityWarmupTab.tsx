import { useCallback, useEffect, useMemo, useState } from "react";
import { Play, RefreshCw } from "lucide-react";
import { SegmentedControl } from "../../components/SegmentedControl";
import { api, maskEmail } from "../../lib/api";
import type {
  AccountSummary,
  AntigravityAccountWarmupStatus,
  AppSettings,
} from "../../types/domain";

interface Props {
  settings: AppSettings;
  accounts: AccountSummary[];
  masked: boolean;
  onUpdate: (patch: Partial<AppSettings>) => void | Promise<void>;
  onAfterWarmup: () => void;
  onNotify: (msg: string) => void;
}

type AntigravityWarmupMode = "on_reset" | "weekly_reset" | "daily";
type WarmupScope = "active_only" | "all";
type WarmupTargetGroup = "gemini" | "claude" | "both";

function formatFamilySummary(
  label: string,
  h5: number | null,
  wk: number | null,
): string | null {
  if (h5 === null && wk === null) return null;
  const parts: string[] = [];
  if (h5 !== null) parts.push(`5h 剩 ${h5}%`);
  if (wk !== null) parts.push(`周剩 ${wk}%`);
  return `${label} ${parts.join(" · ")}`;
}

export function AntigravityWarmupTab({
  settings,
  accounts,
  masked,
  onUpdate,
  onAfterWarmup,
  onNotify,
}: Props) {
  const [statuses, setStatuses] = useState<AntigravityAccountWarmupStatus[]>(
    [],
  );
  const [runningId, setRunningId] = useState<string | null>(null);

  const warmupMode: AntigravityWarmupMode =
    settings.antigravityWarmupMode === "weekly_reset"
      ? "weekly_reset"
      : settings.antigravityWarmupMode === "daily"
        ? "daily"
        : "on_reset";
  const warmupScope: WarmupScope =
    settings.antigravityWarmupScope === "all" ? "all" : "active_only";
  const targetGroup: WarmupTargetGroup =
    settings.antigravityWarmupTargetGroup === "claude"
      ? "claude"
      : settings.antigravityWarmupTargetGroup === "both"
        ? "both"
        : "gemini";
  const relayThreshold =
    settings.antigravityWarmupChainThreshold > 0
      ? settings.antigravityWarmupChainThreshold
      : 50;
  const enabledCount = accounts.filter((a) => a.enabled).length;

  const accountsSignature = useMemo(
    () =>
      accounts
        .map(
          (a) =>
            `${a.id}:${a.enabled}:${a.isActive}:${a.requiresReauth}:${a.quotaGroups
              .map((g) => `${g.groupName}=${g.remainingPercent}@${g.resetAt ?? ""}`)
              .join(",")}`,
        )
        .join("|"),
    [accounts],
  );

  const loadStatuses = useCallback(() => {
    api
      .evaluateAntigravityWarmupStatus()
      .then(setStatuses)
      .catch(() => {});
  }, []);

  useEffect(() => {
    loadStatuses();
  }, [loadStatuses, accountsSignature]);

  const applySettingPatch = async (patch: Partial<AppSettings>) => {
    await onUpdate(patch);
    loadStatuses();
  };

  const handleModeChange = (mode: AntigravityWarmupMode) => {
    if (mode === "daily") {
      void applySettingPatch({
        antigravityWarmupMode: "daily",
        antigravityWarmupDailyTime:
          settings.antigravityWarmupDailyTime.trim() || "08:30",
      });
    } else {
      void applySettingPatch({
        antigravityWarmupMode: mode,
      });
    }
  };

  const handleRunWarmup = async (accountId?: string) => {
    setRunningId(accountId ?? "__all__");
    try {
      const outcomes = await api.runAntigravityWarmupNow(accountId);
      const triggered = outcomes.filter((o) => o.triggered);
      if (triggered.length === 0) {
        const summaryReason =
          outcomes.find(
            (o) =>
              !o.reason.includes("已激活") && !o.reason.includes("未开启"),
          )?.reason ??
          outcomes[0]?.reason ??
          "当前没有需要预热的账号";
        onNotify(summaryReason);
      } else {
        const first = triggered[0];
        const cleanErr = first.error
          ?.replace(/^(参数无效|未找到|配置错误)\s*[:：]\s*/, "")
          .trim();
        onNotify(
          cleanErr
            ? `预热失败 (${maskEmail(first.email, masked)}): ${cleanErr}`
            : `已预热 ${maskEmail(first.email, masked)} · ${first.reason}`,
        );
      }
      loadStatuses();
      onAfterWarmup();
    } catch (err) {
      onNotify(String(err));
    } finally {
      setRunningId(null);
    }
  };

  return (
    <div className="space-y-4">
      <div className="space-y-1.5">
        <div className="flex items-center justify-between px-1">
          <span className="section-label">
            定时 / 重置预热（通过官方 agy ACP 点亮 5 小时或周限计时）
          </span>
          <button
            type="button"
            disabled={runningId !== null || statuses.length === 0}
            className="mg-pill"
            style={{ height: 24, padding: "0 9px" }}
            onClick={() => handleRunWarmup()}
          >
            {runningId === "__all__" ? (
              <RefreshCw size={11} className="animate-spin" />
            ) : (
              <Play size={11} />
            )}
            立即检查
          </button>
        </div>

        <div className="mg-group text-xs">
          <div className="mg-row px-4 py-3 flex items-center justify-between gap-4">
            <div>
              <div className="text-sm font-medium">启用定时 / 重置预热</div>
              <div className="mt-0.5" style={{ color: "var(--muted)" }}>
                在隔离沙箱中通过官方 agy 发送极简请求提前开启计时，内置防超额保护，绝不消耗 AI Credits
              </div>
            </div>
            <button
              type="button"
              className={`mg-switch ${settings.antigravityWarmupEnabled ? "on" : ""}`}
              onClick={() =>
                void applySettingPatch({
                  antigravityWarmupEnabled: !settings.antigravityWarmupEnabled,
                })
              }
              aria-label="启用定时或重置预热"
            />
          </div>

          <div className="mg-row px-4 py-3 flex flex-wrap items-center justify-between gap-3">
            <div>
              <div className="text-sm font-medium">目标配额组</div>
              <div className="mt-0.5" style={{ color: "var(--muted)" }}>
                {targetGroup === "gemini"
                  ? "仅预热 Gemini 组（自动选择最轻量的 Gemini 模型）"
                  : targetGroup === "claude"
                    ? "仅预热 Claude / GPT 组（自动选择最轻量的合作模型）"
                    : "依次预热 Gemini 与 Claude / GPT 两组，分别点亮计时"}
              </div>
            </div>
            <SegmentedControl
              value={targetGroup}
              onChange={(group) =>
                void applySettingPatch({ antigravityWarmupTargetGroup: group })
              }
              options={[
                { value: "gemini", label: "仅 Gemini" },
                { value: "claude", label: "Claude / GPT" },
                { value: "both", label: "全部两组" },
              ]}
            />
          </div>

          {settings.antigravityWarmupEnabled && (
            <>
              <div className="mg-row px-4 py-3 flex flex-wrap items-center justify-between gap-3">
                <div>
                  <div className="text-sm font-medium">预热时机</div>
                  <div className="mt-0.5" style={{ color: "var(--muted)" }}>
                    {warmupMode === "on_reset"
                      ? "每次 5 小时额度重置满额后自动点亮新一轮 5h 计时"
                      : warmupMode === "weekly_reset"
                        ? "仅在每个账号的周额度重置后点亮一次，提前开启新一周窗口"
                        : "每天到设定时间再点亮 5 小时窗口，对齐你的开工时段"}
                  </div>
                </div>
                <div className="flex items-center gap-2">
                  <SegmentedControl
                    value={warmupMode}
                    onChange={handleModeChange}
                    options={[
                      { value: "on_reset", label: "5h 重置即亮" },
                      { value: "weekly_reset", label: "仅周限重置" },
                      { value: "daily", label: "每天定时" },
                    ]}
                  />
                  {warmupMode === "daily" && (
                    <input
                      type="time"
                      value={settings.antigravityWarmupDailyTime || "08:30"}
                      onChange={(e) =>
                        void applySettingPatch({
                          antigravityWarmupDailyTime: e.target.value,
                        })
                      }
                      className="mg-input h-[28px] px-2 font-mono-num"
                    />
                  )}
                </div>
              </div>

              <div className="mg-row px-4 py-3 flex flex-wrap items-center justify-between gap-3">
                <div>
                  <div className="text-sm font-medium">作用范围</div>
                  <div className="mt-0.5" style={{ color: "var(--muted)" }}>
                    {warmupScope === "active_only"
                      ? "只对当前活跃主号执行定时/重置预热，备用号不受影响"
                      : "对所有已启用账号统一执行定时/重置预热"}
                  </div>
                </div>
                <SegmentedControl
                  value={warmupScope}
                  onChange={(scope) =>
                    void applySettingPatch({ antigravityWarmupScope: scope })
                  }
                  options={[
                    { value: "active_only", label: "仅当前活跃号" },
                    { value: "all", label: "全部启用账号" },
                  ]}
                />
              </div>
            </>
          )}
        </div>
      </div>

      <div className="space-y-1.5">
        <div className="px-1 section-label">多号接力预热（独立生效）</div>
        <div className="mg-group text-xs">
          <div className="mg-row px-4 py-3 flex items-center justify-between gap-4">
            <div>
              <div className="text-sm font-medium">启用多号接力</div>
              <div className="mt-0.5" style={{ color: "var(--muted)" }}>
                前号 5h 消耗达阈值时自动预热下一个空闲账号，与定时预热完全独立
              </div>
            </div>
            <button
              type="button"
              className={`mg-switch ${settings.antigravityWarmupRelayEnabled ? "on" : ""}`}
              onClick={() =>
                void applySettingPatch({
                  antigravityWarmupRelayEnabled:
                    !settings.antigravityWarmupRelayEnabled,
                  antigravityWarmupChainThreshold: relayThreshold,
                })
              }
              aria-label="启用多号接力预热"
            />
          </div>

          {settings.antigravityWarmupRelayEnabled && (
            <div className="mg-row px-4 py-3 flex flex-wrap items-center justify-between gap-3">
              <div>
                <div className="text-sm font-medium">接力阈值</div>
                <div className="mt-0.5" style={{ color: "var(--muted)" }}>
                  {enabledCount < 2
                    ? "当前已启用账号不足 2 个，新增或启用备用号后自动接力"
                    : "以当前活跃号为链首依次接力；前号周额度耗尽时也会自动接力"}
                </div>
              </div>
              <select
                value={relayThreshold}
                onChange={(e) =>
                  void applySettingPatch({
                    antigravityWarmupChainThreshold: Number(e.target.value),
                  })
                }
                className="mg-select"
              >
                <option value={30}>前号 5h 已用 30%（剩 70%）时接力</option>
                <option value={50}>前号 5h 已用 50%（剩 50%）时接力</option>
                <option value={70}>前号 5h 已用 70%（剩 30%）时接力</option>
              </select>
            </div>
          )}
        </div>
      </div>

      {statuses.length > 0 && (
        <div className="space-y-1.5">
          <div className="px-1 section-label">账号状态</div>
          <div className="mg-group text-xs">
            {statuses.map((st) => {
              const cannotManual =
                st.decision.reason.includes("登录态失效") ||
                st.decision.reason.includes("AI Credits");
              const quotaBadges = [
                targetGroup !== "claude"
                  ? formatFamilySummary(
                      "Gemini",
                      st.geminiH5RemainingPercent,
                      st.geminiWeeklyRemainingPercent,
                    )
                  : null,
                targetGroup !== "gemini"
                  ? formatFamilySummary(
                      "Claude",
                      st.claudeH5RemainingPercent,
                      st.claudeWeeklyRemainingPercent,
                    )
                  : null,
              ].filter((x): x is string => Boolean(x));

              return (
                <div
                  key={st.accountId}
                  className="mg-row px-4 py-2.5 flex flex-wrap items-center justify-between gap-2"
                >
                  <div className="min-w-0">
                    <div className="flex flex-wrap items-center gap-2 min-w-0">
                      <span className="font-medium truncate">
                        {maskEmail(st.email, masked)}
                      </span>
                      {st.isActive && (
                        <span
                          className="text-[10px] px-1.5 py-0.5 rounded-full shrink-0"
                          style={{
                            background: "var(--card-2)",
                            border: "1px solid var(--line-2)",
                            color: "var(--fg)",
                          }}
                        >
                          活跃中
                        </span>
                      )}
                      {quotaBadges.map((badge) => (
                        <span
                          key={badge}
                          className="text-[11px] font-mono-num shrink-0"
                          style={{ color: "var(--muted)" }}
                        >
                          {badge}
                        </span>
                      ))}
                    </div>
                    <div className="mt-0.5" style={{ color: "var(--muted)" }}>
                      {st.decision.reason}
                      {st.lastWarmedAt
                        ? ` · 上次 ${new Date(st.lastWarmedAt).toLocaleTimeString()}`
                        : ""}
                    </div>
                  </div>
                  <button
                    type="button"
                    disabled={cannotManual || runningId !== null}
                    className="mg-pill shrink-0"
                    onClick={() => handleRunWarmup(st.accountId)}
                  >
                    {runningId === st.accountId ? "预热中…" : "单号预热"}
                  </button>
                </div>
              );
            })}
          </div>
        </div>
      )}
    </div>
  );
}
