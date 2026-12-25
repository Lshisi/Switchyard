import { useState } from "react";
import { Copy, KeyRound, Link2, RefreshCw, Trash2 } from "lucide-react";
import { api } from "../../lib/api";
import type {
  LanSyncStatus,
  PairedPeerSummary,
  UpdateLanPeerPolicyRequest,
} from "../../types/domain";

interface Props {
  lanSync: LanSyncStatus;
  pairedPeers: PairedPeerSummary[];
  refreshingAddr: boolean;
  onRefreshLanStatus: (silent?: boolean) => void;
  onLanSyncChange: (next: LanSyncStatus) => void;
  onPairedPeersChange: (next: PairedPeerSummary[]) => void;
  onRefreshAll: () => void;
  onRefreshLogs: () => void;
  onNotify: (msg: string) => void;
}

export function LanSyncTab({
  lanSync,
  pairedPeers,
  refreshingAddr,
  onRefreshLanStatus,
  onLanSyncChange,
  onPairedPeersChange,
  onRefreshAll,
  onRefreshLogs,
  onNotify,
}: Props) {
  const [lanBusy, setLanBusy] = useState(false);
  const [pairAddr, setPairAddr] = useState("");
  const [pairCode, setPairCode] = useState("");
  const [syncingPeerId, setSyncingPeerId] = useState<string | null>(null);
  const [editingPeerAddr, setEditingPeerAddr] = useState<
    Record<string, string>
  >({});
  const [editingPeerId, setEditingPeerId] = useState<string | null>(null);

  const handleToggleLanServer = async () => {
    setLanBusy(true);
    try {
      const next = await api.toggleLanSyncServer(!lanSync.running);
      onLanSyncChange(next);
      onNotify(
        next.running
          ? `已开启局域网共享 (${next.localAddress}:${next.port})`
          : "已关闭局域网共享",
      );
    } catch (err) {
      onNotify(String(err));
    } finally {
      setLanBusy(false);
    }
  };

  const handleGeneratePairCode = async () => {
    setLanBusy(true);
    try {
      const next = await api.generateLanPairingCode();
      onLanSyncChange(next);
      onNotify("已生成 6 位配对码，5 分钟内有效");
    } catch (err) {
      onNotify(String(err));
    } finally {
      setLanBusy(false);
    }
  };

  const handlePairPeer = async () => {
    if (!pairAddr.trim() || !pairCode.trim()) return;
    setLanBusy(true);
    try {
      const peers = await api.pairLanPeer(pairAddr, pairCode);
      onPairedPeersChange(peers);
      setPairAddr("");
      setPairCode("");
      onRefreshLogs();
      onNotify("局域网设备配对成功");
    } catch (err) {
      onNotify(String(err));
    } finally {
      setLanBusy(false);
    }
  };

  const handleSyncPeer = async (peer: PairedPeerSummary) => {
    setSyncingPeerId(peer.deviceId);
    try {
      const report = await api.syncWithLanPeer(peer.deviceId);
      onRefreshAll();
      onNotify(
        `已与 ${report.peerName} 同步：+${report.importedProviders} 中转、+${report.importedAccounts} 账号、${report.updatedNotes} 备注${
          report.updatedCodexOauth > 0
            ? `、${report.updatedCodexOauth} Codex 登录态`
            : ""
        }`,
      );
    } catch (err) {
      onNotify(String(err));
    } finally {
      setSyncingPeerId(null);
    }
  };

  const handleUpdatePeerPolicy = async (req: UpdateLanPeerPolicyRequest) => {
    try {
      const peers = await api.updateLanPeerPolicy(req);
      onPairedPeersChange(peers);
      if (req.lastAddr !== undefined) {
        setEditingPeerId(null);
        onNotify("已更新设备地址");
      }
    } catch (err) {
      onNotify(String(err));
    }
  };

  const handleRemovePeer = async (peer: PairedPeerSummary) => {
    try {
      const peers = await api.removeLanPeer(peer.deviceId);
      onPairedPeersChange(peers);
      onRefreshLogs();
      onNotify(`已移除设备 ${peer.deviceName}`);
    } catch (err) {
      onNotify(String(err));
    }
  };

  return (
    <div className="space-y-4 text-xs">
      <div className="space-y-1.5">
        <div className="px-1 section-label">本机局域网共享</div>
        <div className="mg-group">
          <div className="mg-row px-4 py-3 flex items-center justify-between gap-4">
            <div className="min-w-0">
              <div className="flex items-center gap-2">
                <span className={lanSync.running ? "dot-live" : "dot-idle"} />
                <span className="text-sm font-medium">
                  允许局域网设备连接本机
                </span>
              </div>
              <div
                className="font-mono-num mt-0.5 flex flex-wrap items-center gap-2"
                style={{ color: "var(--muted)" }}
              >
                <span>
                  {lanSync.localAddress}:{lanSync.port}
                </span>
                <button
                  type="button"
                  className="inline-flex items-center gap-1 hover:underline"
                  style={{ color: "var(--accent)" }}
                  onClick={() => {
                    void navigator.clipboard.writeText(
                      `${lanSync.localAddress}:${lanSync.port}`,
                    );
                    onNotify("已复制本机局域网地址");
                  }}
                >
                  <Copy size={11} />
                  复制地址
                </button>
                <button
                  type="button"
                  disabled={refreshingAddr}
                  className="inline-flex items-center gap-1 hover:underline"
                  style={{ color: "var(--muted)" }}
                  onClick={() => onRefreshLanStatus(false)}
                >
                  <RefreshCw
                    size={11}
                    className={refreshingAddr ? "animate-spin" : ""}
                  />
                  刷新
                </button>
              </div>
              {(lanSync.candidateAddresses?.length ?? 0) > 1 && (
                <div className="mt-1.5 flex flex-wrap items-center gap-1.5">
                  <span
                    className="text-[11px]"
                    style={{ color: "var(--muted)" }}
                  >
                    其他可用地址:
                  </span>
                  {lanSync.candidateAddresses.slice(1, 5).map((cand) => (
                    <button
                      key={cand.address}
                      type="button"
                      className="font-mono-num text-[11px] px-2 py-0.5 rounded hover:underline"
                      style={{
                        background: "var(--pill)",
                        color: "var(--fg-2)",
                      }}
                      title={`点击复制 ${cand.address}:${lanSync.port} (${cand.interfaceName})`}
                      onClick={() => {
                        void navigator.clipboard.writeText(
                          `${cand.address}:${lanSync.port}`,
                        );
                        onNotify(`已复制 ${cand.address}:${lanSync.port}`);
                      }}
                    >
                      {cand.address}
                      {cand.interfaceName ? ` · ${cand.interfaceName}` : ""}
                    </button>
                  ))}
                </div>
              )}
            </div>
            <button
              type="button"
              disabled={lanBusy}
              className={`mg-switch ${lanSync.running ? "on" : ""}`}
              onClick={handleToggleLanServer}
              aria-label="允许局域网设备连接本机"
            />
          </div>

          <div className="mg-row px-4 py-3 flex flex-wrap items-center justify-between gap-3">
            <div>
              <div className="text-sm font-medium">一次性配对码</div>
              <div className="mt-0.5" style={{ color: "var(--muted)" }}>
                在另一台电脑输入本机地址与 6 位配对码即可建立加密同步
              </div>
            </div>
            <div className="flex items-center gap-2.5">
              {lanSync.activePairingCode && (
                <span
                  className="font-mono-num text-base font-semibold tracking-widest px-3 py-1 rounded-lg"
                  style={{ background: "var(--pill)", color: "var(--accent)" }}
                >
                  {lanSync.activePairingCode}
                </span>
              )}
              <button
                type="button"
                disabled={lanBusy}
                className="mg-pill mg-pill-primary"
                onClick={handleGeneratePairCode}
              >
                <KeyRound size={12} />
                {lanSync.activePairingCode ? "刷新配对码" : "生成配对码"}
              </button>
            </div>
          </div>
        </div>
      </div>

      <div className="space-y-1.5">
        <div className="px-1 section-label">配对新设备</div>
        <div className="mg-group p-3.5 flex flex-wrap items-center gap-2">
          <input
            value={pairAddr}
            onChange={(e) => setPairAddr(e.target.value)}
            placeholder="对方地址，如 192.168.1.10（默认端口 38420）"
            className="mg-input flex-1 min-w-[200px] px-3 py-1.5 font-mono-num"
          />
          <input
            value={pairCode}
            onChange={(e) =>
              setPairCode(e.target.value.replace(/\D/g, "").slice(0, 6))
            }
            placeholder="6 位配对码"
            className="mg-input w-28 px-3 py-1.5 font-mono-num text-center tracking-widest"
          />
          <button
            type="button"
            disabled={lanBusy || !pairAddr.trim() || pairCode.length !== 6}
            className="mg-pill mg-pill-primary px-3.5 shrink-0"
            onClick={handlePairPeer}
          >
            <Link2 size={12} />
            配对
          </button>
        </div>
      </div>

      <div className="space-y-1.5">
        <div className="px-1 section-label">已配对设备</div>
        <div className="mg-group">
          {pairedPeers.length === 0 ? (
            <div
              className="px-4 py-6 text-center"
              style={{ color: "var(--muted)" }}
            >
              尚未配对任何局域网设备。可在另一台电脑生成配对码后在此配对。
            </div>
          ) : (
            pairedPeers.map((peer) => {
              const draftAddr =
                editingPeerAddr[peer.deviceId] ?? peer.lastAddr ?? "";
              return (
                <div key={peer.deviceId} className="mg-row px-4 py-3 space-y-2.5">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="min-w-0">
                      <div className="flex items-center gap-2">
                        <span className="dot-live" />
                        <span className="text-sm font-medium truncate">
                          {peer.deviceName}
                        </span>
                        <span
                          className="px-1.5 py-0.5 rounded text-[11px]"
                          style={{
                            background: "var(--pill)",
                            color: "var(--muted)",
                          }}
                        >
                          {peer.os}
                        </span>
                      </div>
                      <div
                        className="mt-0.5 font-mono-num flex flex-wrap items-center gap-1.5"
                        style={{ color: "var(--muted)" }}
                      >
                        <span>
                          {peer.lastAddr ? peer.lastAddr : "未记录主动地址"}
                        </span>
                        <button
                          type="button"
                          className="text-[11px] hover:underline"
                          style={{ color: "var(--accent)" }}
                          onClick={() => {
                            if (editingPeerId === peer.deviceId) {
                              setEditingPeerId(null);
                            } else {
                              setEditingPeerAddr((prev) => ({
                                ...prev,
                                [peer.deviceId]: peer.lastAddr ?? "",
                              }));
                              setEditingPeerId(peer.deviceId);
                            }
                          }}
                        >
                          {editingPeerId === peer.deviceId ? "取消" : "修改地址"}
                        </button>
                        {peer.lastSeenAt && (
                          <span>
                            · 最近同步{" "}
                            {new Date(peer.lastSeenAt).toLocaleTimeString()}
                          </span>
                        )}
                      </div>
                    </div>

                    <div className="flex items-center gap-1.5 shrink-0">
                      <select
                        value={peer.role}
                        onChange={(e) =>
                          void handleUpdatePeerPolicy({
                            deviceId: peer.deviceId,
                            role: e.target.value,
                          })
                        }
                        className="mg-select"
                        title="对方设备角色：若对方为主节点，本机将跳过后台定时预热以免重复触发"
                      >
                        <option value="follower">对方为从节点</option>
                        <option value="leader">对方为主节点</option>
                      </select>
                      <button
                        type="button"
                        disabled={syncingPeerId === peer.deviceId || !peer.lastAddr}
                        className="mg-pill mg-pill-primary"
                        onClick={() => void handleSyncPeer(peer)}
                      >
                        <RefreshCw
                          size={12}
                          className={
                            syncingPeerId === peer.deviceId
                              ? "animate-spin"
                              : ""
                          }
                        />
                        {syncingPeerId === peer.deviceId ? "同步中…" : "立即同步"}
                      </button>
                      <button
                        type="button"
                        className="mg-icon-btn"
                        title="移除配对设备"
                        onClick={() => void handleRemovePeer(peer)}
                      >
                        <Trash2 size={13} />
                      </button>
                    </div>
                  </div>

                  {(!peer.lastAddr || editingPeerId === peer.deviceId) && (
                    <div className="flex items-center gap-2">
                      <input
                        value={draftAddr}
                        onChange={(e) =>
                          setEditingPeerAddr((prev) => ({
                            ...prev,
                            [peer.deviceId]: e.target.value,
                          }))
                        }
                        placeholder="填写对方局域网 IP（如 192.168.1.10，默认端口 38420）"
                        className="mg-input flex-1 px-2.5 py-1 font-mono-num"
                      />
                      <button
                        type="button"
                        className="mg-pill"
                        onClick={() =>
                          void handleUpdatePeerPolicy({
                            deviceId: peer.deviceId,
                            lastAddr: draftAddr,
                          })
                        }
                      >
                        保存地址
                      </button>
                    </div>
                  )}

                  <div className="flex flex-wrap items-center gap-4 pt-0.5">
                    <label className="inline-flex items-center gap-1.5 cursor-pointer">
                      <input
                        type="checkbox"
                        checked={peer.syncProviders}
                        onChange={(e) =>
                          void handleUpdatePeerPolicy({
                            deviceId: peer.deviceId,
                            syncProviders: e.target.checked,
                          })
                        }
                      />
                      <span>中转与模型</span>
                    </label>
                    <label className="inline-flex items-center gap-1.5 cursor-pointer">
                      <input
                        type="checkbox"
                        checked={peer.syncSecretNotes}
                        onChange={(e) =>
                          void handleUpdatePeerPolicy({
                            deviceId: peer.deviceId,
                            syncSecretNotes: e.target.checked,
                          })
                        }
                      />
                      <span>密码与 2FA 备注</span>
                    </label>
                    <label className="inline-flex items-center gap-1.5 cursor-pointer">
                      <input
                        type="checkbox"
                        checked={peer.syncCodexOauth}
                        onChange={(e) =>
                          void handleUpdatePeerPolicy({
                            deviceId: peer.deviceId,
                            syncCodexOauth: e.target.checked,
                          })
                        }
                      />
                      <span>Codex 登录态</span>
                    </label>
                  </div>

                  {peer.syncCodexOauth && (
                    <div style={{ color: "var(--amber)" }}>
                      建议仅在同一网络出口的个人设备间同步 Codex 登录态；Antigravity 桌面端登录态不会跨机复制。
                    </div>
                  )}
                </div>
              );
            })
          )}
        </div>
      </div>
    </div>
  );
}
