import {
  Check,
  Clock,
  Download,
  KeyRound,
  Layers,
  LogIn, LogOut,
  RefreshCw,
  Trash2,
  UserPlus,
} from "lucide-react";
import { EmptyState } from "../../components/EmptyState";
import { formatResetTime, maskEmail, statusDotColor } from "../../lib/format";
import type { AccountSummary } from "../../types/domain";

interface Props {
  accounts: AccountSummary[];
  masked: boolean;
  discovering: boolean;
  switchingId: string | null;
  refreshingIds: Set<string>;
  onDiscoverLocal: () => void;
  onOpenOAuth: (expectedEmail?: string | null) => void;
  onToggleEnabled: (acc: AccountSummary) => void;
  onRefreshOne: (acc: AccountSummary) => void;
  onOpenNotes: (acc: AccountSummary) => void;
  onCreateInstanceForAccount: (acc: AccountSummary) => void;
  onLogout: (account: AccountSummary) => void;
  onDeleteAccount: (id: string, email: string) => void;
  onSwitchAccount: (acc: AccountSummary) => void;
}

/** 退出和删除独立展示，已退出账号只允许重新授权及维护资料。 */
export function CodexAccountsTab({
  accounts,
  masked,
  discovering,
  switchingId,
  refreshingIds,
  onDiscoverLocal,
  onOpenOAuth,
  onToggleEnabled,
  onRefreshOne,
  onOpenNotes,
  onCreateInstanceForAccount,
  onLogout,
  onDeleteAccount,
  onSwitchAccount,
}: Props) {
  return (
    <div
      className={`mg-group ${
        accounts.length === 0 ? "flex-1 flex flex-col" : ""
      }`}
    >
      {accounts.length === 0 ? (
        <EmptyState
          icon={<UserPlus size={18} />}
          title="还没有 Codex 账号"
          description="通过官方无痕登录新增账号，或导入本机当前登录的 Codex 账号，实时查看 5 小时与周额度。"
          action={
            <>
              <button
                type="button"
                className="mg-pill mg-pill-primary px-3.5"
                onClick={() => onOpenOAuth(null)}
              >
                <LogIn size={13} />
                官方登录
              </button>
              <button
                type="button"
                disabled={discovering}
                className="mg-pill px-3.5"
                onClick={onDiscoverLocal}
              >
                <Download size={13} />
                {discovering ? "导入中…" : "导入本机"}
              </button>
            </>
          }
        />
      ) : (
        accounts.map((acc) => {
          const isSwitching = switchingId === acc.id;
          const isRefreshing = refreshingIds.has(acc.id);
          const h5 = acc.quota?.hourlyRemainingPercent ?? null;
          const wk = acc.quota?.weeklyRemainingPercent ?? null;
          const hasQuota = h5 !== null || wk !== null;
          const tags = [
            acc.note ?? "",
            acc.hasPassword ? "密码" : "",
            acc.has2fa ? "2FA" : "",
          ]
            .filter(Boolean)
            .join(" · ");

          const dotClass =
            acc.requiresReauth || !acc.hasOauthCredential
              ? "dot-warn"
              : acc.isActive
                ? "dot-live"
                : h5 !== null && h5 <= 15
                  ? "dot-warn"
                  : "dot-idle";

          const r5 = formatResetTime(acc.quota?.hourlyResetAt);
          const rWk = formatResetTime(acc.quota?.weeklyResetAt);
          const resetParts = [r5, rWk].filter(Boolean);
          const resetTip = [
            r5 ? `5h 窗口 ${r5}后重置` : "",
            rWk ? `周窗口 ${rWk}后重置` : "",
            acc.quota?.collectedAt
              ? `更新 ${new Date(acc.quota.collectedAt).toLocaleTimeString()}`
              : "",
          ]
            .filter(Boolean)
            .join(" · ");

          return (
            <div
              key={acc.id}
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
                      className="text-xs shrink-0 capitalize"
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
                  <button
                    type="button"
                    disabled={isRefreshing || !acc.hasOauthCredential}
                    className="mg-icon-btn"
                    title={isRefreshing ? "正在刷新额度…" : "刷新额度"}
                    onClick={() => onRefreshOne(acc)}
                  >
                    <RefreshCw
                      size={13}
                      className={isRefreshing ? "animate-spin" : ""}
                    />
                  </button>
                  <button
                    type="button"
                    className="mg-icon-btn"
                    title="密码 / 2FA 备注"
                    onClick={() => onOpenNotes(acc)}
                  >
                    <KeyRound size={13} />
                  </button>
                  <button
                    type="button"
                    disabled={!acc.hasOauthCredential || !acc.enabled}
                    className="mg-icon-btn"
                    title="创建独立实例"
                    onClick={() => onCreateInstanceForAccount(acc)}
                  >
                    <Layers size={13} />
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
                    onClick={() => onDeleteAccount(acc.id, acc.email)}
                  >
                    <Trash2 size={13} />
                  </button>
                  {acc.requiresReauth || !acc.hasOauthCredential ? (
                    <button
                      type="button"
                      className={`mg-link-btn ml-0.5 ${acc.requiresReauth ? "mg-link-btn-warn" : ""}`}
                      onClick={() => onOpenOAuth(acc.email)}
                    >
                      {acc.requiresReauth ? "重新授权" : "官方授权"}
                    </button>
                  ) : (
                    <button
                      type="button"
                      disabled={isSwitching || !acc.enabled}
                      className={`mg-link-btn ml-0.5 ${acc.isActive ? "mg-link-btn-active" : ""}`}
                      onClick={() => onSwitchAccount(acc)}
                    >
                      {isSwitching
                        ? "切换中…"
                        : acc.isActive
                          ? "活跃中"
                          : "切换"}
                    </button>
                  )}
                </div>
              </div>

              <div className="pl-[26px] flex flex-wrap items-center justify-between gap-2 text-xs">
                <div className="flex flex-wrap items-center gap-2 min-w-0">
                  {isRefreshing ? (
                    <span style={{ color: "var(--muted)" }}>
                      正在刷新额度…
                    </span>
                  ) : !acc.hasOauthCredential && acc.requiresReauth ? (
                    <span style={{ color: "var(--muted)" }}>已退出登录 · 账号资料已保留</span>
                  ) : !acc.enabled ? (
                    <span style={{ color: "var(--muted)" }}>
                      已禁用 · 不参与自动刷新与预热
                    </span>
                  ) : acc.requiresReauth ? (
                    <span
                      className="truncate"
                      style={{ color: "var(--amber)" }}
                    >
                      {acc.reauthReason ?? "登录已失效，请重新授权"}
                    </span>
                  ) : !acc.hasOauthCredential ? (
                    <span style={{ color: "var(--amber)" }}>
                      缺少登录凭据 · 请点击「官方授权」或点右上「导入本机」
                    </span>
                  ) : hasQuota ? (
                    <>
                      <span
                        title={`5h 剩余 ${h5 ?? "—"}%${r5 ? ` · 重置 ${r5}` : ""}`}
                        className="inline-flex items-center gap-1.5 px-2.5 py-0.5 rounded-full font-mono-num"
                        style={{
                          background: "var(--card-2)",
                          border: "1px solid var(--line-2)",
                          color: "var(--fg)",
                        }}
                      >
                        <span
                          className="w-1.5 h-1.5 rounded-full shrink-0"
                          style={{ background: statusDotColor(h5) }}
                        />
                        <span style={{ color: "var(--muted)" }}>5h</span>
                        <strong className="font-medium">
                          {h5 !== null ? `${h5}%` : "—"}
                        </strong>
                      </span>
                      <span
                        title={`周剩余 ${wk ?? "—"}%${rWk ? ` · 重置 ${rWk}` : ""}`}
                        className="inline-flex items-center gap-1.5 px-2.5 py-0.5 rounded-full font-mono-num"
                        style={{
                          background: "var(--card-2)",
                          border: "1px solid var(--line-2)",
                          color: "var(--fg)",
                        }}
                      >
                        <span
                          className="w-1.5 h-1.5 rounded-full shrink-0"
                          style={{ background: statusDotColor(wk) }}
                        />
                        <span style={{ color: "var(--muted)" }}>周</span>
                        <strong className="font-medium">
                          {wk !== null ? `${wk}%` : "—"}
                        </strong>
                      </span>
                      {acc.quotaGroups.map((g) => (
                        <span
                          key={g.groupName}
                          title={`${g.groupName}${g.resetAt ? ` · ${formatResetTime(g.resetAt)}后重置` : ""}`}
                          className="inline-flex items-center gap-1.5 px-2.5 py-0.5 rounded-full font-mono-num"
                          style={{
                            background: "var(--card-2)",
                            border: "1px solid var(--line-2)",
                            color: "var(--fg)",
                          }}
                        >
                          <span
                            className="w-1.5 h-1.5 rounded-full shrink-0"
                            style={{
                              background: statusDotColor(g.remainingPercent),
                            }}
                          />
                          <span style={{ color: "var(--muted)" }}>
                            {g.groupName}
                          </span>
                          {!g.groupName.startsWith("Credits") && (
                            <strong className="font-medium">
                              {g.remainingPercent}%
                            </strong>
                          )}
                        </span>
                      ))}
                    </>
                  ) : (
                    <span style={{ color: "var(--muted)" }}>尚未读取额度</span>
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
        })
      )}
    </div>
  );
}
