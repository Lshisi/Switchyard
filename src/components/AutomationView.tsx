import { useCallback, useEffect, useState } from "react";
import { Play, RefreshCw } from "lucide-react";
import { api, maskEmail } from "../lib/api";
import type {
  AccountWarmupStatus,
  AppSettings,
  EnvironmentProbe,
} from "../types/domain";
import { SegmentedControl } from "./SegmentedControl";

interface Props {
  probe: EnvironmentProbe;
  settings: AppSettings;
  masked: boolean;
  onUpdate: (patch: Partial<AppSettings>) => void;
  onAfterWarmup: () => void;
  onNotify: (msg: string) => void;
}

type WarmupMode = "on_reset" | "daily";

export function AutomationView({
  probe,
  settings,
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

  const loadStatuses = useCallback(() => {
    api
      .evaluateCodexWarmupStatus()
      .then(setStatuses)
      .catch(() => {});
  }, []);

  useEffect(() => {
    loadStatuses();
  }, [
    loadStatuses,
    settings.codexWarmupEnabled,
    settings.codexWarmupOnReset,
    settings.codexWarmupDailyTime,
    settings.codexWarmupChainThreshold,
  ]);

  const handleModeChange = (mode: WarmupMode) => {
    if (mode === "on_reset") {
      onUpdate({
        codexWarmupOnReset: true,
        codexWarmupDailyTime: "",
        codexWarmupSkipPaidCredits: true,
      });
    } else {
      onUpdate({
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
        onNotify(outcomes[0]?.reason ?? "当前没有需要预热的账号");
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
          <span className="section-label">自动预热（提前点亮 5 小时额度计时）</span>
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
              <div className="text-sm font-medium">启用自动预热</div>
              <div className="mt-0.5" style={{ color: "var(--muted)" }}>
                发送极小请求提前开启 5h 窗口计时，内置防超额保护，绝不消耗付费额度
              </div>
            </div>
            <button
              type="button"
              className={`mg-switch ${settings.codexWarmupEnabled ? "on" : ""}`}
              onClick={() =>
                onUpdate({
                  codexWarmupEnabled: !settings.codexWarmupEnabled,
                  codexWarmupSkipPaidCredits: true,
                })
              }
              aria-label="启用自动预热"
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
                        onUpdate({ codexWarmupDailyTime: e.target.value })
                      }
                      className="mg-input h-[28px] px-2 font-mono-num"
                    />
                  )}
                </div>
              </div>

              {statuses.length > 1 && (
                <div className="mg-row px-4 py-3 flex flex-wrap items-center justify-between gap-3">
                  <div>
                    <div className="text-sm font-medium">多号错峰</div>
                    <div className="mt-0.5" style={{ color: "var(--muted)" }}>
                      避免多个账号同时开窗浪费额度
                    </div>
                  </div>
                  <select
                    value={settings.codexWarmupChainThreshold}
                    onChange={(e) =>
                      onUpdate({
                        codexWarmupChainThreshold: Number(e.target.value),
                      })
                    }
                    className="mg-select"
                  >
                    <option value={0}>同时预热（不错峰）</option>
                    <option value={30}>前号用到 30% 再亮下一个</option>
                    <option value={50}>前号用到 50% 再亮下一个</option>
                    <option value={70}>前号用到 70% 再亮下一个</option>
                  </select>
                </div>
              )}
            </>
          )}
        </div>
      </div>

      {statuses.length > 0 && (
        <div className="space-y-1.5">
          <div className="px-1 section-label">账号状态</div>
          <div className="mg-group text-xs">
            {statuses.map((st) => {
              const cannotManual = st.decision.reason.includes("登录态失效");
              return (
                <div
                  key={st.accountId}
                  className="mg-row px-4 py-2.5 flex flex-wrap items-center justify-between gap-2"
                >
                  <div className="min-w-0">
                    <div className="font-medium truncate">
                      {maskEmail(st.email, masked)}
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
