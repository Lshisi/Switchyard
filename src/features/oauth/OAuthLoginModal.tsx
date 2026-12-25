import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import {
  Check,
  Copy,
  ExternalLink,
  EyeOff,
  KeyRound,
  RefreshCw,
  ShieldCheck,
  X,
} from "lucide-react";
import { api } from "../../lib/api";
import type {
  AccountSecretNote,
  AccountSummary,
  CodexOAuthFinishedEvent,
  PreparedOAuthFlow,
  TotpCodeResult,
} from "../../types/domain";

/** 以官方链接的回调地址为准，官网回调仍需手动输入。 */
function usesLocalCallback(flow: PreparedOAuthFlow) {
  const redirect = new URL(flow.authUrl).searchParams.get("redirect_uri");
  return /^http:\/\/(localhost|127\.0\.0\.1):\d+\/auth\/callback$/.test(redirect ?? "");
}

export type OAuthLoginProvider = "codex" | "antigravity";

interface Props {
  open: boolean;
  provider: OAuthLoginProvider;
  expectedEmail?: string | null;
  targetAccount?: AccountSummary | null;
  clipboardClearSeconds?: number;
  onOpenNotes?: (account: AccountSummary) => void;
  onClose: () => void;
  onSuccess: (accounts?: AccountSummary[], email?: string | null) => void;
  onNotify: (msg: string) => void;
}

