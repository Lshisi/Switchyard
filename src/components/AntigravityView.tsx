import { useState } from "react";
import {
  Check,
  Clock,
  Download,
  ExternalLink,
  KeyRound,
  Plus,
  RefreshCw,
  Trash2,
  UserPlus,
  X,
} from "lucide-react";
import { api, maskEmail } from "../lib/api";
import type {
  AccountSummary,
  ConfigBackupRecord,
  QuotaGroupSummary,
} from "../types/domain";
import { AgyCliInstallBanner } from "./AgyCliInstallCard";
import { EmptyState } from "./EmptyState";

interface Props {
  accounts: AccountSummary[];
  masked: boolean;
  onAccountsChange: (next: AccountSummary[]) => void;
  onBackupsChange: (next: ConfigBackupRecord[]) => void;
  onRefreshLogs: () => void;
  onRefreshAll?: () => void;
  onOpenNotes: (account: AccountSummary) => void;
  onNotify: (msg: string) => void;
}

interface FamilyQuotaPair {
  label: string;
  h5: QuotaGroupSummary | null;
  weekly: QuotaGroupSummary | null;
}

function statusDotColor(pct: number | null | undefined): string {
  if (pct === null || pct === undefined) return "var(--placeholder)";
  if (pct <= 15) return "var(--red)";
  if (pct <= 35) return "var(--amber)";
  return "var(--green)";
}

function formatResetTime(iso: string | null | undefined): string {
  if (!iso) return "";
  const target = new Date(iso).getTime();
  if (Number.isNaN(target)) return "";
  const diffSec = Math.floor((target - Date.now()) / 1000);
  if (diffSec <= 0) return "now";
  const days = Math.floor(diffSec / 86400);
  const hours = Math.floor((diffSec % 86400) / 3600);
  const mins = Math.floor((diffSec % 3600) / 60);
  if (days > 0) return hours > 0 ? `${days}d ${hours}h` : `${days}d`;
  if (hours > 0) return mins > 0 ? `${hours}h ${mins}m` : `${hours}h`;
  return `${mins}m`;
}

