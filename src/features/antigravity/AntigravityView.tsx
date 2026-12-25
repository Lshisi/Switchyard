import { useEffect, useState } from "react";
import { Download, ExternalLink, LogIn, Plus, UserPlus } from "lucide-react";
import { EmptyState } from "../../components/EmptyState";
import { api } from "../../lib/api";
import { maskEmail } from "../../lib/format";
import type { AccountSummary, ConfigBackupRecord } from "../../types/domain";
import { OAuthLoginModal } from "../oauth/OAuthLoginModal";
import { AgyCliInstallBanner } from "./AgyCliInstallBanner";
import { AntigravityAccountRow } from "./AntigravityAccountRow";
import { ManualAntigravityAccountModal } from "./ManualAntigravityAccountModal";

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

/** 本机身份以官方状态为准，独立账号的额度和授权不代表桌面端已登录。 */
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
  const [oauthModal, setOauthModal] = useState<{
    open: boolean;
    expectedEmail?: string | null;
  }>({ open: false, expectedEmail: null });
  const [discovering, setDiscovering] = useState(false);
  const [switchingId, setSwitchingId] = useState<string | null>(null);
  const [refreshingIds, setRefreshingIds] = useState<Set<string>>(
    () => new Set(),
  );

  const [localEmail, setLocalEmail] = useState<string | null>();
  const [statusFailed, setStatusFailed] = useState(false);
  const [statusAttempt, setStatusAttempt] = useState(0);

  // 切回窗口或完成授权、切换后重新查询，丢弃旧请求的结果。
  useEffect(() => {
    let current = true;
    setLocalEmail(undefined);
    setStatusFailed(false);
    if (oauthModal.open || switchingId) return;
    void api.antigravityLocalLoginEmail().then(
      (email) => { if (current) setLocalEmail(email); },
      () => { if (current) setStatusFailed(true); },
    );
    const refresh = () => setStatusAttempt((n) => n + 1);
    window.addEventListener("focus", refresh);
    return () => {
      current = false;
      window.removeEventListener("focus", refresh);
    };
  }, [oauthModal.open, switchingId, statusAttempt]);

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

  // 当前账号直接打开客户端，其他账号沿用切换流程并核对官方返回的邮箱。
  const handleSwitch = async (acc: AccountSummary) => {
    if (switchingId) return;
    if (!acc.hasOauthCredential) {
      if (acc.isActive) await handleDiscoverLocal();
      else setOauthModal({ open: true, expectedEmail: acc.email });
      return;
    }
    setSwitchingId(acc.id);
    try {
      const matches = (email: string | null) =>
        email?.trim().toLowerCase() === acc.email.trim().toLowerCase();
      if (matches(await api.antigravityLocalLoginEmail())) {
        await handleLaunchDesktop();
        return;
      }
      const res = await api.switchAntigravityAccount(acc.id, false).catch((err) => {
        if (!String(err).includes("活跃对话")) throw err;
        if (!window.confirm("Antigravity 正在进行对话，仍要重启桌面端并切换账号吗？")) return null;
        return api.switchAntigravityAccount(acc.id, true);
      });
      if (!res) return;
      onAccountsChange(res.accounts);
      onBackupsChange(res.backups);
      onRefreshLogs();
      if (res.reload.needsManualRestart) {
        onNotify(res.reload.message);
        return;
      }
      const email = await api.antigravityLocalLoginEmail();
      onNotify(matches(email)
        ? `已确认本机登录账号为 ${maskEmail(acc.email, masked)}`
        : "桌面端已启动，但官方 agy 未确认目标账号登录。请检查客户端登录状态。");
    } catch (err) {
      onNotify(String(err));
    } finally {
      setSwitchingId(null);
    }
  };

  const handleRefreshQuota = async (acc: AccountSummary) => {
    if (!acc.hasOauthCredential) {
      onNotify("请先通过「官方授权」或「导入本机」保存登录态后再刷新额度");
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

  // 仅启动现有桌面端，不触发重复授权或强制重启。
  const handleLaunchDesktop = async () => {
    try {
      await api.openAntigravityDesktop();
      onRefreshLogs();
      onNotify("正在启动 Antigravity 桌面端");
    } catch (err) {
      onNotify(String(err));
    }
  };

  const handleAddManual = async (payload: {
    email: string;
    planType: string;
    note?: string;
  }) => {
    try {
      const created = await api.createAccount({
        platform: "antigravity_desktop",
        email: payload.email,
        planType: payload.planType,
        note: payload.note,
      });
      onAccountsChange([created, ...accounts]);
      onNotify(`已添加账号 ${created.email}`);
    } catch (err) {
      onNotify(String(err));
      throw err;
    }
  };

  // 退出只移除 Switchyard 保存的授权，保留账号和独立客户端会话。
  const handleLogout = async (acc: AccountSummary) => {
    const email = maskEmail(acc.email, masked);
    if (!window.confirm(`退出 ${email} 在 Switchyard 中的登录？\n账号、密码、2FA 和备注会保留，官方客户端不受影响。`)) return;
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
        <span className="section-label">Antigravity 桌面端</span>
        <div className="flex flex-wrap items-center gap-1.5">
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
            onClick={() => setOauthModal({ open: true, expectedEmail: null })}
          >
            <LogIn size={13} />
            官方授权
          </button>
          <button
            type="button"
            className="mg-icon-btn"
            title="手动登记账号"
            onClick={() => setShowAdd(true)}
          >
            <Plus size={14} />
          </button>
        </div>
      </div>

      <AgyCliInstallBanner
        onNotify={onNotify}
        onInstalled={() => {
          setStatusAttempt((n) => n + 1);
          onRefreshLogs();
          onRefreshAll?.();
        }}
      />

      {statusFailed && (
        <button className="mg-pill self-start" onClick={() => setStatusAttempt((n) => n + 1)}>
          无法确认本机登录状态，点击重试
        </button>
      )}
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
                  官方授权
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
          agyAccounts.map((acc) => (
            <AntigravityAccountRow
              key={acc.id}
              account={{ ...acc, isActive: !!localEmail && localEmail.toLowerCase() === acc.email.trim().toLowerCase() }}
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

      <ManualAntigravityAccountModal
        open={showAdd}
        onClose={() => setShowAdd(false)}
        onSubmit={handleAddManual}
      />

      <OAuthLoginModal
        open={oauthModal.open}
        provider="antigravity"
        expectedEmail={oauthModal.expectedEmail}
        onClose={() => setOauthModal({ open: false, expectedEmail: null })}
        onSuccess={(nextAccounts, email) => {
          if (nextAccounts) onAccountsChange(nextAccounts);
          else onRefreshAll?.();
          onRefreshLogs();
          onNotify(
            email
              ? `已完成 ${maskEmail(email, masked)} 的官方授权`
              : "已完成官方授权，可点击「切换」打开桌面端",
          );
        }}
        onNotify={onNotify}
      />
    </div>
  );
}
