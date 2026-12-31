import { useEffect, useRef, useState } from "react";
import { Download, LogIn, UserPlus } from "lucide-react";
import { EmptyState } from "../../components/EmptyState";
import { SegmentedControl } from "../../components/SegmentedControl";
import { api } from "../../lib/api";
import { maskEmail } from "../../lib/format";
import type {
  AccountSummary,
  AppSettings,
  ConfigBackupRecord,
} from "../../types/domain";
import { OAuthLoginModal } from "../oauth/OAuthLoginModal";
import { AgyCliInstallBanner } from "./AgyCliInstallBanner";
import { AntigravityAccountRow } from "./AntigravityAccountRow";
import { AntigravityWarmupTab } from "./AntigravityWarmupTab";

interface Props {
  settings: AppSettings;
  accounts: AccountSummary[];
  masked: boolean;
  clipboardClearSeconds: number;
  onUpdateSettings: (patch: Partial<AppSettings>) => void | Promise<void>;
  onAccountsChange: (next: AccountSummary[]) => void;
  onBackupsChange: (next: ConfigBackupRecord[]) => void;
  onRefreshLogs: () => void;
  onRefreshAll?: () => void;
  onOpenNotes: (account: AccountSummary) => void;
  onNotify: (msg: string) => void;
}

type AntigravitySub = "accounts" | "warmup";

