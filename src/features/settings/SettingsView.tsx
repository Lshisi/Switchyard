import { useState } from "react";
import { Save } from "lucide-react";
import { SegmentedControl } from "../../components/SegmentedControl";
import { api } from "../../lib/api";
import type {
  AppSettings,
  ConfigBackupRecord,
  EnvironmentProbe,
  LanSyncStatus,
  OperationLogEntry,
  PairedPeerSummary,
  UpdateCheckResult,
} from "../../types/domain";
import { BackupsTab } from "./BackupsTab";
import { ExternalImportTab } from "./ExternalImportTab";
import { GeneralSettingsTab } from "./GeneralSettingsTab";
import { LanSyncTab } from "./LanSyncTab";
import { LogsTab } from "./LogsTab";

interface Props {
  probe: EnvironmentProbe;
  settings: AppSettings;
  appVersion: string;
  updateInfo: UpdateCheckResult | null;
  onUpdateInfoChange: (next: UpdateCheckResult | null) => void;
  lanSync: LanSyncStatus;
  pairedPeers: PairedPeerSummary[];
  backups: ConfigBackupRecord[];
  logs: OperationLogEntry[];
  onUpdateSettings: (patch: Partial<AppSettings>) => void;
  onLanSyncChange: (next: LanSyncStatus) => void;
  onPairedPeersChange: (next: PairedPeerSummary[]) => void;
  onBackupsChange: (next: ConfigBackupRecord[]) => void;
  onRefreshAll: () => void;
  onRefreshLogs: () => void;
  onNotify: (msg: string) => void;
}

type SettingsSub = "general" | "lan" | "import" | "backups" | "logs";

export function SettingsView({
  probe,
  settings,
  appVersion,
  updateInfo,
  onUpdateInfoChange,
  lanSync,
  pairedPeers,
  backups,
  logs,
  onUpdateSettings,
  onLanSyncChange,
  onPairedPeersChange,
  onBackupsChange,
  onRefreshAll,
  onRefreshLogs,
  onNotify,
}: Props) {
  const [sub, setSub] = useState<SettingsSub>("general");
  const [busy, setBusy] = useState(false);
  const [refreshingLanAddr, setRefreshingLanAddr] = useState(false);

  const handleRefreshLanStatus = async (silent = false) => {
    setRefreshingLanAddr(true);
    try {
      const next = await api.getLanSyncStatus();
      onLanSyncChange(next);
      if (!silent) {
        onNotify(`已刷新本机局域网地址 (${next.localAddress}:${next.port})`);
      }
    } catch (err) {
      if (!silent) onNotify(String(err));
    } finally {
      setRefreshingLanAddr(false);
    }
  };

  const handleSnapshot = async () => {
    setBusy(true);
    try {
      const record = await api.snapshotCodexConfig("手动备份 Codex 配置");
      onBackupsChange([record, ...backups]);
      onRefreshLogs();
      onNotify("已备份当前 Codex 配置");
    } catch (err) {
      onNotify(`备份失败: ${String(err)}`);
    } finally {
      setBusy(false);
    }
  };

  const handleRestore = async (backup: ConfigBackupRecord) => {
    setBusy(true);
    try {
      const updated = await api.restoreBackup(backup.id);
      onBackupsChange(updated);
      onRefreshLogs();
      onNotify("已恢复配置备份");
    } catch (err) {
      onNotify(`恢复失败: ${String(err)}`);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="flex-1 flex flex-col gap-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <SegmentedControl
          value={sub}
          onChange={(next) => {
            setSub(next);
            if (next === "lan") {
              void handleRefreshLanStatus(true);
            }
          }}
          options={[
            { value: "general", label: "通用" },
            { value: "lan", label: "局域网", count: pairedPeers.length },
            { value: "import", label: "导入迁移" },
            { value: "backups", label: "配置备份", count: backups.length },
            { value: "logs", label: "日志", count: logs.length },
          ]}
        />
        {sub === "backups" && (
          <button
            type="button"
            disabled={busy || !probe.codexConfigExists}
            className="mg-pill"
            onClick={handleSnapshot}
          >
            <Save size={13} />
            立即备份
          </button>
        )}
      </div>

      {sub === "general" && (
        <GeneralSettingsTab
          probe={probe}
          settings={settings}
          appVersion={appVersion}
          updateInfo={updateInfo}
          onUpdateInfoChange={onUpdateInfoChange}
          onUpdateSettings={onUpdateSettings}
          onRefreshAll={onRefreshAll}
          onRefreshLogs={onRefreshLogs}
          onNotify={onNotify}
        />
      )}

      {sub === "lan" && (
        <LanSyncTab
          lanSync={lanSync}
          pairedPeers={pairedPeers}
          refreshingAddr={refreshingLanAddr}
          onRefreshLanStatus={(silent) => void handleRefreshLanStatus(silent)}
          onLanSyncChange={onLanSyncChange}
          onPairedPeersChange={onPairedPeersChange}
          onRefreshAll={onRefreshAll}
          onRefreshLogs={onRefreshLogs}
          onNotify={onNotify}
        />
      )}

      {sub === "import" && (
        <ExternalImportTab onRefreshAll={onRefreshAll} onNotify={onNotify} />
      )}

      {sub === "backups" && (
        <BackupsTab
          backups={backups}
          codexConfigExists={probe.codexConfigExists}
          busy={busy}
          onSnapshot={() => void handleSnapshot()}
          onRestore={(b) => void handleRestore(b)}
        />
      )}

      {sub === "logs" && <LogsTab logs={logs} />}
    </div>
  );
}
