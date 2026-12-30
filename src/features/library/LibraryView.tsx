import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { Activity, FolderOpen, Github, Plus, RefreshCw } from "lucide-react";
import { SegmentedControl } from "../../components/SegmentedControl";
import { api } from "../../lib/api";
import type {
  DiscoveredAgentMcp,
  DiscoveredAgentSkill,
  LibraryMutationResult,
  LibraryOverview,
  LibraryProjectSummary,
  McpHealthEvent,
  McpHealthResult,
  McpServerSummary,
  SaveMcpServerRequest,
  SkillSummary,
} from "../../types/domain";
import { ImportSkillModal } from "./ImportSkillModal";
import { McpServerModal } from "./McpServerModal";
import { McpTab } from "./McpTab";
import { ProjectModal } from "./ProjectModal";
import { SkillsTab } from "./SkillsTab";

interface Props {
  refreshTick: number;
  onRefreshLogs: () => void;
  onNotify: (msg: string) => void;
}

type LibrarySub = "mcp" | "skills";

export function LibraryView({ refreshTick, onRefreshLogs, onNotify }: Props) {
  const [sub, setSub] = useState<LibrarySub>("mcp");
  const [overview, setOverview] = useState<LibraryOverview | null>(null);
  const [discoveredMcps, setDiscoveredMcps] = useState<DiscoveredAgentMcp[]>(
    [],
  );
  const [discoveredSkills, setDiscoveredSkills] = useState<
    DiscoveredAgentSkill[]
  >([]);
  const [loading, setLoading] = useState(true);
  const [syncing, setSyncing] = useState(false);
  const [scanningAgents, setScanningAgents] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [adoptingNames, setAdoptingNames] = useState<Set<string>>(
    () => new Set(),
  );

  const [healthMap, setHealthMap] = useState<Record<string, McpHealthResult>>(
    {},
  );
  const [checkingIds, setCheckingIds] = useState<Set<string>>(() => new Set());
  const [checkingAll, setCheckingAll] = useState(false);

  const [mcpModalOpen, setMcpModalOpen] = useState(false);
  const [editingMcpId, setEditingMcpId] = useState<string | null>(null);
  const [skillModal, setSkillModal] = useState<{
    open: boolean;
    mode: "local" | "github";
  }>({ open: false, mode: "local" });
  const [projectModalOpen, setProjectModalOpen] = useState(false);

  const notifySyncOutcome = useCallback(
    (prefix: string, res: LibraryMutationResult) => {
      const notes: string[] = [];
      if (res.syncReport.skipped.length > 0) {
        notes.push(res.syncReport.skipped[0]);
      } else if (res.syncReport.warnings.length > 0) {
        notes.push(res.syncReport.warnings[0]);
      }
      onNotify(notes.length > 0 ? `${prefix}（${notes.join("；")}）` : prefix);
    },
    [onNotify],
  );

  const subRef = useRef<LibrarySub>(sub);
  subRef.current = sub;
  const prevSubRef = useRef<LibrarySub>(sub);
  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const applyOverview = useCallback((ov: LibraryOverview) => {
    setOverview(ov);
    setHealthMap((prev) => {
      const next: Record<string, McpHealthResult> = { ...(ov.mcpHealth ?? {}) };
      for (const [id, cur] of Object.entries(next)) {
        const existing = prev[id];
        if (existing && existing.checkedAt > cur.checkedAt) {
          next[id] = existing;
        }
      }
      return next;
    });
    setCheckingIds(new Set(ov.mcpCheckingIds ?? []));
  }, []);

  const triggerAutoCheckMcp = useCallback((force = false) => {
    void api
      .checkAllMcpServersHealth(true, force)
      .then((results) => {
        if (!mountedRef.current || results.length === 0) return;
        setHealthMap((prev) => {
          const next = { ...prev };
          for (const r of results) {
            next[r.serverId] = r;
          }
          return next;
        });
        setCheckingIds((prev) => {
          let changed = false;
          for (const r of results) {
            if (prev.has(r.serverId)) {
              changed = true;
              break;
            }
          }
          if (!changed) return prev;
          const next = new Set(prev);
          for (const r of results) next.delete(r.serverId);
          return next;
        });
      })
      .catch(() => {});
  }, []);

  const loadAll = useCallback(
    async (silent = false, forceHealthCheck = false) => {
      if (!silent) setLoading(true);
      setScanningAgents(true);
      try {
        const [ov, mcps, skills] = await Promise.all([
          api.getLibraryOverview(),
          api.scanAgentMcpServers().catch(() => [] as DiscoveredAgentMcp[]),
          api.scanAgentSkills().catch(() => [] as DiscoveredAgentSkill[]),
        ]);
        applyOverview(ov);
        setDiscoveredMcps(mcps);
        setDiscoveredSkills(skills);
        if (
          subRef.current === "mcp" &&
          ov.mcpServers.some((s) => s.enabled)
        ) {
          triggerAutoCheckMcp(forceHealthCheck);
        }
      } catch (err) {
        onNotify(String(err));
      } finally {
        setLoading(false);
        setScanningAgents(false);
      }
    },
    [applyOverview, onNotify, triggerAutoCheckMcp],
  );

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void listen<McpHealthEvent>("switchyard://mcp-health-updated", (ev) => {
      if (disposed) return;
      const { serverId, status, result } = ev.payload;
      if (status === "checking") {
        setCheckingIds((prev) => {
          if (prev.has(serverId)) return prev;
          const next = new Set(prev);
          next.add(serverId);
          return next;
        });
      } else {
        setCheckingIds((prev) => {
          if (!prev.has(serverId)) return prev;
          const next = new Set(prev);
          next.delete(serverId);
          return next;
        });
        if (result) {
          setHealthMap((prev) => ({ ...prev, [serverId]: result }));
        }
      }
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

  useEffect(() => {
    void loadAll(false, false);
  }, [loadAll]);

  useEffect(() => {
    if (refreshTick > 0) {
      void loadAll(true, subRef.current === "mcp");
    }
  }, [refreshTick, loadAll]);

  const hasEnabledMcp =
    overview?.mcpServers.some((s) => s.enabled) ?? false;

  useEffect(() => {
    const prev = prevSubRef.current;
    prevSubRef.current = sub;
    if (prev !== "mcp" && sub === "mcp" && hasEnabledMcp) {
      triggerAutoCheckMcp(false);
    }
  }, [sub, hasEnabledMcp, triggerAutoCheckMcp]);

  const refreshDiscoveredMcps = useCallback(async () => {
    setScanningAgents(true);
    try {
      setDiscoveredMcps(await api.scanAgentMcpServers());
    } catch (err) {
      onNotify(String(err));
    } finally {
      setScanningAgents(false);
    }
  }, [onNotify]);

  const refreshDiscoveredSkills = useCallback(async () => {
    setScanningAgents(true);
    try {
      setDiscoveredSkills(await api.scanAgentSkills());
    } catch (err) {
      onNotify(String(err));
    } finally {
      setScanningAgents(false);
    }
  }, [onNotify]);

  const handleSyncAll = async () => {
    setSyncing(true);
    try {
      const res = await api.syncLibraryAll();
      applyOverview(res.overview);
      onRefreshLogs();
      notifySyncOutcome(
        res.syncReport.writtenFiles.length > 0
          ? `已同步 ${res.syncReport.writtenFiles.length} 处配置`
          : "所有 Agent 配置均已是最新",
        res,
      );
    } catch (err) {
      onNotify(String(err));
    } finally {
      setSyncing(false);
    }
  };

  // --- MCP Handlers ---

  const handleSaveMcp = async (req: SaveMcpServerRequest) => {
    const res = await api.saveMcpServer(req);
    applyOverview(res.overview);
    onRefreshLogs();
    void refreshDiscoveredMcps();
    if (req.enabled) {
      triggerAutoCheckMcp(false);
    }
    notifySyncOutcome(
      req.id ? `已更新 MCP 服务器「${req.name}」` : `已添加 MCP 服务器「${req.name}」`,
      res,
    );
  };

  const handleToggleMcpEnabled = async (srv: McpServerSummary) => {
    setBusyId(srv.id);
    try {
      const nextEnabled = !srv.enabled;
      const res = await api.toggleMcpServerEnabled(srv.id, nextEnabled);
      applyOverview(res.overview);
      onRefreshLogs();
      if (nextEnabled) {
        triggerAutoCheckMcp(false);
      }
      notifySyncOutcome(
        nextEnabled ? `已启用「${srv.name}」` : `已关闭「${srv.name}」`,
        res,
      );
    } catch (err) {
      onNotify(String(err));
    } finally {
      setBusyId(null);
    }
  };

  const handleSetMcpAgents = async (
    srv: McpServerSummary,
    nextAgents: string[],
  ) => {
    setBusyId(srv.id);
    try {
      const res = await api.setMcpServerAgents(srv.id, nextAgents);
      applyOverview(res.overview);
      onRefreshLogs();
      notifySyncOutcome(`已同步「${srv.name}」`, res);
    } catch (err) {
      onNotify(String(err));
    } finally {
      setBusyId(null);
    }
  };

  const handleDeleteMcp = async (srv: McpServerSummary) => {
    setBusyId(srv.id);
    try {
      const res = await api.deleteMcpServer(srv.id);
      applyOverview(res.overview);
      onRefreshLogs();
      void refreshDiscoveredMcps();
      notifySyncOutcome(`已删除「${srv.name}」`, res);
    } catch (err) {
      onNotify(String(err));
    } finally {
      setBusyId(null);
    }
  };

  const handleAdoptMcps = async (names: string[]) => {
    if (names.length === 0) return;
    setAdoptingNames((prev) => {
      const next = new Set(prev);
      for (const n of names) next.add(n);
      return next;
    });
    try {
      const res = await api.adoptAgentMcpServers(names);
      applyOverview(res.overview);
      // Immediately mark adopted items locally so UI updates with zero lag.
      const lowerSet = new Set(names.map((n) => n.toLowerCase()));
      setDiscoveredMcps((prev) =>
        prev.map((d) =>
          lowerSet.has(d.name.toLowerCase())
            ? { ...d, alreadyInLibrary: true }
            : d,
        ),
      );
      onRefreshLogs();
      triggerAutoCheckMcp(false);
      notifySyncOutcome(`已接管 ${names.length} 个 MCP 服务器`, res);
    } catch (err) {
      onNotify(String(err));
    } finally {
      setAdoptingNames((prev) => {
        const next = new Set(prev);
        for (const n of names) next.delete(n);
        return next;
      });
    }
  };

  const handleCheckOneMcp = async (serverId: string) => {
    setCheckingIds((prev) => new Set(prev).add(serverId));
    try {
      const result = await api.checkMcpServerHealth(serverId);
      setHealthMap((prev) => ({ ...prev, [serverId]: result }));
    } catch (err) {
      onNotify(String(err));
    } finally {
      setCheckingIds((prev) => {
        const next = new Set(prev);
        next.delete(serverId);
        return next;
      });
    }
  };

  const handleCheckAllMcp = async () => {
    setCheckingAll(true);
    try {
      const results = await api.checkAllMcpServersHealth(true, true);
      setHealthMap((prev) => {
        const next = { ...prev };
        for (const r of results) {
          next[r.serverId] = r;
        }
        return next;
      });
      if (results.length > 0) {
        const okCount = results.filter((r) => r.state === "ok").length;
        onNotify(`MCP 检测完成：${okCount}/${results.length} 个连接正常`);
      }
    } catch (err) {
      onNotify(String(err));
    } finally {
      setCheckingAll(false);
    }
  };

  // --- Skill Handlers ---

  const handleToggleSkillEnabled = async (skl: SkillSummary) => {
    setBusyId(skl.id);
    try {
      const res = await api.toggleSkillEnabled(skl.id, !skl.enabled);
      setOverview(res.overview);
      onRefreshLogs();
      notifySyncOutcome(
        !skl.enabled ? `已启用技能「${skl.name}」` : `已关闭技能「${skl.name}」`,
        res,
      );
    } catch (err) {
      onNotify(String(err));
    } finally {
      setBusyId(null);
    }
  };

  const handleSetSkillAgents = async (
    skl: SkillSummary,
    nextAgents: string[],
  ) => {
    setBusyId(skl.id);
    try {
      const res = await api.setSkillAgents(skl.id, nextAgents);
      setOverview(res.overview);
      onRefreshLogs();
      notifySyncOutcome(`已同步技能「${skl.name}」`, res);
    } catch (err) {
      onNotify(String(err));
    } finally {
      setBusyId(null);
    }
  };

  const handleUpdateSkillNote = async (
    skillId: string,
    note: string | null,
  ) => {
    try {
      const next = await api.updateSkillNote(skillId, note);
      setOverview(next);
      onNotify("已保存技能备注");
    } catch (err) {
      onNotify(String(err));
    }
  };

  const handleDeleteSkill = async (skl: SkillSummary) => {
    setBusyId(skl.id);
    try {
      const res = await api.deleteSkill(skl.id);
      setOverview(res.overview);
      onRefreshLogs();
      void refreshDiscoveredSkills();
      notifySyncOutcome(`已删除技能「${skl.name}」`, res);
    } catch (err) {
      onNotify(String(err));
    } finally {
      setBusyId(null);
    }
  };

  const handleAdoptSkills = async (names: string[]) => {
    if (names.length === 0) return;
    setAdoptingNames((prev) => {
      const next = new Set(prev);
      for (const n of names) next.add(n);
      return next;
    });
    try {
      const res = await api.adoptAgentSkills(names);
      setOverview(res.overview);
      const lowerSet = new Set(names.map((n) => n.toLowerCase()));
      setDiscoveredSkills((prev) =>
        prev.map((d) =>
          lowerSet.has(d.name.toLowerCase())
            ? { ...d, alreadyInLibrary: true }
            : d,
        ),
      );
      onRefreshLogs();
      notifySyncOutcome(`已接管 ${names.length} 个技能`, res);
    } catch (err) {
      onNotify(String(err));
    } finally {
      setAdoptingNames((prev) => {
        const next = new Set(prev);
        for (const n of names) next.delete(n);
        return next;
      });
    }
  };

  // --- Project Handlers ---

  const handleAddProject = async (rootPath: string, name?: string | null) => {
    const next = await api.addLibraryProject(rootPath, name);
    setOverview(next);
    onRefreshLogs();
    onNotify("已添加项目目录");
  };

  const handleRemoveProject = async (proj: LibraryProjectSummary) => {
    try {
      const res = await api.removeLibraryProject(proj.id);
      setOverview(res.overview);
      onRefreshLogs();
      notifySyncOutcome(`已移除项目「${proj.name}」`, res);
    } catch (err) {
      onNotify(String(err));
    }
  };

  const handleSetProjectMcp = async (
    projectId: string,
    serverId: string,
    agents: string[],
  ) => {
    try {
      const res = await api.setProjectMcpBinding(projectId, serverId, agents);
      setOverview(res.overview);
      notifySyncOutcome("已更新项目 MCP 配置", res);
    } catch (err) {
      onNotify(String(err));
    }
  };

  const handleSetProjectSkill = async (
    projectId: string,
    skillId: string,
    agents: string[],
  ) => {
    try {
      const res = await api.setProjectSkillBinding(projectId, skillId, agents);
      setOverview(res.overview);
      notifySyncOutcome("已更新项目技能配置", res);
    } catch (err) {
      onNotify(String(err));
    }
  };

  if (loading || !overview) {
    return (
      <div
        className="flex-1 flex items-center justify-center text-xs"
        style={{ color: "var(--muted)" }}
      >
        加载中…
      </div>
    );
  }

  const enabledMcpServers = overview.mcpServers.filter((s) => s.enabled);
  const enabledMcpCount = enabledMcpServers.length;
  const allEnabledChecking =
    enabledMcpCount > 0 &&
    enabledMcpServers.every((s) => checkingIds.has(s.id));
  const busyCheckAll = checkingAll || allEnabledChecking;

  return (
    <div className="flex-1 flex flex-col gap-3">
      {/* Single calm top bar matching CodexView & SettingsView */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <SegmentedControl
          value={sub}
          onChange={setSub}
          options={[
            {
              value: "mcp",
              label: "MCP 服务器",
              count: overview.mcpServers.length,
            },
            {
              value: "skills",
              label: "技能",
              count: overview.skills.length,
            },
          ]}
        />

        <div className="flex items-center gap-1.5">
          {sub === "mcp" ? (
            <>
              {enabledMcpCount > 0 && (
                <button
                  type="button"
                  disabled={busyCheckAll}
                  className="mg-pill"
                  onClick={() => void handleCheckAllMcp()}
                >
                  <Activity
                    size={12}
                    className={busyCheckAll ? "animate-pulse" : ""}
                  />
                  {busyCheckAll ? "检测中…" : "全部测试"}
                </button>
              )}
              <button
                type="button"
                className="mg-pill"
                onClick={() => {
                  setEditingMcpId(null);
                  setMcpModalOpen(true);
                }}
              >
                <Plus size={12} />
                添加服务器
              </button>
            </>
          ) : (
            <>
              <button
                type="button"
                className="mg-pill"
                onClick={() => setSkillModal({ open: true, mode: "local" })}
              >
                <FolderOpen size={12} />
                本地导入
              </button>
              <button
                type="button"
                className="mg-pill"
                onClick={() => setSkillModal({ open: true, mode: "github" })}
              >
                <Github size={12} />
                GitHub 导入
              </button>
            </>
          )}
          <button
            type="button"
            className="mg-icon-btn"
            title={`打开资源库目录 (${overview.libraryDir})`}
            onClick={() => void api.openPathInFileManager(null)}
          >
            <FolderOpen size={13} />
          </button>
          <button
            type="button"
            disabled={syncing}
            className="mg-icon-btn"
            title="立即重新同步全部配置"
            onClick={() => void handleSyncAll()}
          >
            <RefreshCw size={12} className={syncing ? "animate-spin" : ""} />
          </button>
        </div>
      </div>

      {sub === "mcp" ? (
        <McpTab
          agents={overview.agents}
          servers={overview.mcpServers}
          discovered={discoveredMcps}
          projects={overview.projects}
          healthMap={healthMap}
          checkingIds={checkingIds}
          scanningAgents={scanningAgents}
          busyId={busyId}
          adoptingNames={adoptingNames}
          onAddServer={() => {
            setEditingMcpId(null);
            setMcpModalOpen(true);
          }}
          onEditServer={(id) => {
            setEditingMcpId(id);
            setMcpModalOpen(true);
          }}
          onToggleEnabled={(s) => void handleToggleMcpEnabled(s)}
          onSetAgents={(s, next) => void handleSetMcpAgents(s, next)}
          onDeleteServer={(s) => void handleDeleteMcp(s)}
          onCheckOne={(id) => void handleCheckOneMcp(id)}
          onRescanAgents={() => void refreshDiscoveredMcps()}
          onAdoptServers={(names) => void handleAdoptMcps(names)}
          onAddProject={() => setProjectModalOpen(true)}
          onRemoveProject={(p) => void handleRemoveProject(p)}
          onSetProjectMcp={(pid, sid, ag) =>
            void handleSetProjectMcp(pid, sid, ag)
          }
        />
      ) : (
        <SkillsTab
          agents={overview.agents}
          skills={overview.skills}
          discovered={discoveredSkills}
          projects={overview.projects}
          scanningAgents={scanningAgents}
          busyId={busyId}
          adoptingNames={adoptingNames}
          onImportLocal={() => setSkillModal({ open: true, mode: "local" })}
          onImportGithub={() => setSkillModal({ open: true, mode: "github" })}
          onOpenSkillFolder={(p) => void api.openPathInFileManager(p)}
          onToggleEnabled={(s) => void handleToggleSkillEnabled(s)}
          onSetAgents={(s, next) => void handleSetSkillAgents(s, next)}
          onUpdateNote={handleUpdateSkillNote}
          onDeleteSkill={(s) => void handleDeleteSkill(s)}
          onRescanAgents={() => void refreshDiscoveredSkills()}
          onAdoptSkills={(names) => void handleAdoptSkills(names)}
          onAddProject={() => setProjectModalOpen(true)}
          onRemoveProject={(p) => void handleRemoveProject(p)}
          onSetProjectSkill={(pid, sid, ag) =>
            void handleSetProjectSkill(pid, sid, ag)
          }
        />
      )}

      <McpServerModal
        open={mcpModalOpen}
        editingId={editingMcpId}
        agents={overview.agents}
        onClose={() => {
          setMcpModalOpen(false);
          setEditingMcpId(null);
        }}
        onSave={handleSaveMcp}
        onNotify={onNotify}
      />

      <ImportSkillModal
        open={skillModal.open}
        initialMode={skillModal.mode}
        agents={overview.agents}
        onClose={() => setSkillModal((prev) => ({ ...prev, open: false }))}
        onImported={(res) => {
          setOverview(res.overview);
          onRefreshLogs();
          void refreshDiscoveredSkills();
          notifySyncOutcome("已导入技能并完成同步", res);
        }}
        onNotify={onNotify}
      />

      <ProjectModal
        open={projectModalOpen}
        onClose={() => setProjectModalOpen(false)}
        onAdd={handleAddProject}
        onNotify={onNotify}
      />
    </div>
  );
}
