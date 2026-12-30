import { useEffect, useMemo, useState } from "react";
import {
  Activity,
  Check,
  ChevronDown,
  ChevronRight,
  Download,
  FolderPlus,
  Pencil,
  Plus,
  RefreshCw,
  Server,
  Terminal,
  Trash2,
} from "lucide-react";
import { EmptyState } from "../../components/EmptyState";
import type {
  DiscoveredAgentMcp,
  LibraryAgentInfo,
  LibraryProjectSummary,
  McpHealthResult,
  McpServerSummary,
} from "../../types/domain";
import { AgentToggleBar } from "./AgentToggleBar";

interface Props {
  agents: LibraryAgentInfo[];
  servers: McpServerSummary[];
  discovered: DiscoveredAgentMcp[];
  projects: LibraryProjectSummary[];
  healthMap: Record<string, McpHealthResult>;
  checkingIds: Set<string>;
  scanningAgents: boolean;
  busyId: string | null;
  adoptingNames: Set<string>;
  onAddServer: () => void;
  onEditServer: (serverId: string) => void;
  onToggleEnabled: (server: McpServerSummary) => void;
  onSetAgents: (server: McpServerSummary, nextAgents: string[]) => void;
  onDeleteServer: (server: McpServerSummary) => void;
  onCheckOne: (serverId: string) => void;
  onRescanAgents: () => void;
  onAdoptServers: (names: string[]) => void;
  onAddProject: () => void;
  onRemoveProject: (proj: LibraryProjectSummary) => void;
  onSetProjectMcp: (
    projectId: string,
    serverId: string,
    agents: string[],
  ) => void;
}

function serverSubtitle(s: McpServerSummary): string {
  if (s.transport === "stdio") {
    const cmd = s.command ?? "";
    return s.args.length > 0 ? `${cmd} ${s.args.join(" ")}` : cmd;
  }
  return s.url ?? "";
}

