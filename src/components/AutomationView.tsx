import { useCallback, useEffect, useMemo, useState } from "react";
import { Play, RefreshCw } from "lucide-react";
import { api, maskEmail } from "../lib/api";
import type {
  AccountSummary,
  AccountWarmupStatus,
  AppSettings,
  EnvironmentProbe,
} from "../types/domain";
import { SegmentedControl } from "./SegmentedControl";

interface Props {
  probe: EnvironmentProbe;
  settings: AppSettings;
  accounts: AccountSummary[];
  masked: boolean;
  onUpdate: (patch: Partial<AppSettings>) => void | Promise<void>;
  onAfterWarmup: () => void;
  onNotify: (msg: string) => void;
}

type WarmupMode = "on_reset" | "daily";
type WarmupScope = "active_only" | "all";

export function AutomationView({
  probe,
  settings,
  accounts,
  masked,
  onUpdate,
  onAfterWarmup,
  onNotify,
}: Props) {
  const [statuses, setStatuses] = useState<AccountWarmupStatus[]>([]);
  const [runningId, setRunningId] = useState<string | null>(null);

  const warmupMode: WarmupMode =
    !settings.codexWarmupOnReset && Boolean(settings.codexWarmupDailyTime.trim())
      ? "daily"
      : "on_reset";
  const warmupScope: WarmupScope =
    settings.codexWarmupScope === "all" ? "all" : "active_only";
  const relayThreshold =
    settings.codexWarmupChainThreshold > 0
      ? settings.codexWarmupChainThreshold
      : 50;
  const enabledCodexCount = accounts.filter((a) => a.enabled).length;

  const accountsSignature = useMemo(
    () =>
      accounts
        .map(
          (a) =>
            `${a.id}:${a.enabled}:${a.isActive}:${a.requiresReauth}:${a.quota?.hourlyRemainingPercent ?? ""}:${a.quota?.hourlyResetAt ?? ""}:${a.quota?.weeklyRemainingPercent ?? ""}:${a.quota?.collectedAt ?? ""}`,
        )
        .join("|"),
    [accounts],
  );

  const loadStatuses = useCallback(() => {
    api
      .evaluateCodexWarmupStatus()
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

  const handleModeChange = (mode: WarmupMode) => {
    if (mode === "on_reset") {
      void applySettingPatch({
        codexWarmupOnReset: true,
        codexWarmupDailyTime: "",
        codexWarmupSkipPaidCredits: true,
      });
    } else {
      void applySettingPatch({
        codexWarmupOnReset: false,
        codexWarmupDailyTime: settings.codexWarmupDailyTime.trim() || "08:30",
        codexWarmupSkipPaidCredits: true,
      });
    }
  };

  const handleRunWarmup = async (accountId?: string) => {
    setRunningId(accountId ?? "__all__");
    try {
      const outcomes = await api.runCodexWarmupNow(accountId);
      const triggered = outcomes.filter((o) => o.triggered);
      if (triggered.length === 0) {
        const summaryReason =
          outcomes.find((o) => !o.reason.includes("已激活"))?.reason ??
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
          <span className="section-label">定时 / 重置预热（提前点亮 5 小时额度计时）</span>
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
                发送极小请求提前开启 5h 窗口计时，内置防超额保护，绝不消耗付费额度
              </div>
            </div>
            <button
              type="button"
              className={`mg-switch ${settings.codexWarmupEnabled ? "on" : ""}`}
              onClick={() =>
                void applySettingPatch({
                  codexWarmupEnabled: !settings.codexWarmupEnabled,
                  codexWarmupSkipPaidCredits: true,
                })
              }
              aria-label="启用定时或重置预热"
            />
          </div>

          {settings.codexWarmupEnabled && (
            <>
              <div className="mg-row px-4 py-3 flex flex-wrap items-center justify-between gap-3">
                <div>
                  <div className="text-sm font-medium">预热时机</div>
                  <div className="mt-0.5" style={{ color: "var(--muted)" }}>
                    {warmupMode === "on_reset"
                      ? "每次 5 小时额度重置归零后自动点亮"
                      : "每天到设定时间再点亮，对齐你的开工时段"}
                  </div>
                </div>
                <div className="flex items-center gap-2">
                  <SegmentedControl
                    value={warmupMode}
                    onChange={handleModeChange}
                    options={[
                      { value: "on_reset", label: "重置即亮" },
                      { value: "daily", label: "每天定时" },
                    ]}
                  />
                  {warmupMode === "daily" && (
                    <input
                      type="time"
                      value={settings.codexWarmupDailyTime || "08:30"}
                      onChange={(e) =>
                        void applySettingPatch({
                          codexWarmupDailyTime: e.target.value,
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
                    void applySettingPatch({ codexWarmupScope: scope })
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
              className={`mg-switch ${settings.codexWarmupRelayEnabled ? "on" : ""}`}
              onClick={() =>
                void applySettingPatch({
                  codexWarmupRelayEnabled: !settings.codexWarmupRelayEnabled,
                  codexWarmupChainThreshold: relayThreshold,
                  codexWarmupSkipPaidCredits: true,
                })
              }
              aria-label="启用多号接力预热"
            />
          </div>

          {settings.codexWarmupRelayEnabled && (
            <div className="mg-row px-4 py-3 flex flex-wrap items-center justify-between gap-3">
              <div>
                <div className="text-sm font-medium">接力阈值</div>
                <div className="mt-0.5" style={{ color: "var(--muted)" }}>
                  {enabledCodexCount < 2
                    ? "当前已启用账号不足 2 个，新增或启用备用号后自动接力"
                    : "以当前活跃号为链首依次接力；前号周额度耗尽时也会自动接力"}
                </div>
              </div>
              <select
                value={relayThreshold}
                onChange={(e) =>
                  void applySettingPatch({
                    codexWarmupChainThreshold: Number(e.target.value),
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
              const cannotManual = st.decision.reason.includes("登录态失效");
              const rem = st.hourlyRemainingPercent;
              const used =
                rem !== null ? Math.min(100, Math.max(0, 100 - rem)) : null;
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
                      {rem !== null && used !== null && (
                        <span
                          className="text-[11px] font-mono-num shrink-0"
                          style={{ color: "var(--muted)" }}
                        >
                          5h 已用 {used}% · 剩 {rem}%
                        </span>
                      )}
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

      <div className="space-y-1.5">
        <div className="px-1 section-label">额度耗尽时</div>
        <div className="mg-group text-xs">
          {(
            [
              [
                "notify_only",
                "仅提醒（默认）",
                "额度用尽时通知提醒，由你手动切换账号",
              ],
              [
                "reload_appserver",
                "自动切号并重载服务",
                "自动切到下一个有额度账号，后台无感重载不关窗口",
              ],
              [
                "next_session",
                "下次新对话生效",
                "后台静默换号，不打断当前正在进行的对话",
              ],
            ] as const
          ).map(([val, title, desc]) => (
            <label
              key={val}
              className="mg-row mg-row-head px-4 py-2.5 flex items-center justify-between gap-4 cursor-pointer"
            >
              <div>
                <div className="text-sm font-medium">{title}</div>
                <div className="mt-0.5" style={{ color: "var(--muted)" }}>
                  {desc}
                </div>
              </div>
              <input
                type="radio"
                name="auto-switch-policy"
                checked={settings.autoSwitchPolicy === val}
                onChange={() => onUpdate({ autoSwitchPolicy: val })}
                style={{ accentColor: "var(--fg)" }}
              />
            </label>
          ))}

          {probe.os === "windows" && (
            <div className="mg-row px-4 py-2.5 flex items-center justify-between gap-4">
              <div>
                <div className="text-sm font-medium">
                  重载超时自动重开 Codex 桌面端
                </div>
                <div className="mt-0.5" style={{ color: "var(--muted)" }}>
                  关闭时绝不自动关闭窗口，仅提示手动重启
                </div>
              </div>
              <button
                type="button"
                className={`mg-switch ${settings.windowsAutoReopenCodex ? "on" : ""}`}
                onClick={() =>
                  onUpdate({
                    windowsAutoReopenCodex: !settings.windowsAutoReopenCodex,
                  })
                }
                aria-label="允许超时重开"
              />
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