/** Antigravity 账号管理与预热视图：与 Codex 保持一致的子标签结构与零闪烁切换体验。 */
export function AntigravityView({
  settings,
  accounts,
  masked,
  clipboardClearSeconds,
  onUpdateSettings,
  onAccountsChange,
  onBackupsChange,
  onRefreshLogs,
  onRefreshAll,
  onOpenNotes,
  onNotify,
}: Props) {
  const [sub, setSub] = useState<AntigravitySub>("accounts");
  const [oauthModal, setOauthModal] = useState<{
    open: boolean;
    expectedEmail?: string | null;
  }>({ open: false, expectedEmail: null });
  const [discovering, setDiscovering] = useState(false);
  const [switchingId, setSwitchingId] = useState<string | null>(null);
  const [refreshingIds, setRefreshingIds] = useState<Set<string>>(
    () => new Set(),
  );

  const agyAccounts = accounts.filter(
    (a) => a.platform === "antigravity_desktop",
  );
  const activeEmailRef = useRef<string | null>(null);
  activeEmailRef.current =
    agyAccounts.find((a) => a.isActive)?.email.trim().toLowerCase() ?? null;
  const onAccountsChangeRef = useRef(onAccountsChange);
  onAccountsChangeRef.current = onAccountsChange;

  // 进入页面或切回窗口时在后台静默核对本机登录态，仅在外部切号/退出导致状态变化时更新列表，不清空现有 UI。
  useEffect(() => {
    if (oauthModal.open || switchingId) return;
    let disposed = false;

    const syncQuietly = () => {
      void api
        .antigravityLocalLoginEmail()
        .then(async (email) => {
          if (disposed) return;
          const nextCanonical = email?.trim().toLowerCase() ?? null;
          if (nextCanonical !== activeEmailRef.current) {
            const latest = await api.listAccounts();
            if (!disposed) onAccountsChangeRef.current(latest);
          }
        })
        .catch(() => {});
    };

    syncQuietly();
    window.addEventListener("focus", syncQuietly);
    return () => {
      disposed = true;
      window.removeEventListener("focus", syncQuietly);
    };
  }, [oauthModal.open, switchingId]);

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
    if (switchingId) return;
    if (!acc.hasOauthCredential) {
      if (acc.isActive) await handleDiscoverLocal();
      else setOauthModal({ open: true, expectedEmail: acc.email });
      return;
    }
    setSwitchingId(acc.id);
    try {
      const res = await api
        .switchAntigravityAccount(acc.id, false)
        .catch((err) => {
          if (!String(err).includes("活跃对话")) throw err;
          if (
            !window.confirm(
              "Antigravity 正在进行对话，仍要重启桌面端并切换账号吗？",
            )
          ) {
            return null;
          }
          return api.switchAntigravityAccount(acc.id, true);
        });
      if (!res) return;
      onAccountsChange(res.accounts);
      onBackupsChange(res.backups);
      onRefreshLogs();
      onNotify(`已切至 ${maskEmail(acc.email, masked)} · ${res.reload.message}`);
    } catch (err) {
      onRefreshLogs();
      void api
        .listAccounts()
        .then(onAccountsChange)
        .catch(() => {});
      onNotify(String(err));
    } finally {
      setSwitchingId(null);
    }
  };

  const handleRefreshQuota = async (acc: AccountSummary) => {
    if (!acc.hasOauthCredential) {
      onNotify("请先通过「官方登录」或「导入本机」保存登录态后再刷新额度");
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

  // 退出只移除 Switchyard 保存的授权，保留账号和独立客户端会话。
  const handleLogout = async (acc: AccountSummary) => {
    const email = maskEmail(acc.email, masked);
    if (
      !window.confirm(
        `退出 ${email} 在 Switchyard 中的登录？\n账号、密码、2FA 和备注会保留，官方客户端不受影响。`,
      )
    ) {
      return;
    }
    try {
      onAccountsChange(await api.logoutAccount(acc.id));
      onRefreshLogs();
      onNotify(`${email} 已退出登录，可随时重新授权`);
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
        <SegmentedControl
          value={sub}
          onChange={setSub}
          options={[
            { value: "accounts", label: "账号", count: agyAccounts.length },
            { value: "warmup", label: "预热" },
          ]}
        />
        {sub === "accounts" && (
          <div className="flex items-center gap-1.5">
            <button
              type="button"
              disabled={discovering}
              className="mg-pill"
              onClick={handleDiscoverLocal}
            >
              <Download size={12} />
              {discovering ? "导入中…" : "导入本机"}
            </button>
            <button
              type="button"
              className="mg-pill"
              onClick={() => setOauthModal({ open: true, expectedEmail: null })}
            >
              <LogIn size={12} />
              官方登录
            </button>
          </div>
        )}
      </div>

      <AgyCliInstallBanner
        onNotify={onNotify}
        onInstalled={() => {
          onRefreshLogs();
          onRefreshAll?.();
        }}
      />

      {sub === "accounts" && (
        <div
          className={`mg-group ${
            agyAccounts.length === 0 ? "flex-1 flex flex-col" : ""
          }`}
        >
          {agyAccounts.length === 0 ? (
            <EmptyState
              icon={<UserPlus size={18} />}
              title="还没有 Antigravity 账号"
              description="通过官方无痕登录新增账号，或导入本机 Antigravity 桌面端当前登录的账号，统一管理 5h 与周分组额度、密码与 2FA。"
              action={
                <>
                  <button
                    type="button"
                    className="mg-pill mg-pill-primary px-3.5"
                    onClick={() =>
                      setOauthModal({ open: true, expectedEmail: null })
                    }
                  >
                    <LogIn size={13} />
                    官方登录
                  </button>
                  <button
                    type="button"
                    disabled={discovering}
                    className="mg-pill px-3.5"
                    onClick={handleDiscoverLocal}
                  >
                    <Download size={13} />
                    {discovering ? "导入中…" : "导入本机"}
                  </button>
                </>
              }
            />
          ) : (
            agyAccounts.map((acc) => (
              <AntigravityAccountRow
                key={acc.id}
                account={acc}
                masked={masked}
                isSwitching={switchingId === acc.id}
                isRefreshing={refreshingIds.has(acc.id)}
                discovering={discovering}
                onToggleEnabled={handleToggleEnabled}
                onRefreshQuota={handleRefreshQuota}
                onOpenNotes={onOpenNotes}
                onLogout={handleLogout}
                onDelete={handleDelete}
                onSwitch={handleSwitch}
                onDiscoverLocal={handleDiscoverLocal}
                onOAuthAuthorize={(expectedEmail) =>
                  setOauthModal({ open: true, expectedEmail })
                }
              />
            ))
          )}
        </div>
      )}

      {sub === "warmup" && (
        <AntigravityWarmupTab
          settings={settings}
          accounts={agyAccounts}
          masked={masked}
          onUpdate={onUpdateSettings}
          onAfterWarmup={() => {
            onRefreshLogs();
            onRefreshAll?.();
          }}
          onNotify={onNotify}
        />
      )}

      <OAuthLoginModal
        open={oauthModal.open}
        provider="antigravity"
        expectedEmail={oauthModal.expectedEmail}
        targetAccount={
          oauthModal.expectedEmail
            ? (agyAccounts.find(
                (a) =>
                  a.email.trim().toLowerCase() ===
                  oauthModal.expectedEmail?.trim().toLowerCase(),
              ) ?? null)
            : null
        }
        clipboardClearSeconds={clipboardClearSeconds}
        onOpenNotes={onOpenNotes}
        onClose={() => setOauthModal({ open: false, expectedEmail: null })}
        onSuccess={(nextAccounts, email) => {
          if (nextAccounts) onAccountsChange(nextAccounts);
          else onRefreshAll?.();
          onRefreshLogs();
          onNotify(
            email
              ? `已完成 ${maskEmail(email, masked)} 的官方授权`
              : "已完成官方授权",
          );
        }}
        onNotify={onNotify}
      />
    </div>
  );
}
