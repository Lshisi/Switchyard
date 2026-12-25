import { useEffect, useState } from "react";
import {
  ChevronDown,
  Copy,
  ExternalLink,
  Eye,
  EyeOff,
  RefreshCw,
  X,
} from "lucide-react";
import { api } from "../lib/api";
import type {
  AccountSecretNote,
  AccountSummary,
  TotpCodeResult,
} from "../types/domain";

interface Props {
  account: AccountSummary | null;
  clipboardClearSeconds: number;
  onClose: () => void;
  onSaved: (updated: AccountSummary) => void;
  onNotify: (msg: string) => void;
}

const EMPTY_SECRET: AccountSecretNote = {
  accountPassword: null,
  twoFactorSecret: null,
  mailUrl: null,
  phoneNumber: null,
  auxEmail: null,
  updatedAt: null,
};

export function AccountNotesModal({
  account,
  clipboardClearSeconds,
  onClose,
  onSaved,
  onNotify,
}: Props) {
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [note, setNote] = useState("");
  const [secret, setSecret] = useState<AccountSecretNote>(EMPTY_SECRET);
  const [showPass, setShowPass] = useState(false);
  const [showTotp, setShowTotp] = useState(false);
  const [totpOpen, setTotpOpen] = useState(true);
  const [totpResult, setTotpResult] = useState<TotpCodeResult | null>(null);
  const [totpError, setTotpError] = useState<string | null>(null);

  useEffect(() => {
    if (!account) return;
    let active = true;
    setLoading(true);
    setShowPass(false);
    setShowTotp(false);
    setTotpResult(null);
    setTotpError(null);

    api
      .getAccountNotes(account.id)
      .then((payload) => {
        if (!active) return;
        setNote(payload.note ?? "");
        setSecret(payload.secretNote);
      })
      .catch((err) => {
        if (!active) return;
        onNotify(`读取安全备注失败: ${String(err)}`);
      })
      .finally(() => {
        if (active) setLoading(false);
      });

    return () => {
      active = false;
    };
  }, [account, onNotify]);

  useEffect(() => {
    if (!account) return;
    const raw = secret.twoFactorSecret?.trim() ?? "";
    if (!raw) {
      setTotpResult(null);
      setTotpError(null);
      return;
    }

    let cancelled = false;
    const refresh = () => {
      api
        .computeTotp(raw)
        .then((res) => {
          if (!cancelled) {
            setTotpResult(res);
            setTotpError(null);
          }
        })
        .catch((err) => {
          if (!cancelled) {
            setTotpResult(null);
            setTotpError(String(err));
          }
        });
    };

    refresh();
    const timer = window.setInterval(refresh, 1000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [account, secret.twoFactorSecret]);

  if (!account) return null;

  const copyValue = async (value: string | null | undefined, label: string, sensitive = false) => {
    const text = value?.trim();
    if (!text) {
      onNotify(`${label}为空`);
      return;
    }
    try {
      await navigator.clipboard.writeText(text);
      onNotify(
        sensitive && clipboardClearSeconds > 0
          ? `已复制${label}（${clipboardClearSeconds}s 后建议清空）`
          : `已复制${label}`,
      );
      if (sensitive && clipboardClearSeconds > 0) {
        window.setTimeout(() => {
          navigator.clipboard
            .readText()
            .then((cur) => {
              if (cur === text) {
                return navigator.clipboard.writeText("");
              }
              return undefined;
            })
            .catch(() => {});
        }, clipboardClearSeconds * 1000);
      }
    } catch {
      onNotify(`复制${label}失败`);
    }
  };

  const inferMailUrl = () => {
    const email = account.email.toLowerCase();
    const inferred = email.endsWith("@gmail.com")
      ? "https://mail.google.com/mail/u/0/"
      : email.endsWith("@outlook.com") || email.endsWith("@hotmail.com")
        ? "https://outlook.live.com/mail/"
        : `https://webmail.${email.split("@")[1] ?? "example.com"}`;
    setSecret((prev) => ({ ...prev, mailUrl: inferred }));
    onNotify("已按邮箱域名自动填充");
  };

  const handleOpenMail = async () => {
    const url = secret.mailUrl?.trim();
    if (!url) {
      onNotify("请先填写邮件查询网页地址");
      return;
    }
    try {
      await api.openExternalUrl(url);
    } catch (err) {
      onNotify(`打开链接失败: ${String(err)}`);
    }
  };

  const handleSave = async () => {
    setSaving(true);
    try {
      const updated = await api.saveAccountNotes({
        accountId: account.id,
        note: note.trim() || null,
        secretNote: secret,
      });
      onSaved(updated);
      onNotify("已保存账号备注");
      onClose();
    } catch (err) {
      onNotify(`保存失败: ${String(err)}`);
    } finally {
      setSaving(false);
    }
  };

  const platformLabel =
    account.platform === "codex" ? "Codex" : "Antigravity 桌面端";

  return (
    <div
      className="fixed inset-0 z-[60] flex items-center justify-center p-4 mg-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="mg-sheet w-full max-w-[460px] max-h-[88vh] flex flex-col overflow-hidden">
        <div className="px-5 pt-5 pb-3.5 flex items-start justify-between gap-3">
          <div className="min-w-0">
            <div className="flex items-center gap-2">
              <h2 className="text-sm font-semibold tracking-tight m-0">
                账号安全备注
              </h2>
              <span
                className="text-xs px-2 py-0.5 rounded-md"
                style={{ background: "var(--pill)", color: "var(--muted)" }}
              >
                {platformLabel}
              </span>
            </div>
            <p className="text-xs mt-1 mb-0" style={{ color: "var(--muted)" }}>
              为 <span style={{ color: "var(--fg)", fontWeight: 500 }}>{account.email}</span> 管理密码、2FA、邮件查询地址与备注。
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            className="mg-icon-btn shrink-0"
            aria-label="关闭"
          >
            <X size={16} />
          </button>
        </div>

        <div className="px-5 pb-4 space-y-3.5 overflow-y-auto text-xs">
          {loading ? (
            <div className="py-8 text-center" style={{ color: "var(--muted)" }}>
              正在加载…
            </div>
          ) : (
            <>
              <div className="space-y-1.5">
                <label className="block font-medium" style={{ color: "var(--muted)" }}>
                  邮箱
                </label>
                <div className="flex items-center gap-1.5">
                  <input
                    type="text"
                    readOnly
                    value={account.email}
                    className="mg-input flex-1 min-w-0 px-3 py-2 font-medium opacity-90"
                  />
                  <button
                    type="button"
                    className="mg-icon-btn shrink-0"
                    title="复制邮箱"
                    onClick={() => copyValue(account.email, "邮箱")}
                  >
                    <Copy size={14} />
                  </button>
                </div>
              </div>

              <div className="space-y-1.5">
                <label className="block font-medium" style={{ color: "var(--muted)" }}>
                  账号密码
                </label>
                <div className="flex items-center gap-1.5">
                  <input
                    type={showPass ? "text" : "password"}
                    value={secret.accountPassword ?? ""}
                    onChange={(e) =>
                      setSecret((prev) => ({
                        ...prev,
                        accountPassword: e.target.value,
                      }))
                    }
                    placeholder="登录密码或临时密码"
                    className="mg-input flex-1 min-w-0 px-3 py-2"
                  />
                  <button
                    type="button"
                    className="mg-icon-btn shrink-0"
                    title="显示或隐藏密码"
                    onClick={() => setShowPass((v) => !v)}
                  >
                    {showPass ? <EyeOff size={14} /> : <Eye size={14} />}
                  </button>
                  <button
                    type="button"
                    className="mg-icon-btn shrink-0"
                    title="复制密码"
                    onClick={() => copyValue(secret.accountPassword, "密码", true)}
                  >
                    <Copy size={14} />
                  </button>
                </div>
              </div>

              <div className="space-y-2">
                <label className="block font-medium" style={{ color: "var(--muted)" }}>
                  2FA 秘钥
                </label>
                <div className="flex items-center gap-1.5">
                  <input
                    type={showTotp ? "text" : "password"}
                    value={secret.twoFactorSecret ?? ""}
                    onChange={(e) =>
                      setSecret((prev) => ({
                        ...prev,
                        twoFactorSecret: e.target.value,
                      }))
                    }
                    placeholder="Base32 secret 或 otpauth:// 链接"
                    className="mg-input flex-1 min-w-0 px-3 py-2 font-mono-num"
                  />
                  <button
                    type="button"
                    className="mg-icon-btn shrink-0"
                    title="展开或折叠实时验证码"
                    onClick={() => setTotpOpen((v) => !v)}
                  >
                    <ChevronDown
                      size={14}
                      style={{
                        transform: totpOpen ? "rotate(180deg)" : "none",
                        transition: "transform 0.16s ease",
                      }}
                    />
                  </button>
                  <button
                    type="button"
                    className="mg-icon-btn shrink-0"
                    title="显示或隐藏秘钥"
                    onClick={() => setShowTotp((v) => !v)}
                  >
                    {showTotp ? <EyeOff size={14} /> : <Eye size={14} />}
                  </button>
                  <button
                    type="button"
                    className="mg-icon-btn shrink-0"
                    title="复制秘钥"
                    onClick={() => copyValue(secret.twoFactorSecret, "2FA 秘钥", true)}
                  >
                    <Copy size={14} />
                  </button>
                </div>

                {totpOpen && (
                  <div
                    className="px-3.5 py-2.5 rounded-xl space-y-2"
                    style={{
                      background: "var(--card-2)",
                      border: "1px solid var(--line-2)",
                    }}
                  >
                    <div className="flex items-center justify-between gap-2">
                      <div className="flex items-baseline gap-2.5">
                        <span className="text-lg font-semibold font-mono-num tracking-widest">
                          {totpResult
                            ? `${totpResult.code.slice(0, 3)} ${totpResult.code.slice(3)}`
                            : "--- ---"}
                        </span>
                        <span
                          className="font-mono-num"
                          style={{ color: totpError ? "var(--red)" : "var(--muted)" }}
                        >
                          {totpResult
                            ? `${totpResult.remainingSeconds}s`
                            : totpError
                              ? "格式无效"
                              : "未配置"}
                        </span>
                      </div>
                      <button
                        type="button"
                        className="mg-pill"
                        disabled={!totpResult}
                        onClick={() =>
                          copyValue(
                            totpResult?.code,
                            ` 2FA 验证码 (${totpResult?.code ?? ""})`,
                            true,
                          )
                        }
                      >
                        复制验证码
                      </button>
                    </div>
                    <div className="mg-bar-track">
                      <div
                        className="mg-bar-fill"
                        style={{
                          width: totpResult
                            ? `${(totpResult.remainingSeconds / totpResult.period) * 100}%`
                            : "0%",
                          background:
                            totpResult && totpResult.remainingSeconds <= 5
                              ? "var(--red)"
                              : totpResult && totpResult.remainingSeconds <= 10
                                ? "var(--amber)"
                                : "var(--fg)",
                        }}
                      />
                    </div>
                  </div>
                )}
              </div>

              <div className="space-y-1.5">
                <label className="block font-medium" style={{ color: "var(--muted)" }}>
                  邮件查询地址
                </label>
                <div className="flex items-center gap-1.5">
                  <input
                    type="url"
                    value={secret.mailUrl ?? ""}
                    onChange={(e) =>
                      setSecret((prev) => ({ ...prev, mailUrl: e.target.value }))
                    }
                    placeholder="填写可打开的邮件查询网页地址"
                    className="mg-input flex-1 min-w-0 px-3 py-2"
                  />
                  <button
                    type="button"
                    className="mg-icon-btn shrink-0"
                    title="按邮箱域名自动填充"
                    onClick={inferMailUrl}
                  >
                    <RefreshCw size={14} />
                  </button>
                  <button
                    type="button"
                    className="mg-icon-btn shrink-0"
                    title="在浏览器打开"
                    onClick={handleOpenMail}
                  >
                    <ExternalLink size={14} />
                  </button>
                  <button
                    type="button"
                    className="mg-icon-btn shrink-0"
                    title="复制邮件地址"
                    onClick={() => copyValue(secret.mailUrl, "邮件地址")}
                  >
                    <Copy size={14} />
                  </button>
                </div>
              </div>

              <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
                <div className="space-y-1.5">
                  <label className="block font-medium" style={{ color: "var(--muted)" }}>
                    手机号
                  </label>
                  <div className="flex items-center gap-1">
                    <input
                      type="text"
                      value={secret.phoneNumber ?? ""}
                      onChange={(e) =>
                        setSecret((prev) => ({
                          ...prev,
                          phoneNumber: e.target.value,
                        }))
                      }
                      placeholder="绑定手机号"
                      className="mg-input flex-1 min-w-0 px-3 py-2"
                    />
                    <button
                      type="button"
                      className="mg-icon-btn shrink-0"
                      title="复制手机号"
                      onClick={() => copyValue(secret.phoneNumber, "手机号", true)}
                    >
                      <Copy size={14} />
                    </button>
                  </div>
                </div>
                <div className="space-y-1.5">
                  <label className="block font-medium" style={{ color: "var(--muted)" }}>
                    辅助邮箱
                  </label>
                  <div className="flex items-center gap-1">
                    <input
                      type="email"
                      value={secret.auxEmail ?? ""}
                      onChange={(e) =>
                        setSecret((prev) => ({ ...prev, auxEmail: e.target.value }))
                      }
                      placeholder="找回或备用邮箱"
                      className="mg-input flex-1 min-w-0 px-3 py-2"
                    />
                    <button
                      type="button"
                      className="mg-icon-btn shrink-0"
                      title="复制辅助邮箱"
                      onClick={() => copyValue(secret.auxEmail, "辅助邮箱")}
                    >
                      <Copy size={14} />
                    </button>
                  </div>
                </div>
              </div>

              <div className="space-y-1.5">
                <label className="block font-medium" style={{ color: "var(--muted)" }}>
                  其他备注
                </label>
                <textarea
                  rows={2}
                  value={note}
                  onChange={(e) => setNote(e.target.value)}
                  placeholder="展示在账号列表副标题中，例如：主力工作号、节点区域…"
                  className="mg-input w-full px-3 py-2 resize-none"
                />
              </div>
            </>
          )}
        </div>

        <div
          className="px-5 py-3.5 flex items-center justify-end gap-2 text-xs"
          style={{
            borderTop: "1px solid var(--line-2)",
            background: "var(--card-2)",
          }}
        >
          <button type="button" onClick={onClose} className="mg-pill">
            取消
          </button>
          <button
            type="button"
            disabled={loading || saving}
            onClick={handleSave}
            className="mg-pill mg-pill-primary px-4"
          >
            {saving ? "保存中…" : "保存"}
          </button>
        </div>
      </div>
    </div>
  );
}
