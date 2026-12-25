import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { api } from "../../lib/api";
import type { AgyCliStatus } from "../../types/domain";

export function isAgyCliBusyPhase(phase: string | undefined): boolean {
  return (
    phase === "checking" ||
    phase === "downloading" ||
    phase === "verifying" ||
    phase === "installing"
  );
}

export function agyCliPhaseLabel(status: AgyCliStatus): string {
  switch (status.phase) {
    case "checking":
      return "正在获取官方 agy CLI 最新版本…";
    case "downloading":
      return status.targetVersion
        ? `正在下载官方 agy v${status.targetVersion}…`
        : "正在下载官方 agy CLI…";
    case "verifying":
      return "正在校验 SHA-512…";
    case "installing":
      return "正在安装并验证可执行文件…";
    default:
      return "";
  }
}

export function useAgyCliStatus(
  onNotify: (msg: string) => void,
  onInstalled?: (next: AgyCliStatus) => void,
) {
  const [status, setStatus] = useState<AgyCliStatus | null>(null);
  const [probing, setProbing] = useState(false);
  const wasBusyRef = useRef(false);
  const onNotifyRef = useRef(onNotify);
  const onInstalledRef = useRef(onInstalled);

  useEffect(() => {
    onNotifyRef.current = onNotify;
    onInstalledRef.current = onInstalled;
  }, [onNotify, onInstalled]);

  const refresh = useCallback(async (force = false, silent = true) => {
    setProbing(true);
    try {
      const next = await api.getAgyCliStatus(force);
      setStatus(next);
      if (!silent) {
        onNotifyRef.current(
          next.installed
            ? `已检测到官方 agy CLI${next.version ? ` v${next.version}` : ""}`
            : "尚未检测到官方 agy CLI",
        );
      }
    } catch (err) {
      if (!silent) onNotifyRef.current(String(err));
    } finally {
      setProbing(false);
    }
  }, []);

  useEffect(() => {
    void refresh(false, true);
  }, [refresh]);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void listen<AgyCliStatus>("switchyard://agy-cli-install-status", (ev) => {
      if (disposed) return;
      const next = ev.payload;
      const busyNow = isAgyCliBusyPhase(next.phase);
      if (wasBusyRef.current && !busyNow) {
        if (next.phase === "installed" && next.installed) {
          onNotifyRef.current(
            `已安装官方 agy CLI${next.version ? ` v${next.version}` : ""}，现在可以登录与刷新额度`,
          );
          onInstalledRef.current?.(next);
        } else if (next.phase === "failed" && next.error) {
          onNotifyRef.current(next.error);
        } else if (next.phase === "cancelled") {
          onNotifyRef.current("已取消安装官方 agy CLI");
        }
      }
      wasBusyRef.current = busyNow;
      setStatus(next);
    })
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      })
      .catch(() => {});

    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  const startInstall = useCallback(async () => {
    try {
      wasBusyRef.current = true;
      const next = await api.startAgyCliInstall();
      wasBusyRef.current = isAgyCliBusyPhase(next.phase);
      setStatus(next);
      if (next.installed) {
        onNotifyRef.current(
          `已检测到官方 agy CLI${next.version ? ` v${next.version}` : ""}`,
        );
        onInstalledRef.current?.(next);
      }
    } catch (err) {
      wasBusyRef.current = false;
      onNotifyRef.current(String(err));
    }
  }, []);

  const cancelInstall = useCallback(async () => {
    try {
      const next = await api.cancelAgyCliInstall();
      wasBusyRef.current = isAgyCliBusyPhase(next.phase);
      setStatus(next);
    } catch (err) {
      onNotifyRef.current(String(err));
    }
  }, []);

  const copyInstallCommand = useCallback((cmd: string) => {
    void navigator.clipboard.writeText(cmd);
    onNotifyRef.current("已复制官方 agy CLI 安装命令");
  }, []);

  return {
    status,
    probing,
    busy: isAgyCliBusyPhase(status?.phase),
    refresh,
    startInstall,
    cancelInstall,
    copyInstallCommand,
  };
}
