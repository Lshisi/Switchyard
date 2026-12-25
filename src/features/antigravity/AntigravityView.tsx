import { useState } from "react";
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
        setOauthModal({ open: true, expectedEmail: acc.email });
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
            onNotify(
              `已切至 ${maskEmail(acc.email, masked)} · ${res.reload.message}`,
            );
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
            官方登录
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
              account={acc}
              masked={masked}
              isSwitching={switchingId === acc.id}
              isRefreshing={refreshingIds.has(acc.id)}
              discovering={discovering}
              onToggleEnabled={handleToggleEnabled}
              onRefreshQuota={handleRefreshQuota}
              onOpenNotes={onOpenNotes}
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
              ? `已完成 ${maskEmail(email, masked)} 的 Antigravity 官方授权`
              : "已完成 Antigravity 官方账号登录并校验",
          );
        }}
        onNotify={onNotify}
      />
    </div>
  );
}
