import { Check, Clock, KeyRound, LogIn, LogOut, RefreshCw, Trash2 } from "lucide-react";
import { formatResetTime, maskEmail, statusDotColor } from "../../lib/format";
import type { AccountSummary, QuotaGroupSummary } from "../../types/domain";

interface FamilyQuotaPair {
  label: string;
  h5: QuotaGroupSummary | null;
  weekly: QuotaGroupSummary | null;
}

function buildFamilyPairs(groups: QuotaGroupSummary[]): FamilyQuotaPair[] {
  const gemini: FamilyQuotaPair = { label: "Gemini", h5: null, weekly: null };
  const claude: FamilyQuotaPair = { label: "Claude", h5: null, weekly: null };

  for (const g of groups) {
    const lower = g.groupName.toLowerCase();
    const target =
      lower.includes("claude") || lower.includes("gpt") ? claude : gemini;
    if (lower.includes("5h")) {
      target.h5 = g;
    } else if (lower.includes("周") || lower.includes("week")) {
      target.weekly = g;
    } else if (!target.h5) {
      target.h5 = g;
    }
  }
  return [gemini, claude];
}

interface Props {
  account: AccountSummary;
  masked: boolean;
  isSwitching: boolean;
  isRefreshing: boolean;
  discovering: boolean;
  onToggleEnabled: (acc: AccountSummary) => void;
  onRefreshQuota: (acc: AccountSummary) => void;
  onOpenNotes: (acc: AccountSummary) => void;
  onLogout: (account: AccountSummary) => void;
  onDelete: (id: string, email: string) => void;
  onSwitch: (acc: AccountSummary) => void;
  onDiscoverLocal: () => void;
  onOAuthAuthorize: (expectedEmail: string) => void;
}