/** 仅由用户打开无痕窗口或复制链接，自动回调只接受当前弹窗的登录结果。 */
export function OAuthLoginModal({
  open,
  provider,
  expectedEmail,
  targetAccount,
  clipboardClearSeconds = 30,
  onOpenNotes,
  onClose,
  onSuccess,
  onNotify,
}: Props) {
  const [preparing, setPreparing] = useState(false);
  const [flow, setFlow] = useState<PreparedOAuthFlow | null>(null);
  const [prepareError, setPrepareError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const [openingIncognito, setOpeningIncognito] = useState(false);
  const [callbackInput, setCallbackInput] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [showCodexManual, setShowCodexManual] = useState(false);

  const [manual, setManual] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [finishedError, setFinishedError] = useState(false);
  const [secretNote, setSecretNote] = useState<AccountSecretNote | null>(null);
  const [totpResult, setTotpResult] = useState<TotpCodeResult | null>(null);
  const [copiedField, setCopiedField] = useState<string | null>(null);
  const callbacks = useRef({ onSuccess, onClose });
  callbacks.current = { onSuccess, onClose };
  const flowIdRef = useRef<string | null>(null);
  const completedRef = useRef(false);

  // 为已有账号做官方授权时，在弹窗内直接加载密码与 2FA 便于登录，无需退出授权会话。
  useEffect(() => {
    if (!open || !targetAccount) {
      setSecretNote(null);
      setTotpResult(null);
      setCopiedField(null);
      return;
    }
    let active = true;
    api
      .getAccountNotes(targetAccount.id)
      .then((payload) => {
        if (active) setSecretNote(payload.secretNote);
      })
      .catch(() => {
        if (active) setSecretNote(null);
      });
    return () => {
      active = false;
    };
  }, [open, targetAccount]);

  useEffect(() => {
    const raw = secretNote?.twoFactorSecret?.trim() ?? "";
    if (!open || !raw) {
      setTotpResult(null);
      return;
    }
    let cancelled = false;
    const refresh = () => {
      api
        .computeTotp(raw)
        .then((res) => {
          if (!cancelled) setTotpResult(res);
        })
        .catch(() => {
          if (!cancelled) setTotpResult(null);
        });
    };
    refresh();
    const timer = window.setInterval(refresh, 1000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [open, secretNote?.twoFactorSecret]);

  const cancelActiveFlow = (id: string | null) => {
    if (!id) return;
    if (provider === "codex") {
      void api.cancelCodexOAuthLogin(id).catch(() => {});
    } else {
      void api.cancelAntigravityOAuthLogin(id).catch(() => {});
    }
  };

  // 切换模式或重试会取消旧进程，避免把上一轮回调交给新会话。
  useEffect(() => {
    if (!open) {
      setManual(false);
      return;
    }
    setSubmitting(false);
    setFinishedError(false);
    let disposed = false;
    completedRef.current = false;
    flowIdRef.current = null;
    setFlow(null);
    setPrepareError(null);
    setSubmitError(null);
    setCallbackInput("");
    setCopied(false);
    setShowCodexManual(false);
    setPreparing(true);

    const runPrepare =
      provider === "codex"
        ? api.prepareCodexOAuthLogin(expectedEmail)
        : api.prepareAntigravityOAuthLogin(expectedEmail, manual);

    runPrepare
      .then((prepared) => {
        if (disposed) {
          cancelActiveFlow(prepared.flowId);
          return;
        }
        flowIdRef.current = prepared.flowId;
        setFlow(prepared);
        if (provider !== "antigravity" || !usesLocalCallback(prepared)) return;

        // 等待期间允许取消，不因父组件刷新而重新发起登录。
        void api.submitAntigravityOAuthCallback(prepared.flowId, null).then(
          (accounts) => {
            if (disposed || flowIdRef.current !== prepared.flowId) return;
            completedRef.current = true;
            flowIdRef.current = null;
            callbacks.current.onSuccess(accounts, expectedEmail);
            callbacks.current.onClose();
          },
          (err) => {
            if (disposed || flowIdRef.current !== prepared.flowId) return;
            setFinishedError(true);
            setSubmitError(String(err));
          },
        );
      })
      .catch((err) => {
        if (!disposed) {
          setPrepareError(String(err));
        }
      })
      .finally(() => {
        if (!disposed) setPreparing(false);
      });

    return () => {
      disposed = true;
      if (!completedRef.current && flowIdRef.current) {
        cancelActiveFlow(flowIdRef.current);
        flowIdRef.current = null;
      }
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, provider, expectedEmail, manual, attempt]);

  useEffect(() => {
    if (!open || provider !== "codex") return;
    let disposed = false;
    let unlisten: (() => void) | null = null;

    void listen<CodexOAuthFinishedEvent>(
      "switchyard://codex-oauth-finished",
      (ev) => {
        if (disposed) return;
        const payload = ev.payload;
        if (!flowIdRef.current || payload.flowId !== flowIdRef.current) return;

        if (payload.ok) {
          completedRef.current = true;
          flowIdRef.current = null;
          setSubmitting(false);
          onSuccess(undefined, payload.email);
          onClose();
        } else {
          setSubmitting(false);
          const msg = payload.error ?? "Codex 登录授权未完成";
          if (!msg.includes("已取消")) {
            setSubmitError(msg);
          }
        }
      },
    )
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      })
      .catch(() => {});

    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [open, provider, onClose, onSuccess]);

  if (!open) return null;

  const isCodex = provider === "codex";
  const title = expectedEmail
    ? `重新授权 · ${isCodex ? "Codex" : "Antigravity"}`
    : isCodex
      ? "Codex 官方登录"
      : "Antigravity 官方登录";

  const handleCopyUrl = () => {
    if (!flow) return;
    void navigator.clipboard.writeText(flow.authUrl);
    setCopied(true);
    onNotify("已复制登录链接，可粘贴到无痕或独立浏览器窗口打开");
    window.setTimeout(() => setCopied(false), 1800);
  };

  const handleCopyCredential = async (
    field: string,
    value: string | null | undefined,
    label: string,
    sensitive = false,
  ) => {
    const text = value?.trim();
    if (!text) return;
    try {
      await navigator.clipboard.writeText(text);
      setCopiedField(field);
      window.setTimeout(() => {
        setCopiedField((cur) => (cur === field ? null : cur));
      }, 1500);
      onNotify(
        sensitive && clipboardClearSeconds > 0
          ? `已复制${label}（${clipboardClearSeconds}s 后自动清空）`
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

  const handleOpenMail = async () => {
    const url = secretNote?.mailUrl?.trim();
    if (!url) return;
    try {
      await api.openExternalUrl(url);
    } catch (err) {
      onNotify(`打开邮件地址失败: ${String(err)}`);
    }
  };

  const handleOpenIncognito = async () => {
    if (!flow) return;
    setOpeningIncognito(true);
    setSubmitError(null);
    try {
      const msg = await api.openUrlInIncognito(flow.authUrl);
      onNotify(msg);
    } catch (err) {
      setSubmitError(String(err));
    } finally {
      setOpeningIncognito(false);
    }
  };

  // 手动授权码只提交一次，失败后重新生成链接。
  const handleSubmitCallback = async () => {
    if (!flow || !callbackInput.trim()) return;
    setSubmitting(true);
    setSubmitError(null);
    try {
      if (isCodex) {
        await api.submitCodexOAuthCallback(flow.flowId, callbackInput);
      } else {
        const accounts = await api.submitAntigravityOAuthCallback(
          flow.flowId,
          callbackInput,
        );
        completedRef.current = true;
        flowIdRef.current = null;
        onSuccess(accounts, expectedEmail);
        onClose();
      }
    } catch (err) {
      setSubmitting(false);
      if (!isCodex) setFinishedError(true);
      setSubmitError(String(err));
    }
  };

  const handleCancelAndClose = () => {
    if (flowIdRef.current) {
      cancelActiveFlow(flowIdRef.current);
      flowIdRef.current = null;
    }
    onClose();
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center p-4 mg-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget && !submitting) handleCancelAndClose();
      }}
    >
      <div className="mg-sheet w-full max-w-[460px] max-h-[88vh] flex flex-col overflow-hidden">
        <div className="px-5 pt-5 pb-3.5 flex items-start justify-between gap-3 shrink-0">
          <div className="min-w-0">
            <div className="flex items-center gap-2">
              <h2 className="text-sm font-semibold tracking-tight m-0">
                {title}
              </h2>
              <span
                className="text-[11px] px-2 py-0.5 rounded-md inline-flex items-center gap-1"
                style={{ background: "var(--pill)", color: "var(--muted)" }}
              >
                <ShieldCheck size={11} />
                {isCodex ? "无痕隔离" : "无痕窗口"}
              </span>
            </div>
            <p className="text-xs mt-1 mb-0" style={{ color: "var(--muted)" }}>
              {expectedEmail ? (
                <>
                  将校验登录账号必须为{" "}
                  <span style={{ color: "var(--fg)", fontWeight: 500 }}>
                    {expectedEmail}
                  </span>
                  ，防止串号覆盖。
                </>
              ) : (
                "不会自动跳转默认浏览器，请点击「无痕窗口打开」或「复制登录链接」在独立浏览器中完成授权。"
              )}
            </p>
          </div>
          <button
            type="button"
            disabled={submitting}
            onClick={handleCancelAndClose}
            className="mg-icon-btn shrink-0"
            aria-label="关闭"
          >
            <X size={16} />
          </button>
        </div>

        <div
          className="px-5 py-4 space-y-3.5 text-xs overflow-y-auto"
          style={{ borderTop: "1px solid var(--line-2)" }}
        >
          {preparing ? (
            <div
              className="py-6 flex items-center justify-center gap-2"
              style={{ color: "var(--muted)" }}
            >
              <RefreshCw size={13} className="animate-spin" />
              <span>
                {isCodex
                  ? "正在准备 OpenAI PKCE 授权链接…"
                  : "正在通过官方 agy 生成 Google 授权链接…"}
              </span>
            </div>
          ) : prepareError ? (
            <div
              className="p-3 rounded-lg leading-relaxed"
              style={{
                background: "var(--red-soft)",
                color: "var(--red)",
              }}
            >
              {prepareError}
            </div>
          ) : flow ? (
            <>
              <div className="space-y-1.5">
                <div
                  className="flex items-center justify-between"
                  style={{ color: "var(--fg-2)" }}
                >
                  <span className="font-medium">第一步 · 打开授权链接</span>
                  <span
                    className="text-[11px]"
                    style={{ color: "var(--muted)" }}
                  >
                    {isCodex ? "OpenAI OAuth PKCE" : "Google Official agy OAuth"}
                  </span>
                </div>
                <div
                  className="px-3 py-2 rounded-lg font-mono-num text-[11px] break-all max-h-[64px] overflow-y-auto select-all"
                  style={{
                    background: "var(--card-2)",
                    border: "1px solid var(--line)",
                    color: "var(--muted)",
                  }}
                >
                  {flow.authUrl}
                </div>
                <div className="flex flex-wrap items-center gap-2 pt-1">
                  <button
                    type="button"
                    disabled={openingIncognito || finishedError}
                    className="mg-pill mg-pill-primary"
                    onClick={() => void handleOpenIncognito()}
                  >
                    <EyeOff size={12} />
                    {openingIncognito ? "正在启动无痕窗口…" : "无痕窗口打开"}
                  </button>
                  <button
                    type="button"
                    className="mg-pill"
                    disabled={finishedError}
                    onClick={handleCopyUrl}
                  >
                    {copied ? <Check size={12} /> : <Copy size={12} />}
                    {copied ? "已复制链接" : "复制登录链接"}
                  </button>
                </div>
              </div>

              {targetAccount && (
                <div
                  className="p-3 rounded-xl space-y-2.5"
                  style={{
                    background: "var(--card-2)",
                    border: "1px solid var(--line-2)",
                  }}
                >
                  <div className="flex items-center justify-between gap-2">
                    <span
                      className="font-medium inline-flex items-center gap-1.5"
                      style={{ color: "var(--fg-2)" }}
                    >
                      <KeyRound size={12} />
                      登录凭据速取
                    </span>
                    {onOpenNotes && (
                      <button
                        type="button"
                        className="text-[11px] hover:underline cursor-pointer"
                        style={{ color: "var(--muted)" }}
                        onClick={() => onOpenNotes(targetAccount)}
                      >
                        编辑密码 / 2FA
                      </button>
                    )}
                  </div>

                  <div className="flex flex-wrap items-center gap-1.5">
                    <button
                      type="button"
                      className="mg-pill"
                      onClick={() =>
                        void handleCopyCredential(
                          "email",
                          targetAccount.email,
                          "邮箱",
                        )
                      }
                    >
                      {copiedField === "email" ? (
                        <Check size={12} />
                      ) : (
                        <Copy size={12} />
                      )}
                      {copiedField === "email" ? "已复制邮箱" : "复制邮箱"}
                    </button>
                    {secretNote?.accountPassword?.trim() && (
                      <button
                        type="button"
                        className="mg-pill"
                        onClick={() =>
                          void handleCopyCredential(
                            "password",
                            secretNote.accountPassword,
                            "密码",
                            true,
                          )
                        }
                      >
                        {copiedField === "password" ? (
                          <Check size={12} />
                        ) : (
                          <Copy size={12} />
                        )}
                        {copiedField === "password" ? "已复制密码" : "复制密码"}
                      </button>
                    )}
                    {secretNote?.auxEmail?.trim() && (
                      <button
                        type="button"
                        className="mg-pill"
                        onClick={() =>
                          void handleCopyCredential(
                            "auxEmail",
                            secretNote.auxEmail,
                            "辅助邮箱",
                          )
                        }
                      >
                        {copiedField === "auxEmail" ? (
                          <Check size={12} />
                        ) : (
                          <Copy size={12} />
                        )}
                        {copiedField === "auxEmail" ? "已复制" : "辅助邮箱"}
                      </button>
                    )}
                    {secretNote?.phoneNumber?.trim() && (
                      <button
                        type="button"
                        className="mg-pill"
                        onClick={() =>
                          void handleCopyCredential(
                            "phone",
                            secretNote.phoneNumber,
                            "手机号",
                            true,
                          )
                        }
                      >
                        {copiedField === "phone" ? (
                          <Check size={12} />
                        ) : (
                          <Copy size={12} />
                        )}
                        {copiedField === "phone" ? "已复制" : "手机号"}
                      </button>
                    )}
                    {secretNote?.mailUrl?.trim() && (
                      <button
                        type="button"
                        className="mg-pill"
                        onClick={() => void handleOpenMail()}
                      >
                        <ExternalLink size={12} />
                        打开邮箱
                      </button>
                    )}
                  </div>

                  {totpResult && (
                    <div
                      className="pt-2 space-y-1.5"
                      style={{ borderTop: "1px solid var(--line-2)" }}
                    >
                      <div className="flex items-center justify-between gap-2">
                        <div className="flex items-baseline gap-2">
                          <span
                            className="text-[11px]"
                            style={{ color: "var(--muted)" }}
                          >
                            2FA
                          </span>
                          <span className="text-base font-semibold font-mono-num tracking-widest">
                            {totpResult.code.slice(0, 3)}{" "}
                            {totpResult.code.slice(3)}
                          </span>
                          <span
                            className="font-mono-num text-[11px]"
                            style={{ color: "var(--muted)" }}
                          >
                            {totpResult.remainingSeconds}s
                          </span>
                        </div>
                        <button
                          type="button"
                          className="mg-pill"
                          onClick={() =>
                            void handleCopyCredential(
                              "totp",
                              totpResult.code,
                              ` 2FA 验证码 (${totpResult.code})`,
                              true,
                            )
                          }
                        >
                          {copiedField === "totp" ? (
                            <Check size={12} />
                          ) : (
                            <Copy size={12} />
                          )}
                          {copiedField === "totp" ? "已复制" : "复制验证码"}
                        </button>
                      </div>
                      <div className="mg-bar-track">
                        <div
                          className="mg-bar-fill"
                          style={{
                            width: `${(totpResult.remainingSeconds / totpResult.period) * 100}%`,
                            background:
                              totpResult.remainingSeconds <= 5
                                ? "var(--red)"
                                : totpResult.remainingSeconds <= 10
                                  ? "var(--amber)"
                                  : "var(--fg)",
                          }}
                        />
                      </div>
                    </div>
                  )}
                </div>
              )}

              {finishedError ? null : isCodex ? (
                <div
                  className="pt-3 space-y-2"
                  style={{ borderTop: "1px solid var(--line-2)" }}
                >
                  <div className="flex items-center justify-between gap-2">
                    <div
                      className="flex items-center gap-2"
                      style={{ color: "var(--fg-2)" }}
                    >
                      <RefreshCw size={12} className="animate-spin shrink-0" />
                      <span>等待授权回调（无痕窗口完成登录后自动保存）</span>
                    </div>
                    <button
                      type="button"
                      className="text-[11px] hover:underline shrink-0"
                      style={{ color: "var(--muted)" }}
                      onClick={() => setShowCodexManual((v) => !v)}
                    >
                      {showCodexManual ? "收起手动粘贴" : "手动粘贴回调"}
                    </button>
                  </div>

                  {showCodexManual && (
                    <div className="flex items-center gap-2 pt-1">
                      <input
                        value={callbackInput}
                        onChange={(e) => setCallbackInput(e.target.value)}
                        onKeyDown={(e) => {
                          if (
                            e.key === "Enter" &&
                            callbackInput.trim() &&
                            !submitting
                          ) {
                            void handleSubmitCallback();
                          }
                        }}
                        placeholder="粘贴 http://localhost:1455/auth/callback?code=..."
                        className="mg-input flex-1 px-3 py-1.5 font-mono-num"
                      />
                      <button
                        type="button"
                        disabled={submitting || !callbackInput.trim()}
                        className="mg-pill mg-pill-primary shrink-0"
                        onClick={() => void handleSubmitCallback()}
                      >
                        {submitting ? "验证中…" : "提交"}
                      </button>
                    </div>
                  )}
                </div>
              ) : usesLocalCallback(flow) ? (
                <div className="flex items-center gap-2 pt-3" style={{ borderTop: "1px solid var(--line-2)" }}>
                  <RefreshCw size={12} className="animate-spin shrink-0" />
                  <span>等待 Google 回调，登录后自动校验并保存</span>
                </div>
              ) : (
                <div
                  className="pt-3 space-y-2"
                  style={{ borderTop: "1px solid var(--line-2)" }}
                >
                  <div className="font-medium" style={{ color: "var(--fg-2)" }}>
                    第二步 · 粘贴回调链接或授权码
                  </div>
                  <p
                    className="m-0 leading-relaxed"
                    style={{ color: "var(--muted)" }}
                  >
                    在无痕窗口完成 Google 登录后，将回调链接或授权码粘贴到下方，提交后会核对登录状态。
                  </p>
                  <div className="flex items-center gap-2 pt-0.5">
                    <input
                      value={callbackInput}
                      onChange={(e) => setCallbackInput(e.target.value)}
                      onKeyDown={(e) => {
                        if (
                          e.key === "Enter" &&
                          callbackInput.trim() &&
                          !submitting
                        ) {
                          void handleSubmitCallback();
                        }
                      }}
                      placeholder="粘贴 https://antigravity.google/oauth-callback?... 或授权码"
                      className="mg-input flex-1 px-3 py-1.5 font-mono-num"
                    />
                    <button
                      type="button"
                      disabled={submitting || !callbackInput.trim()}
                      className="mg-pill mg-pill-primary shrink-0"
                      onClick={() => void handleSubmitCallback()}
                    >
                      {submitting ? "校验中…" : "验证并保存"}
                    </button>
                  </div>
                </div>
              )}

              {submitError && (
                <div
                  className="p-2.5 rounded-lg leading-relaxed"
                  style={{
                    background: "var(--red-soft)",
                    color: "var(--red)",
                  }}
                >
                  {submitError}
                </div>
              )}
            </>
          ) : null}
          {!isCodex && !preparing && (
            <div className="flex gap-2">
              {(finishedError || prepareError) && (
                <button className="mg-pill" onClick={() => setAttempt((n) => n + 1)}>
                  重新生成登录链接
                </button>
              )}
              {(manual || prepareError || (flow && usesLocalCallback(flow))) && (
                <button className="mg-pill" disabled={submitting} onClick={() => setManual(!manual)}>
                  {manual ? "返回默认登录" : "换用手动登录并生成新链接"}
                </button>
              )}
            </div>
          )}
        </div>

        <div
          className="px-5 py-3 flex items-center justify-between gap-2 text-xs shrink-0"
          style={{
            borderTop: "1px solid var(--line-2)",
            background: "var(--card-2)",
          }}
        >
          <span style={{ color: "var(--muted)" }}>
            {isCodex
              ? "回调端口仅监听 127.0.0.1，凭据加密存于本机密库"
              : "本机未登录时会同步登录并导入账号，已有登录保持不变"}
          </span>
          <button
            type="button"
            disabled={submitting}
            className="mg-pill"
            onClick={handleCancelAndClose}
          >
            取消
          </button>
        </div>
      </div>
    </div>
  );
}
