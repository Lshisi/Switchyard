import { useCallback, useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { ArrowUpCircle, Eye, EyeOff, RefreshCw } from "lucide-react";
import { api } from "./lib/api";
import type {
  AccountSummary,
  AppSettings,
  BootstrapPayload,
  UpdateCheckResult,
} from "./types/domain";
import { SegmentedControl } from "./components/SegmentedControl";
import { CodexView } from "./features/codex/CodexView";
import { AntigravityView } from "./features/antigravity/AntigravityView";
import { LibraryView } from "./features/library/LibraryView";
import { UsageView } from "./components/UsageView";
import { SettingsView } from "./features/settings/SettingsView";
import { AccountNotesModal } from "./components/AccountNotesModal";

type MainView = "codex" | "antigravity" | "library" | "usage" | "settings";
type WinControlKind = "minimize" | "maximize" | "close";

export default function App() {
  const [view, setView] = useState<MainView>("codex");
  const [data, setData] = useState<BootstrapPayload | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [usageRefreshTick, setUsageRefreshTick] = useState(0);
  const [libraryRefreshTick, setLibraryRefreshTick] = useState(0);
  const [appVersion, setAppVersion] = useState("0.1.0");
  const [updateInfo, setUpdateInfo] = useState<UpdateCheckResult | null>(null);
  const [editingAccount, setEditingAccount] = useState<AccountSummary | null>(
    null,
  );
  const [toast, setToast] = useState<string | null>(null);
  const [isMaximized, setIsMaximized] = useState(false);
  const [hoveredWinBtn, setHoveredWinBtn] = useState<WinControlKind | null>(
    null,
  );
  const [activeWinBtn, setActiveWinBtn] = useState<WinControlKind | null>(null);

  const clearWinBtnState = useCallback(() => {
    setHoveredWinBtn(null);
    setActiveWinBtn(null);
  }, []);

  const notify = useCallback((msg: string) => {
    const clean = msg.replace(/^(参数无效|未找到目标记录|加密密库错误|配置文件异常):\s*/, "");
    setToast(clean);
  }, []);

  useEffect(() => {
    if (!toast) return;
    const id = window.setTimeout(() => setToast(null), 3200);
    return () => window.clearTimeout(id);
  }, [toast]);

  const loadAll = useCallback(async (showSpinner = false) => {
    if (showSpinner) setRefreshing(true);
    try {
      const payload = await api.bootstrapApp();
      setData(payload);
      setError(null);
    } catch (err) {
      setError(String(err));
    } finally {
      if (showSpinner) setRefreshing(false);
    }
  }, []);

  useEffect(() => {
    void loadAll(false);
    api
      .getAppVersion()
      .then(setAppVersion)
      .catch(() => {});
  }, [loadAll]);

  // Quiet Magpie-style startup update check (runs once after boot, silent on offline/404)
  useEffect(() => {
    if (!data?.settings.autoCheckUpdates) return;
    let cancelled = false;
    const timer = window.setTimeout(() => {
      api
        .checkForUpdates()
        .then((res) => {
          if (!cancelled && res.hasUpdate) {
            setUpdateInfo(res);
          }
        })
        .catch(() => {});
    }, 4000);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [data?.settings.autoCheckUpdates]);

  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    void Promise.all([
      listen("switchyard://quotas-updated", () => {
        void loadAll(false);
      }),
      listen("switchyard://lan-sync-updated", () => {
        void loadAll(false);
      }),
    ])
      .then((fns) => {
        if (disposed) {
          for (const fn of fns) fn();
        } else {
          unlisteners.push(...fns);
        }
      })
      .catch(() => {});
    return () => {
      disposed = true;
      for (const fn of unlisteners) fn();
    };
  }, [loadAll]);

  const handleUpdateSettings = async (patch: Partial<AppSettings>) => {
    if (!data) return;
    const nextSettings: AppSettings = { ...data.settings, ...patch };
    setData((prev) => (prev ? { ...prev, settings: nextSettings } : prev));
    try {
      await api.saveSettings(nextSettings);
    } catch (err) {
      notify(`保存设置失败: ${String(err)}`);
    }
  };

  const handleAccountUpdated = (updated: AccountSummary) => {
    setData((prev) =>
      prev
        ? {
            ...prev,
            accounts: prev.accounts.map((a) =>
              a.id === updated.id ? updated : a,
            ),
          }
        : prev,
    );
  };

  const refreshLogs = () => {
    api
      .listOperationLogs()
      .then((logs) =>
        setData((prev) => (prev ? { ...prev, logs } : prev)),
      )
      .catch(() => {});
  };

  const masked = data?.settings.hideAccountsMasked ?? false;
  const isMac = data
    ? data.probe.os === "macos"
    : navigator.platform.toLowerCase().includes("mac");
  const isWindows = data
    ? data.probe.os === "windows"
    : navigator.platform.toLowerCase().includes("win") ||
      navigator.userAgent.toLowerCase().includes("windows");

  useEffect(() => {
    if (!isWindows) return;
    let disposed = false;
    let unlistenResize: (() => void) | undefined;
    let unlistenFocus: (() => void) | undefined;
    const appWindow = getCurrentWindow();

    const syncMaximized = () => {
      appWindow
        .isMaximized()
        .then((val) => {
          if (!disposed) setIsMaximized(val);
        })
        .catch(() => {});
    };

    const handlePointerUp = () => {
      setActiveWinBtn(null);
    };

    syncMaximized();
    void appWindow
      .onResized(() => {
        syncMaximized();
      })
      .then((fn) => {
        if (disposed) {
          fn();
        } else {
          unlistenResize = fn;
        }
      })
      .catch(() => {});

    void appWindow
      .onFocusChanged(() => {
        clearWinBtnState();
      })
      .then((fn) => {
        if (disposed) {
          fn();
        } else {
          unlistenFocus = fn;
        }
      })
      .catch(() => {});

    window.addEventListener("blur", clearWinBtnState);
    window.addEventListener("pointerup", handlePointerUp);
    document.addEventListener("visibilitychange", clearWinBtnState);

    return () => {
      disposed = true;
      unlistenResize?.();
      unlistenFocus?.();
      window.removeEventListener("blur", clearWinBtnState);
      window.removeEventListener("pointerup", handlePointerUp);
      document.removeEventListener("visibilitychange", clearWinBtnState);
    };
  }, [isWindows, clearWinBtnState]);

  const runAfterWinBtnClear = useCallback(
    (el: HTMLButtonElement, action: () => Promise<void>) => {
      clearWinBtnState();
      el.blur();
      // Let WebView2 commit & swap one clean frame before OS hide/minimize freezes the surface.
      window.requestAnimationFrame(() => {
        window.requestAnimationFrame(() => {
          void action();
        });
      });
    },
    [clearWinBtnState],
  );

  const winBtnClass = (kind: WinControlKind, extra = "") =>
    [
      "mg-win-btn",
      extra,
      hoveredWinBtn === kind ? "is-hovered" : "",
      activeWinBtn === kind ? "is-active" : "",
    ]
      .filter(Boolean)
      .join(" ");

  const winBtnPointerProps = (kind: WinControlKind) => ({
    tabIndex: -1,
    onPointerEnter: () => setHoveredWinBtn(kind),
    onPointerLeave: () => {
      setHoveredWinBtn((cur) => (cur === kind ? null : cur));
      setActiveWinBtn((cur) => (cur === kind ? null : cur));
    },
    onPointerDown: (e: React.PointerEvent<HTMLButtonElement>) => {
      if (e.button === 0) setActiveWinBtn(kind);
    },
    onPointerUp: () => setActiveWinBtn(null),
    onPointerCancel: clearWinBtnState,
  });

  return (
    <div className="h-screen flex flex-col overflow-hidden select-none">
      <header
        data-tauri-drag-region="deep"
        className={`mg-topbar shrink-0 z-30 h-[38px] flex items-center justify-between gap-2 relative ${
          isMac ? "pl-[86px] pr-5" : isWindows ? "pl-3.5 pr-0" : "pl-5 pr-5"
        } ${isWindows && !isMaximized ? "mg-topbar-win" : ""}`}
      >
        <div className="flex items-center gap-1.5 shrink-0">
          <svg
            className="w-3.5 h-3.5 shrink-0 pointer-events-none"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="2.1"
            strokeLinecap="round"
            strokeLinejoin="round"
          >
            <path d="M4 17h6l4-10h6" />
            <path d="M4 7h4" />
            <path d="M16 17h4" />
            <circle cx="4" cy="17" r="1.5" fill="currentColor" />
            <circle cx="20" cy="7" r="1.5" fill="currentColor" />
          </svg>
          <span className="font-semibold text-[13px] leading-none tracking-tight pointer-events-none hidden sm:inline">
            Switchyard
          </span>
        </div>

        <div
          data-tauri-drag-region="false"
          className={
            isWindows
              ? "min-[680px]:absolute min-[680px]:left-1/2 min-[680px]:top-1/2 min-[680px]:-translate-x-1/2 min-[680px]:-translate-y-1/2"
              : "absolute left-1/2 top-1/2 -translate-x-1/2 -translate-y-1/2"
          }
        >
          <SegmentedControl
            variant="ghost"
            value={view}
            onChange={setView}
            options={[
              { value: "codex", label: "Codex" },
              { value: "antigravity", label: "Antigravity" },
              { value: "library", label: "资源库" },
              { value: "usage", label: "用量" },
              { value: "settings", label: "设置" },
            ]}
          />
        </div>

        <div
          data-tauri-drag-region="false"
          className={`flex items-center shrink-0 h-full ${isWindows ? "" : "gap-0.5 -mr-1"}`}
        >
          <div className="flex items-center gap-0.5">
            {updateInfo?.hasUpdate && (
              <button
                type="button"
                className="mg-pill font-mono-num mr-1"
                style={{ height: 24, padding: "0 8px", fontSize: 11 }}
                title={`发现新版本 v${updateInfo.latestVersion}，点击查看更新`}
                onClick={() => setView("settings")}
              >
                <ArrowUpCircle size={12} />
                v{updateInfo.latestVersion}
              </button>
            )}
            <button
              type="button"
              className={`mg-icon-btn ${masked ? "on" : ""}`}
              title={masked ? "关闭隐私打码" : "隐藏账号信息"}
              aria-pressed={masked}
              onClick={() => {
                void handleUpdateSettings({ hideAccountsMasked: !masked });
                notify(!masked ? "已开启隐私打码" : "已关闭隐私打码");
              }}
            >
              {masked ? <EyeOff size={15} /> : <Eye size={15} />}
            </button>
            <button
              type="button"
              className="mg-icon-btn"
              title={
                view === "usage"
                  ? "刷新用量统计"
                  : view === "library"
                    ? "刷新资源库与 Agent 扫描"
                    : "刷新额度"
              }
              onClick={async () => {
                if (view === "usage") {
                  setUsageRefreshTick((n) => n + 1);
                  notify("已刷新本地用量统计");
                  return;
                }
                if (view === "library") {
                  setLibraryRefreshTick((n) => n + 1);
                  notify("已刷新资源库状态");
                  return;
                }
                setRefreshing(true);
                try {
                  if (view === "antigravity" && data) {
                    const agyTargets = data.accounts.filter(
                      (a) =>
                        a.platform === "antigravity_desktop" &&
                        a.enabled &&
                        a.hasOauthCredential,
                    );
                    const results = await Promise.allSettled(
                      agyTargets.map((acc) => api.refreshAntigravityQuota(acc.id)),
                    );
                    await loadAll(false);
                    const okCount = results.filter(
                      (r) => r.status === "fulfilled",
                    ).length;
                    const firstErr = results.find(
                      (r): r is PromiseRejectedResult => r.status === "rejected",
                    );
                    if (okCount === 0 && firstErr) {
                      notify(String(firstErr.reason));
                    } else {
                      notify(`已刷新 ${okCount}/${agyTargets.length} 个 Antigravity 账号额度`);
                    }
                  } else {
                    await api.refreshCodexQuota();
                    await loadAll(false);
                    notify("已刷新额度");
                  }
                } catch (err) {
                  notify(`刷新失败: ${String(err)}`);
                } finally {
                  setRefreshing(false);
                }
              }}
            >
              <RefreshCw
                size={14}
                className={refreshing ? "animate-spin" : ""}
              />
            </button>
          </div>

          {isWindows && (
            <>
              <span
                aria-hidden="true"
                className="w-px h-3.5 mx-1.5 shrink-0"
                style={{ background: "var(--line)" }}
              />
              <div className="flex items-center h-full">
                <button
                  type="button"
                  className={winBtnClass("minimize")}
                  title="最小化"
                  aria-label="最小化"
                  {...winBtnPointerProps("minimize")}
                  onClick={(e) =>
                    runAfterWinBtnClear(e.currentTarget, () =>
                      getCurrentWindow().minimize(),
                    )
                  }
                >
                  <svg width="10" height="10" viewBox="0 0 10 10" fill="none">
                    <path d="M1 5h8" stroke="currentColor" strokeWidth="1.1" />
                  </svg>
                </button>
                <button
                  type="button"
                  className={winBtnClass("maximize")}
                  title={isMaximized ? "还原" : "最大化"}
                  aria-label={isMaximized ? "还原" : "最大化"}
                  {...winBtnPointerProps("maximize")}
                  onClick={(e) => {
                    clearWinBtnState();
                    e.currentTarget.blur();
                    void getCurrentWindow().toggleMaximize();
                  }}
                >
                  {isMaximized ? (
                    <svg width="10" height="10" viewBox="0 0 10 10" fill="none">
                      <path
                        d="M3.2 3.2V1.6h5.2v5.2H6.8"
                        stroke="currentColor"
                        strokeWidth="1.05"
                      />
                      <rect
                        x="1.5"
                        y="3.2"
                        width="5.3"
                        height="5.3"
                        rx="0.4"
                        stroke="currentColor"
                        strokeWidth="1.05"
                      />
                    </svg>
                  ) : (
                    <svg width="10" height="10" viewBox="0 0 10 10" fill="none">
                      <rect
                        x="1.5"
                        y="1.5"
                        width="7"
                        height="7"
                        rx="0.5"
                        stroke="currentColor"
                        strokeWidth="1.05"
                      />
                    </svg>
                  )}
                </button>
                <button
                  type="button"
                  className={winBtnClass("close", "mg-win-btn-close")}
                  title="关闭"
                  aria-label="关闭"
                  {...winBtnPointerProps("close")}
                  onClick={(e) =>
                    runAfterWinBtnClear(e.currentTarget, () =>
                      getCurrentWindow().close(),
                    )
                  }
                >
                  <svg width="10" height="10" viewBox="0 0 10 10" fill="none">
                    <path
                      d="M1.5 1.5 8.5 8.5M8.5 1.5 1.5 8.5"
                      stroke="currentColor"
                      strokeWidth="1.15"
                      strokeLinecap="round"
                    />
                  </svg>
                </button>
              </div>
            </>
          )}
        </div>
      </header>

      <main className="flex-1 overflow-y-auto select-text">
        <div className="w-full max-w-[760px] min-h-full mx-auto px-5 pt-3.5 pb-5 flex flex-col">
        {error && (
          <div
            className="mg-group px-4 py-3 mb-3 text-xs"
            style={{ color: "var(--red)" }}
          >
            加载失败：{error}
          </div>
        )}

        {!data ? (
          <div
            className="flex-1 flex items-center justify-center text-xs"
            style={{ color: "var(--muted)" }}
          >
            加载中…
          </div>
        ) : (
          <div className="flex-1 flex flex-col">
            {view === "codex" && (
              <CodexView
                probe={data.probe}
                settings={data.settings}
                accounts={data.accounts}
                providers={data.providers}
                models={data.models}
                instances={data.instances}
                codexActiveProvider={data.codexActiveProvider}
                masked={masked}
                onUpdateSettings={handleUpdateSettings}
                onCodexActiveProviderChange={(codexActiveProvider) =>
                  setData((prev) =>
                    prev ? { ...prev, codexActiveProvider } : prev,
                  )
                }
                onAccountsChange={(accounts) =>
                  setData((prev) => (prev ? { ...prev, accounts } : prev))
                }
                onProvidersChange={(providers) =>
                  setData((prev) => (prev ? { ...prev, providers } : prev))
                }
                onModelsChange={(models) =>
                  setData((prev) => (prev ? { ...prev, models } : prev))
                }
                onInstancesChange={(instances) =>
                  setData((prev) => (prev ? { ...prev, instances } : prev))
                }
                onBackupsChange={(backups) =>
                  setData((prev) => (prev ? { ...prev, backups } : prev))
                }
                onReloadAll={() => {
                  void loadAll(false);
                }}
                onRefreshLogs={refreshLogs}
                onOpenNotes={setEditingAccount}
                onNotify={notify}
              />
            )}

            {view === "antigravity" && (
              <AntigravityView
                settings={data.settings}
                accounts={data.accounts}
                masked={masked}
                clipboardClearSeconds={data.settings.clipboardClearSeconds}
                onUpdateSettings={handleUpdateSettings}
                onAccountsChange={(accounts) =>
                  setData((prev) => (prev ? { ...prev, accounts } : prev))
                }
                onBackupsChange={(backups) =>
                  setData((prev) => (prev ? { ...prev, backups } : prev))
                }
                onRefreshLogs={refreshLogs}
                onRefreshAll={() => {
                  void loadAll(false);
                }}
                onOpenNotes={setEditingAccount}
                onNotify={notify}
              />
            )}

            {view === "library" && (
              <LibraryView
                refreshTick={libraryRefreshTick}
                onRefreshLogs={refreshLogs}
                onNotify={notify}
              />
            )}

            {view === "usage" && (
              <UsageView
                refreshSignal={usageRefreshTick}
                onNotify={notify}
              />
            )}

            {view === "settings" && (
              <SettingsView
                probe={data.probe}
                settings={data.settings}
                appVersion={appVersion}
                updateInfo={updateInfo}
                onUpdateInfoChange={setUpdateInfo}
                lanSync={data.lanSync}
                pairedPeers={data.pairedPeers}
                backups={data.backups}
                logs={data.logs}
                onUpdateSettings={handleUpdateSettings}
                onLanSyncChange={(lanSync) =>
                  setData((prev) => (prev ? { ...prev, lanSync } : prev))
                }
                onPairedPeersChange={(pairedPeers) =>
                  setData((prev) => (prev ? { ...prev, pairedPeers } : prev))
                }
                onBackupsChange={(backups) =>
                  setData((prev) => (prev ? { ...prev, backups } : prev))
                }
                onRefreshAll={() => {
                  void loadAll(false);
                }}
                onRefreshLogs={refreshLogs}
                onNotify={notify}
              />
            )}
          </div>
        )}
        </div>
      </main>

      <AccountNotesModal
        account={editingAccount}
        clipboardClearSeconds={data?.settings.clipboardClearSeconds ?? 30}
        onClose={() => setEditingAccount(null)}
        onSaved={handleAccountUpdated}
        onNotify={notify}
      />

      {toast && (
        <div
          role="status"
          onClick={() => setToast(null)}
          className="fixed top-[46px] left-1/2 -translate-x-1/2 z-[70] max-w-[86vw] px-3.5 py-2 rounded-xl text-[13px] font-medium flex items-center gap-2 cursor-pointer"
          style={{
            background: "var(--card)",
            color: "var(--fg)",
            border: "1px solid var(--line)",
            boxShadow:
              "0 10px 28px rgba(0, 0, 0, 0.16), 0 2px 6px rgba(0, 0, 0, 0.08)",
          }}
        >
          <span
            className={
              toast.includes("失败") ||
              toast.includes("失效") ||
              toast.includes("无效") ||
              toast.includes("错误")
                ? "dot-warn"
                : "dot-live"
            }
          />
          <span className="truncate">{toast}</span>
        </div>
      )}
    </div>
  );
}