/** Antigravity 账号行展示，与 Codex 账号行保持一致的活跃态与切换交互。 */
export function AntigravityAccountRow({
  account: acc,
  masked,
  isSwitching,
  isRefreshing,
  discovering,
  onToggleEnabled,
  onRefreshQuota,
  onOpenNotes,
  onLogout,
  onDelete,
  onSwitch,
  onDiscoverLocal,
  onOAuthAuthorize,
}: Props) {
  const hasQuota = acc.quotaGroups.length > 0;
  const pairs = buildFamilyPairs(acc.quotaGroups);
  const [geminiPair] = pairs;

  const tags = [
    acc.note ?? "",
    acc.hasPassword ? "密码" : "",
    acc.has2fa ? "2FA" : "",
  ]
    .filter(Boolean)
    .join(" · ");

  const lowestPct = acc.quotaGroups.reduce<number | null>(
    (min, g) =>
      min === null ? g.remainingPercent : Math.min(min, g.remainingPercent),
    null,
  );
  const dotClass =
    !acc.hasOauthCredential || acc.requiresReauth
      ? "dot-warn"
      : acc.isActive
        ? "dot-live"
        : lowestPct !== null && lowestPct <= 15
          ? "dot-warn"
          : "dot-idle";

  const g5Reset = formatResetTime(geminiPair.h5?.resetAt);
  const gWkReset = formatResetTime(geminiPair.weekly?.resetAt);
  const resetParts = [g5Reset, gWkReset].filter(Boolean);
  const resetTip = [
    g5Reset ? `5h 窗口 ${g5Reset}后重置` : "",
    gWkReset ? `周窗口 ${gWkReset}后重置` : "",
  ]
    .filter(Boolean)
    .join(" · ");

  return (
    <div
      className={`mg-row px-4 py-3 space-y-2.5 transition-opacity ${
        acc.enabled ? "" : "opacity-60"
      }`}
    >
      <div className="flex items-center justify-between gap-3">
        <div className="flex items-center gap-2.5 min-w-0 flex-1">
          <button
            type="button"
            role="checkbox"
            aria-checked={acc.enabled}
            title={acc.enabled ? "已启用，点击禁用" : "已禁用，点击启用"}
            onClick={() => onToggleEnabled(acc)}
            className="w-4 h-4 rounded-full flex items-center justify-center shrink-0 transition-colors cursor-pointer"
            style={{
              background: acc.enabled ? "var(--fg)" : "transparent",
              border: acc.enabled
                ? "1.5px solid var(--fg)"
                : "1.5px solid var(--line)",
              color: "var(--bg)",
            }}
          >
            {acc.enabled && <Check size={10} strokeWidth={3} />}
          </button>
          <span className={dotClass} />
          <span className="text-sm font-medium truncate">
            {maskEmail(acc.email, masked)}
          </span>
          {acc.planType && (
            <span
              className="text-xs shrink-0"
              style={{ color: "var(--muted)" }}
            >
              {acc.planType}
            </span>
          )}
          {tags && (
            <span
              className="text-xs truncate hidden sm:inline"
              style={{ color: "var(--placeholder)" }}
            >
              · {tags}
            </span>
          )}
        </div>

        <div className="flex items-center gap-1 shrink-0">
          {acc.hasOauthCredential && (
            <button
              type="button"
              disabled={isRefreshing}
              className="mg-icon-btn"
              title={isRefreshing ? "正在刷新额度…" : "刷新额度"}
              onClick={() => onRefreshQuota(acc)}
            >
              <RefreshCw
                size={13}
                className={isRefreshing ? "animate-spin" : ""}
              />
            </button>
          )}
          <button
            type="button"
            className="mg-icon-btn"
            title="密码 / 2FA 备注"
            onClick={() => onOpenNotes(acc)}
          >
            <KeyRound size={13} />
          </button>
          {acc.hasOauthCredential && (
            <button
              type="button"
              disabled={isRefreshing || isSwitching}
              className="mg-icon-btn"
              title="退出登录（保留账号）"
              aria-label="退出登录"
              onClick={() => onLogout(acc)}
            >
              <LogOut size={13} />
            </button>
          )}
          <button
            type="button"
            className="mg-icon-btn"
            title="删除账号"
            onClick={() => onDelete(acc.id, acc.email)}
          >
            <Trash2 size={13} />
          </button>
          {!acc.hasOauthCredential ? (
            <>
              {acc.isActive && !acc.requiresReauth && (
                <button
                  type="button"
                  disabled={discovering}
                  className="mg-pill ml-0.5"
                  onClick={onDiscoverLocal}
                >
                  {discovering ? "导入中…" : "导入本机"}
                </button>
              )}
              <button
                type="button"
                className="mg-pill mg-pill-primary ml-0.5"
                onClick={() => onOAuthAuthorize(acc.email)}
              >
                <LogIn size={12} />
                {acc.requiresReauth ? "重新授权" : "官方授权"}
              </button>
            </>
          ) : acc.requiresReauth ? (
            <button
              type="button"
              className="mg-pill ml-0.5"
              onClick={() => onOAuthAuthorize(acc.email)}
            >
              重新授权
            </button>
          ) : (
            <button
              type="button"
              disabled={isSwitching || !acc.enabled}
              className={`mg-pill ml-0.5 ${acc.isActive ? "mg-pill-primary" : ""}`}
              onClick={() => onSwitch(acc)}
            >
              {isSwitching ? "切换中…" : acc.isActive ? "活跃中" : "切换"}
            </button>
          )}
        </div>
      </div>

      <div className="pl-[26px] flex flex-wrap items-center justify-between gap-2 text-xs">
        <div className="flex flex-wrap items-center gap-2 min-w-0">
          {isRefreshing ? (
            <span style={{ color: "var(--muted)" }}>
              正在通过官方 agy 刷新额度…
            </span>
          ) : !acc.hasOauthCredential && acc.requiresReauth ? (
            <span style={{ color: "var(--muted)" }}>已退出登录 · 账号资料已保留</span>
          ) : !acc.enabled ? (
            <span style={{ color: "var(--muted)" }}>
              已禁用 · 不参与批量刷新
            </span>
          ) : !acc.hasOauthCredential ? (
            <span style={{ color: "var(--amber)" }}>
              {acc.isActive
                ? "本机已登录 · 可直接「导入本机」或「官方授权」保存凭据"
                : "未导入登录态 · 可点击「官方授权」或切到桌面端后点「导入本机」"}
            </span>
          ) : acc.requiresReauth ? (
            <span className="truncate" style={{ color: "var(--amber)" }}>
              {acc.reauthReason ?? "登录凭据已失效，请重新授权"}
            </span>
          ) : hasQuota ? (
            pairs.map((pair) => {
              const p5 = pair.h5?.remainingPercent ?? null;
              const pW = pair.weekly?.remainingPercent ?? null;
              const r5 = formatResetTime(pair.h5?.resetAt);
              const rW = formatResetTime(pair.weekly?.resetAt);
              const minP =
                p5 !== null && pW !== null
                  ? Math.min(p5, pW)
                  : (p5 ?? pW);
              const tip = `${pair.label} · 5h: ${p5 ?? "—"}%${r5 ? ` (重置 ${r5})` : ""} · 周: ${pW ?? "—"}%${rW ? ` (重置 ${rW})` : ""}`;
              return (
                <span
                  key={pair.label}
                  title={tip}
                  className="inline-flex items-center gap-1.5 px-2.5 py-0.5 rounded-full font-mono-num"
                  style={{
                    background: "var(--card-2)",
                    border: "1px solid var(--line-2)",
                    color: "var(--fg)",
                  }}
                >
                  <span
                    className="w-1.5 h-1.5 rounded-full shrink-0"
                    style={{ background: statusDotColor(minP) }}
                  />
                  <span style={{ color: "var(--muted)" }}>{pair.label}</span>
                  <span>
                    <span
                      className="text-[11px] mr-0.5"
                      style={{ color: "var(--muted)" }}
                    >
                      5h
                    </span>
                    <strong className="font-medium">
                      {p5 !== null ? `${p5}%` : "—"}
                    </strong>
                  </span>
                  <span style={{ color: "var(--line)" }}>·</span>
                  <span>
                    <span
                      className="text-[11px] mr-0.5"
                      style={{ color: "var(--muted)" }}
                    >
                      周
                    </span>
                    <strong className="font-medium">
                      {pW !== null ? `${pW}%` : "—"}
                    </strong>
                  </span>
                </span>
              );
            })
          ) : (
            <span style={{ color: "var(--muted)" }}>
              {acc.isActive
                ? "本机已登录 · 点击右上刷新图标读取额度"
                : "尚未读取额度"}
            </span>
          )}
        </div>

        {hasQuota &&
          !isRefreshing &&
          acc.enabled &&
          !acc.requiresReauth &&
          resetParts.length > 0 && (
            <span
              className="inline-flex items-center gap-1 font-mono-num text-[11px] shrink-0"
              style={{ color: "var(--muted)" }}
              title={resetTip || "预计重置倒计时"}
            >
              <Clock size={11} className="shrink-0 opacity-70" />
              <span>{resetParts.join(" · ")}</span>
            </span>
          )}
      </div>
    </div>
  );
}