export function McpTab({
  agents,
  servers,
  discovered,
  projects,
  healthMap,
  checkingIds,
  scanningAgents,
  busyId,
  adoptingNames,
  onAddServer,
  onEditServer,
  onToggleEnabled,
  onSetAgents,
  onDeleteServer,
  onCheckOne,
  onRescanAgents,
  onAdoptServers,
  onAddProject,
  onRemoveProject,
  onSetProjectMcp,
}: Props) {
  const [innerTab, setInnerTab] = useState<"library" | "agent">("library");
  const [sortAsc, setSortAsc] = useState(true);
  const [showDisabled, setShowDisabled] = useState(false);
  const [expandedToolsId, setExpandedToolsId] = useState<string | null>(null);
  const [confirmDeleteKey, setConfirmDeleteKey] = useState<string | null>(null);
  const [expandedProjectIds, setExpandedProjectIds] = useState<Set<string>>(
    () => new Set(),
  );
  const [selectedDiscovered, setSelectedDiscovered] = useState<Set<string>>(
    () => new Set(),
  );

  useEffect(() => {
    if (!confirmDeleteKey) return;
    const timer = window.setTimeout(() => setConfirmDeleteKey(null), 3500);
    return () => window.clearTimeout(timer);
  }, [confirmDeleteKey]);

  const unmanagedDiscovered = useMemo(
    () => discovered.filter((d) => !d.alreadyInLibrary),
    [discovered],
  );

  const sortedServers = useMemo(() => {
    const copy = [...servers];
    copy.sort((a, b) => {
      const cmp = a.name.toLowerCase().localeCompare(b.name.toLowerCase());
      return sortAsc ? cmp : -cmp;
    });
    return copy;
  }, [servers, sortAsc]);

  const enabledServers = sortedServers.filter((s) => s.enabled);
  const disabledServers = sortedServers.filter((s) => !s.enabled);

  const projectMcpFilesHint = useMemo(() => {
    return Array.from(new Set(agents.map((a) => a.projectMcpRel))).join("、");
  }, [agents]);

  const toggleProjectExpand = (id: string) => {
    setExpandedProjectIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  const toggleDiscoveredSelection = (name: string) => {
    setSelectedDiscovered((prev) => {
      const next = new Set(prev);
      if (next.has(name)) next.delete(name);
      else next.add(name);
      return next;
    });
  };

  const renderServerRow = (s: McpServerSummary) => {
    const health = healthMap[s.id];
    const isChecking = checkingIds.has(s.id);
    const toolsOpen = expandedToolsId === s.id;
    const isBusy = busyId === s.id;
    const confirmingDelete = confirmDeleteKey === `mcp:${s.id}`;
    const dotClass = !s.enabled
      ? "dot-idle"
      : health?.state === "error" || health?.state === "auth"
        ? "dot-warn"
        : s.agents.length > 0
          ? "dot-live"
          : "dot-idle";

    return (
      <div
        key={s.id}
        className={`mg-row transition-opacity ${s.enabled ? "" : "opacity-55"}`}
      >
        <div className="mg-row-head px-4 py-3 space-y-2 text-xs">
          {/* Top line: status dot + name + transport/health + actions + switch (mirrors CodexAccountsTab) */}
          <div className="flex items-center justify-between gap-3">
            <div className="flex items-center gap-2.5 min-w-0 flex-1">
              <span className={dotClass} />
              <span className="text-sm font-medium truncate">{s.name}</span>
              <span
                className="shrink-0 uppercase"
                style={{ color: "var(--muted)" }}
              >
                {s.transport}
              </span>
              {isChecking && !health ? (
                <span
                  className="inline-flex items-center gap-1 shrink-0"
                  style={{ color: "var(--muted)" }}
                >
                  <RefreshCw size={11} className="animate-spin" />
                  连接中…
                </span>
              ) : health ? (
                health.state === "ok" ? (
                  <button
                    type="button"
                    className="inline-flex items-center gap-1 shrink-0 font-medium bg-transparent border-0 p-0 cursor-pointer"
                    style={{ color: "var(--green)" }}
                    title={`点击${toolsOpen ? "收起" : "展开"}工具列表（${health.latencyMs}ms）`}
                    onClick={() => setExpandedToolsId(toolsOpen ? null : s.id)}
                  >
                    <span>· {health.toolsCount} 个工具</span>
                    {isChecking ? (
                      <RefreshCw size={11} className="animate-spin" />
                    ) : toolsOpen ? (
                      <ChevronDown size={12} />
                    ) : (
                      <ChevronRight size={12} />
                    )}
                  </button>
                ) : health.state === "auth" ? (
                  <span
                    className="inline-flex items-center gap-1 truncate"
                    style={{ color: "var(--amber)" }}
                    title={health.detail ?? "需要认证"}
                  >
                    <span className="truncate">
                      · {health.detail ?? "需要认证"}
                    </span>
                    {isChecking && (
                      <RefreshCw size={11} className="animate-spin shrink-0" />
                    )}
                  </span>
                ) : (
                  <span
                    className="inline-flex items-center gap-1 truncate"
                    style={{ color: "var(--red)" }}
                    title={health.detail ?? "连接失败"}
                  >
                    <span className="truncate">
                      · {health.detail ?? "连接失败"}
                    </span>
                    {isChecking && (
                      <RefreshCw size={11} className="animate-spin shrink-0" />
                    )}
                  </span>
                )
              ) : s.note ? (
                <span
                  className="truncate hidden sm:inline"
                  style={{ color: "var(--placeholder)" }}
                >
                  · {s.note}
                </span>
              ) : null}
            </div>

            <div className="flex items-center gap-1 shrink-0">
              <button
                type="button"
                disabled={isChecking || isBusy}
                className="mg-icon-btn"
                title="测试连通性并拉取工具列表"
                onClick={() => onCheckOne(s.id)}
              >
                <Activity
                  size={13}
                  className={isChecking ? "animate-pulse" : ""}
                />
              </button>
              <button
                type="button"
                disabled={isBusy}
                className="mg-icon-btn"
                title="编辑服务器"
                onClick={() => onEditServer(s.id)}
              >
                <Pencil size={13} />
              </button>
              {confirmingDelete ? (
                <button
                  type="button"
                  disabled={isBusy}
                  className="mg-pill mg-pill-danger"
                  style={{ height: 24, padding: "0 8px", fontSize: 11 }}
                  onClick={() => {
                    setConfirmDeleteKey(null);
                    onDeleteServer(s);
                  }}
                >
                  确认删除
                </button>
              ) : (
                <button
                  type="button"
                  disabled={isBusy}
                  className="mg-icon-btn"
                  title="删除服务器"
                  onClick={() => setConfirmDeleteKey(`mcp:${s.id}`)}
                >
                  <Trash2 size={13} />
                </button>
              )}
              <button
                type="button"
                role="switch"
                aria-checked={s.enabled}
                disabled={isBusy}
                className={`mg-switch ml-1 ${s.enabled ? "on" : ""}`}
                title={s.enabled ? "关闭（从所有 Agent 移除）" : "启用并同步"}
                onClick={() => onToggleEnabled(s)}
              />
            </div>
          </div>

          {/* Second line: command/URL on left + quiet agent pills on right (mirrors CodexAccountsTab second line) */}
          <div className="pl-[17px] flex flex-wrap items-center justify-between gap-2">
            <span
              className="font-mono-num truncate max-w-[340px]"
              style={{ color: "var(--muted)" }}
              title={serverSubtitle(s)}
            >
              {serverSubtitle(s)}
            </span>
            <AgentToggleBar
              agents={agents}
              selected={s.agents}
              disabled={isBusy || !s.enabled}
              transport={s.transport}
              kind="mcp"
              onChange={(next) => onSetAgents(s, next)}
            />
          </div>
        </div>

        {toolsOpen && health && health.state === "ok" && (
          <div className="mg-drawer px-4 py-3 text-xs space-y-2">
            <div style={{ color: "var(--muted)" }}>
              共 {health.toolsCount} 个工具 · 耗时 {health.latencyMs}ms
            </div>
            {health.tools.length === 0 ? (
              <div style={{ color: "var(--muted)" }}>
                服务器连接正常，但未返回工具列表。
              </div>
            ) : (
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-1.5 max-h-[200px] overflow-y-auto">
                {health.tools.map((t) => (
                  <div
                    key={t.name}
                    className="px-2.5 py-1.5 rounded-lg"
                    style={{
                      background: "var(--card)",
                      border: "1px solid var(--line-2)",
                    }}
                  >
                    <div className="font-mono-num font-medium truncate">
                      {t.name}
                    </div>
                    {t.description && (
                      <div
                        className="line-clamp-2 mt-0.5"
                        style={{ color: "var(--muted)" }}
                      >
                        {t.description}
                      </div>
                    )}
                  </div>
                ))}
              </div>
            )}
          </div>
        )}
      </div>
    );
  };

  return (
    <div className="space-y-4">
      {/* Quiet section header matching CodexProvidersTab */}
      <div className="space-y-2">
        <div className="px-1 flex flex-wrap items-center justify-between gap-2 text-xs">
          <div className="flex items-center gap-3">
            <button
              type="button"
              onClick={() => setInnerTab("library")}
              className="bg-transparent border-0 p-0 cursor-pointer transition-colors"
              style={{
                color: innerTab === "library" ? "var(--fg)" : "var(--muted)",
                fontWeight: innerTab === "library" ? 600 : 500,
              }}
            >
              资源库 ({servers.length})
            </button>
            <button
              type="button"
              onClick={() => setInnerTab("agent")}
              className="bg-transparent border-0 p-0 cursor-pointer transition-colors inline-flex items-center gap-1"
              style={{
                color: innerTab === "agent" ? "var(--fg)" : "var(--muted)",
                fontWeight: innerTab === "agent" ? 600 : 500,
              }}
            >
              <span>Agent 中已有 ({unmanagedDiscovered.length})</span>
              {unmanagedDiscovered.length > 0 && innerTab !== "agent" && (
                <span
                  className="w-1.5 h-1.5 rounded-full"
                  style={{ background: "var(--amber)" }}
                />
              )}
            </button>
          </div>

          <div className="flex items-center gap-2">
            {innerTab === "library" ? (
              <>
                <span
                  className="text-[11px] hidden sm:inline"
                  style={{ color: "var(--placeholder)" }}
                >
                  写前自动备份，按各 Agent 原生格式直写
                </span>
                {servers.length > 1 && (
                  <button
                    type="button"
                    className="bg-transparent border-0 p-0 text-[11px] font-mono-num cursor-pointer"
                    style={{ color: "var(--muted)" }}
                    onClick={() => setSortAsc((v) => !v)}
                    title="切换排序"
                  >
                    {sortAsc ? "A→Z" : "Z→A"}
                  </button>
                )}
              </>
            ) : (
              <>
                <button
                  type="button"
                  disabled={scanningAgents}
                  className="mg-pill"
                  style={{ height: 24, fontSize: 11 }}
                  onClick={onRescanAgents}
                >
                  <RefreshCw
                    size={11}
                    className={scanningAgents ? "animate-spin" : ""}
                  />
                  重新扫描
                </button>
                {selectedDiscovered.size > 0 && (
                  <button
                    type="button"
                    className="mg-pill mg-pill-primary"
                    style={{ height: 24, fontSize: 11 }}
                    onClick={() => {
                      onAdoptServers(Array.from(selectedDiscovered));
                      setSelectedDiscovered(new Set());
                    }}
                  >
                    <Download size={11} />
                    接管选中 ({selectedDiscovered.size})
                  </button>
                )}
              </>
            )}
          </div>
        </div>

        {innerTab === "library" ? (
          servers.length === 0 ? (
            <div className="mg-group">
              <EmptyState
                compact
                icon={<Server size={16} />}
                title="还没有 MCP 服务器"
                description="添加一次 MCP 服务器，或切换到「Agent 中已有」接管本机现有配置，按各 Agent 原生格式直写同步。"
                action={
                  <>
                    <button
                      type="button"
                      className="mg-pill"
                      onClick={onAddServer}
                    >
                      <Plus size={13} />
                      添加服务器
                    </button>
                    {unmanagedDiscovered.length > 0 && (
                      <button
                        type="button"
                        className="mg-pill"
                        onClick={() => setInnerTab("agent")}
                      >
                        接管 Agent 中已有 ({unmanagedDiscovered.length})
                      </button>
                    )}
                  </>
                }
              />
            </div>
          ) : (
            <div className="space-y-2.5">
              {enabledServers.length > 0 && (
                <div className="mg-group">
                  {enabledServers.map(renderServerRow)}
                </div>
              )}

              {disabledServers.length > 0 && (
                <div className="space-y-2">
                  <button
                    type="button"
                    className="px-1 inline-flex items-center gap-1 text-xs bg-transparent border-0 cursor-pointer"
                    style={{ color: "var(--muted)" }}
                    onClick={() => setShowDisabled((v) => !v)}
                  >
                    <span>已关闭 ({disabledServers.length})</span>
                    {showDisabled ? (
                      <ChevronDown size={13} />
                    ) : (
                      <ChevronRight size={13} />
                    )}
                  </button>
                  {showDisabled && (
                    <div className="mg-group">
                      {disabledServers.map(renderServerRow)}
                    </div>
                  )}
                </div>
              )}
            </div>
          )
        ) : unmanagedDiscovered.length === 0 ? (
          <div className="mg-group">
            <EmptyState
              compact
              icon={<Terminal size={16} />}
              title="没有待接管的 MCP 服务器"
              description="当前已检测到的本机 Agent 配置中，所有 MCP 服务器均已纳入资源库或尚未配置。"
            />
          </div>
        ) : (
          <div className="mg-group">
            {unmanagedDiscovered.map((item) => {
              const checked = selectedDiscovered.has(item.name);
              const adopting = adoptingNames.has(item.name);
              const sub =
                item.transport === "stdio"
                  ? [item.command ?? "", ...item.args].join(" ").trim()
                  : item.url ?? "";
              return (
                <div
                  key={item.name}
                  className="mg-row px-4 py-3 flex items-center justify-between gap-3 text-xs"
                >
                  <div className="flex items-center gap-2.5 min-w-0 flex-1">
                    <button
                      type="button"
                      role="checkbox"
                      aria-checked={checked}
                      disabled={adopting}
                      onClick={() => toggleDiscoveredSelection(item.name)}
                      className="w-4 h-4 rounded-full flex items-center justify-center shrink-0 transition-colors cursor-pointer"
                      style={{
                        background: checked ? "var(--fg)" : "transparent",
                        border: checked
                          ? "1.5px solid var(--fg)"
                          : "1.5px solid var(--line)",
                        color: "var(--bg)",
                      }}
                    >
                      {checked && <Check size={10} strokeWidth={3} />}
                    </button>
                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="text-sm font-medium truncate">
                          {item.name}
                        </span>
                        <span style={{ color: "var(--muted)" }}>
                          {item.foundInAgents
                            .map(
                              (aid) =>
                                agents.find((a) => a.id === aid)?.shortLabel ??
                                aid,
                            )
                            .join(" · ")}
                        </span>
                      </div>
                      <div
                        className="font-mono-num truncate mt-0.5"
                        style={{ color: "var(--muted)" }}
                      >
                        {sub}
                      </div>
                    </div>
                  </div>
                  <button
                    type="button"
                    disabled={adopting}
                    className="mg-pill shrink-0"
                    onClick={() => onAdoptServers([item.name])}
                  >
                    {adopting ? (
                      <RefreshCw size={12} className="animate-spin" />
                    ) : (
                      <Download size={12} />
                    )}
                    {adopting ? "接管中…" : "接管"}
                  </button>
                </div>
              );
            })}
          </div>
        )}
      </div>

      {/* Project-level MCP servers */}
      {innerTab === "library" && (
        <div className="space-y-2">
          <div className="px-1 flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-2 min-w-0">
              <span className="section-label shrink-0">项目服务器</span>
              <span
                className="text-[11px] font-mono-num truncate hidden sm:inline"
                style={{ color: "var(--placeholder)" }}
                title={`写入项目的 ${projectMcpFilesHint}`}
              >
                {projectMcpFilesHint}
              </span>
            </div>
            <button type="button" className="mg-pill" onClick={onAddProject}>
              <FolderPlus size={12} />
              添加项目
            </button>
          </div>

          {projects.length > 0 && (
            <div className="mg-group">
              {projects.map((proj) => {
                const open = expandedProjectIds.has(proj.id);
                const boundCount = Object.keys(proj.mcpBindings).length;
                const confirmingDel = confirmDeleteKey === `proj:${proj.id}`;
                return (
                  <div key={proj.id} className="mg-row text-xs">
                    <div className="mg-row-head px-4 py-2.5 flex items-center justify-between gap-3">
                      <button
                        type="button"
                        onClick={() => toggleProjectExpand(proj.id)}
                        className="flex items-center gap-2 min-w-0 flex-1 text-left bg-transparent border-0 p-0 cursor-pointer"
                      >
                        {open ? (
                          <ChevronDown
                            size={14}
                            style={{ color: "var(--muted)" }}
                          />
                        ) : (
                          <ChevronRight
                            size={14}
                            style={{ color: "var(--muted)" }}
                          />
                        )}
                        <div className="min-w-0">
                          <div className="flex items-center gap-2">
                            <span className="text-sm font-medium truncate">
                              {proj.name}
                            </span>
                            <span style={{ color: "var(--muted)" }}>
                              {boundCount} 个 MCP
                            </span>
                            {!proj.exists && (
                              <span style={{ color: "var(--red)" }}>
                                · 目录不存在
                              </span>
                            )}
                          </div>
                          <div
                            className="font-mono-num truncate mt-0.5"
                            style={{ color: "var(--muted)" }}
                          >
                            {proj.rootPath}
                          </div>
                        </div>
                      </button>
                      {confirmingDel ? (
                        <button
                          type="button"
                          className="mg-pill mg-pill-danger shrink-0"
                          style={{ height: 24, padding: "0 8px", fontSize: 11 }}
                          onClick={() => {
                            setConfirmDeleteKey(null);
                            onRemoveProject(proj);
                          }}
                        >
                          确认移除
                        </button>
                      ) : (
                        <button
                          type="button"
                          className="mg-icon-btn shrink-0"
                          title="移除项目（自动清理 Switchyard 写入的条目）"
                          onClick={() =>
                            setConfirmDeleteKey(`proj:${proj.id}`)
                          }
                        >
                          <Trash2 size={13} />
                        </button>
                      )}
                    </div>

                    {open && (
                      <div className="mg-drawer px-4 py-2.5 space-y-2">
                        {enabledServers.length === 0 ? (
                          <div style={{ color: "var(--muted)" }}>
                            请先在上方资源库添加并启用至少一个 MCP 服务器。
                          </div>
                        ) : (
                          enabledServers.map((srv) => (
                            <div
                              key={srv.id}
                              className="flex flex-wrap items-center justify-between gap-2"
                            >
                              <div className="min-w-0 flex items-center gap-2">
                                <span className="font-medium">{srv.name}</span>
                                <span
                                  className="font-mono-num truncate max-w-[240px]"
                                  style={{ color: "var(--muted)" }}
                                >
                                  {serverSubtitle(srv)}
                                </span>
                              </div>
                              <AgentToggleBar
                                agents={agents}
                                selected={proj.mcpBindings[srv.id] ?? []}
                                transport={srv.transport}
                                kind="mcp"
                                showAllButton={false}
                                onChange={(next) =>
                                  onSetProjectMcp(proj.id, srv.id, next)
                                }
                              />
                            </div>
                          ))
                        )}
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </div>
      )}
    </div>
  );
}