function buildFamilyPairs(groups: QuotaGroupSummary[]): FamilyQuotaPair[] {
  const gemini: FamilyQuotaPair = { label: "Gemini", h5: null, weekly: null };
  const claude: FamilyQuotaPair = { label: "Claude", h5: null, weekly: null };

  for (const g of groups) {
    const lower = g.groupName.toLowerCase();
    const target = lower.includes("claude") || lower.includes("gpt") ? claude : gemini;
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

export function AntigravityView({
  accounts,
  masked,
  onAccountsChange,
  onBackupsChange,
  onRefreshLogs,
  onRefreshAll,
  onOpenNotes,
  onNotify,
}: Props) {
  const [showAdd, setShowAdd] = useState(false);
  const [discovering, setDiscovering] = useState(false);
  const [switchingId, setSwitchingId] = useState<string | null>(null);
  const [refreshingIds, setRefreshingIds] = useState<Set<string>>(
    () => new Set(),
  );
  const [email, setEmail] = useState("");
  const [plan, setPlan] = useState("Google AI Pro");
  const [note, setNote] = useState("");

  const agyAccounts = accounts.filter(
    (a) => a.platform === "antigravity_desktop",
  );

  const handleToggleEnabled = async (acc: AccountSummary) => {
    try {
      const next = await api.setAccountEnabled(acc.id, !acc.enabled);
      onAccountsChange(next);
      onNotify(
        !acc.enabled
          ? `已启用 ${maskEmail(acc.email, masked)}`
          : `已禁用 ${maskEmail(acc.email, masked)}（保留登录态，不参与批量刷新）`,
      );
    } catch (err) {
      onNotify(String(err));
    }
  };

  const handleDiscoverLocal = async () => {
    setDiscovering(true);
    try {
      const next = await api.discoverLocalAntigravityAccount();
      onAccountsChange(next);
      onRefreshLogs();
      onNotify("已导入本机 Antigravity 桌面端登录态");
    } catch (err) {
      onNotify(String(err));
    } finally {
      setDiscovering(false);
    }
  };

  const handleSwitch = async (acc: AccountSummary) => {
    if (!acc.hasOauthCredential) {
      if (acc.isActive) {
        await handleDiscoverLocal();
      } else {
        onNotify(
          "该账号尚未导入登录态：请先在 Antigravity 桌面端切换到此号，再点右上角「导入本机」即可一键切号",
        );
      }
      return;
    }
    setSwitchingId(acc.id);
    try {
      const res = await api.switchAntigravityAccount(acc.id, false);
      onAccountsChange(res.accounts);
      onBackupsChange(res.backups);
      onRefreshLogs();
      onNotify(`已切至 ${maskEmail(acc.email, masked)} · ${res.reload.message}`);
    } catch (err) {
      const msg = String(err);
      if (msg.includes("活跃对话")) {
        const confirmed = window.confirm(
          "检测到 Antigravity 桌面端刚刚有活跃对话，是否仍强制重启桌面端完成切号？",
        );
        if (confirmed) {
          try {
            const res = await api.switchAntigravityAccount(acc.id, true);
            onAccountsChange(res.accounts);
            onBackupsChange(res.backups);
            onRefreshLogs();
            onNotify(`已切至 ${maskEmail(acc.email, masked)} · ${res.reload.message}`);
            return;
          } catch (retryErr) {
            onNotify(String(retryErr));
            return;
          }
        }
      }
      onNotify(msg);
    } finally {
      setSwitchingId(null);
    }
  };

  const handleRefreshQuota = async (acc: AccountSummary) => {
    if (!acc.hasOauthCredential) {
      onNotify("请先导入该账号的本机登录态后再刷新额度");
      return;
    }
    setRefreshingIds((prev) => {
      const next = new Set(prev);
      next.add(acc.id);
      return next;
    });
    try {
      const next = await api.refreshAntigravityQuota(acc.id);
      onAccountsChange(next);
      onNotify(`已更新 ${maskEmail(acc.email, masked)} 额度`);
    } catch (err) {
      onNotify(String(err));
    } finally {
      setRefreshingIds((prev) => {
        const next = new Set(prev);
        next.delete(acc.id);
        return next;
      });
    }
  };

  const handleLaunchDesktop = async () => {
    try {
      await api.openAntigravityDesktop();
      onRefreshLogs();
      onNotify("正在启动 Antigravity 桌面端");
    } catch (err) {
      onNotify(String(err));
    }
  };

  const handleAdd = async () => {
    try {
      const created = await api.createAccount({
        platform: "antigravity_desktop",
        email,
        planType: plan,
        note: note || undefined,
      });
      onAccountsChange([created, ...accounts]);
      setEmail("");
      setNote("");
      setShowAdd(false);
      onNotify(`已添加账号 ${created.email}`);
    } catch (err) {
      onNotify(String(err));
    }
  };

  const handleDelete = async (id: string, targetEmail: string) => {
    try {
      await api.deleteAccount(id);
      onAccountsChange(accounts.filter((a) => a.id !== id));
      onNotify(`已移除账号 ${targetEmail}`);
    } catch (err) {
      onNotify(String(err));
    }
  };

  return (
    <div className="flex-1 flex flex-col gap-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="section-label">Antigravity 桌面端</span>
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            className="mg-pill"
            onClick={handleLaunchDesktop}
          >
            <ExternalLink size={13} />
            启动桌面端
          </button>
          <button
            type="button"
            disabled={discovering}
            className="mg-pill"
            onClick={handleDiscoverLocal}
          >
            <Download size={13} />
            {discovering ? "导入中…" : "导入本机"}
          </button>
          <button
            type="button"
            className="mg-pill"
            onClick={() => setShowAdd(true)}
          >
            <Plus size={14} />
            手动添加
          </button>
        </div>
      </div>

      <AgyCliInstallBanner
        onNotify={onNotify}
        onInstalled={() => {
          onRefreshLogs();
          onRefreshAll?.();
        }}
      />

      <div
        className={`mg-group ${
          agyAccounts.length === 0 ? "flex-1 flex flex-col" : ""
        }`}
      >
        {agyAccounts.length === 0 ? (
          <EmptyState
            icon={<UserPlus size={18} />}
            title="还没有 Antigravity 账号"
            description="导入本机 Antigravity 桌面端当前登录的官方账号，安全切号并管理 5h 与周分组额度、密码与 2FA。"
            action={
              <>
                <button
                  type="button"
                  disabled={discovering}
                  className="mg-pill mg-pill-primary px-3.5"
                  onClick={handleDiscoverLocal}
                >
                  <Download size={13} />
                  {discovering ? "导入中…" : "导入本机已登录账号"}
                </button>
                <button
                  type="button"
                  className="mg-pill px-3.5"
                  onClick={() => setShowAdd(true)}
                >
                  <Plus size={14} />
                  手动登记
                </button>
              </>
            }
          />
        ) : (
          agyAccounts.map((acc) => {
            const isSwitching = switchingId === acc.id;
            const isRefreshing = refreshingIds.has(acc.id);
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
                min === null
                  ? g.remainingPercent
                  : Math.min(min, g.remainingPercent),
              null,
            );
            const dotClass = !acc.hasOauthCredential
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
                      onClick={() => handleToggleEnabled(acc)}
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
                        onClick={() => handleRefreshQuota(acc)}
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
                    <button
                      type="button"
                      className="mg-icon-btn"
                      title="删除账号"
                      onClick={() => handleDelete(acc.id, acc.email)}
                    >
                      <Trash2 size={13} />
                    </button>
                    {!acc.hasOauthCredential ? (
                      acc.isActive ? (
                        <button
                          type="button"
                          disabled={discovering}
                          className="mg-pill mg-pill-primary ml-0.5"
                          onClick={handleDiscoverLocal}
                        >
                          {discovering ? "导入中…" : "导入登录态"}
                        </button>
                      ) : (
                        <button
                          type="button"
                          className="mg-pill ml-0.5"
                          onClick={() => handleSwitch(acc)}
                        >
                          待导入
                        </button>
                      )
                    ) : (
                      <button
                        type="button"
                        disabled={isSwitching || !acc.enabled}
                        className={`mg-pill ml-0.5 ${acc.isActive ? "mg-pill-primary" : ""}`}
                        onClick={() => handleSwitch(acc)}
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
                        正在通过官方 agy 刷新额度…
                      </span>
                    ) : !acc.enabled ? (
                      <span style={{ color: "var(--muted)" }}>
                        已禁用 · 不参与批量刷新
                      </span>
                    ) : !acc.hasOauthCredential ? (
                      <span style={{ color: "var(--amber)" }}>
                        {acc.isActive
                          ? "桌面端当前活跃 · 点击「导入登录态」即可保存并查额度"
                          : "未导入登录态 · 在桌面端登录此号后点「导入本机」"}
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
                            <span style={{ color: "var(--muted)" }}>
                              {pair.label}
                            </span>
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
                          ? "桌面端当前活跃 · 点击右上刷新图标读取额度"
                          : "尚未读取额度"}
                      </span>
                    )}
                  </div>

                  {hasQuota && !isRefreshing && acc.enabled && resetParts.length > 0 && (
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

      {showAdd && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center p-4 mg-backdrop"
          onClick={(e) => {
            if (e.target === e.currentTarget) setShowAdd(false);
          }}
        >
          <div className="mg-sheet w-full max-w-[420px] overflow-hidden">
            <div className="px-5 pt-4 pb-3 flex items-center justify-between gap-2">
              <h2 className="text-sm font-semibold tracking-tight m-0">
                手动登记 Antigravity 账号
              </h2>
              <button
                type="button"
                className="mg-icon-btn"
                onClick={() => setShowAdd(false)}
                aria-label="关闭"
              >
                <X size={16} />
              </button>
            </div>
            <div className="px-5 pb-4 space-y-3 text-xs">
              <div className="space-y-1">
                <label className="block font-medium" style={{ color: "var(--muted)" }}>
                  Google 邮箱
                </label>
                <input
                  value={email}
                  onChange={(e) => setEmail(e.target.value)}
                  placeholder="user@example.com"
                  className="mg-input w-full px-3 py-1.5"
                />
              </div>
              <div className="space-y-1">
                <label className="block font-medium" style={{ color: "var(--muted)" }}>
                  订阅计划
                </label>
                <input
                  value={plan}
                  onChange={(e) => setPlan(e.target.value)}
                  placeholder="Google AI Pro"
                  className="mg-input w-full px-3 py-1.5"
                />
              </div>
              <div className="space-y-1">
                <label className="block font-medium" style={{ color: "var(--muted)" }}>
                  备注（可选）
                </label>
                <input
                  value={note}
                  onChange={(e) => setNote(e.target.value)}
                  placeholder="主力号 / 备用号"
                  className="mg-input w-full px-3 py-1.5"
                />
              </div>
            </div>
            <div
              className="px-5 py-3 flex justify-end gap-2"
              style={{ borderTop: "1px solid var(--line-2)" }}
            >
              <button
                type="button"
                className="mg-pill"
                onClick={() => setShowAdd(false)}
              >
                取消
              </button>
              <button
                type="button"
                className="mg-pill mg-pill-primary px-4"
                onClick={handleAdd}
              >
                保存账号
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
