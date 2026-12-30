import { useEffect, useMemo, useState } from "react";
import {
  Check,
  ChevronDown,
  ChevronRight,
  Download,
  FolderOpen,
  FolderPlus,
  Github,
  MessageSquare,
  RefreshCw,
  Sparkles,
  Trash2,
} from "lucide-react";
import { EmptyState } from "../../components/EmptyState";
import type {
  DiscoveredAgentSkill,
  LibraryAgentInfo,
  LibraryProjectSummary,
  SkillSummary,
} from "../../types/domain";
import { AgentToggleBar } from "./AgentToggleBar";

interface Props {
  agents: LibraryAgentInfo[];
  skills: SkillSummary[];
  discovered: DiscoveredAgentSkill[];
  projects: LibraryProjectSummary[];
  scanningAgents: boolean;
  busyId: string | null;
  adoptingNames: Set<string>;
  onImportLocal: () => void;
  onImportGithub: () => void;
  onOpenSkillFolder: (path: string) => void;
  onToggleEnabled: (skill: SkillSummary) => void;
  onSetAgents: (skill: SkillSummary, nextAgents: string[]) => void;
  onUpdateNote: (skillId: string, note: string | null) => Promise<void>;
  onDeleteSkill: (skill: SkillSummary) => void;
  onRescanAgents: () => void;
  onAdoptSkills: (names: string[]) => void;
  onAddProject: () => void;
  onRemoveProject: (proj: LibraryProjectSummary) => void;
  onSetProjectSkill: (
    projectId: string,
    skillId: string,
    agents: string[],
  ) => void;
}

function sourceBadgeLabel(sourceType: string): string {
  switch (sourceType) {
    case "github":
      return "GitHub";
    case "adopted":
      return "已接管";
    case "magpie":
      return "Magpie";
    default:
      return "本地";
  }
}

export function SkillsTab({
  agents,
  skills,
  discovered,
  projects,
  scanningAgents,
  busyId,
  adoptingNames,
  onImportLocal,
  onImportGithub,
  onOpenSkillFolder,
  onToggleEnabled,
  onSetAgents,
  onUpdateNote,
  onDeleteSkill,
  onRescanAgents,
  onAdoptSkills,
  onAddProject,
  onRemoveProject,
  onSetProjectSkill,
}: Props) {
  const [innerTab, setInnerTab] = useState<"library" | "agent">("library");
  const [sortAsc, setSortAsc] = useState(true);
  const [showDisabled, setShowDisabled] = useState(false);
  const [editingNoteId, setEditingNoteId] = useState<string | null>(null);
  const [noteDraft, setNoteDraft] = useState("");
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

  const sortedSkills = useMemo(() => {
    const copy = [...skills];
    copy.sort((a, b) => {
      const cmp = a.name.toLowerCase().localeCompare(b.name.toLowerCase());
      return sortAsc ? cmp : -cmp;
    });
    return copy;
  }, [skills, sortAsc]);

  const enabledSkills = sortedSkills.filter((s) => s.enabled);
  const disabledSkills = sortedSkills.filter((s) => !s.enabled);

  const projectSkillsHint = useMemo(() => {
    return Array.from(new Set(agents.map((a) => a.projectSkillsRel))).join("、");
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

  const renderSkillRow = (s: SkillSummary) => {
    const isBusy = busyId === s.id;
    const isEditingNote = editingNoteId === s.id;
    const confirmingDelete = confirmDeleteKey === `skill:${s.id}`;
    const dotClass = !s.enabled
      ? "dot-idle"
      : s.agents.length > 0
        ? "dot-live"
        : "dot-idle";

    return (
      <div
        key={s.id}
        className={`mg-row transition-opacity ${s.enabled ? "" : "opacity-55"}`}
      >
        <div className="mg-row-head px-4 py-3 space-y-2 text-xs">
          <div className="flex items-center justify-between gap-3">
            <div className="flex items-center gap-2.5 min-w-0 flex-1">
              <span className={dotClass} />
              <span className="text-sm font-medium truncate">{s.name}</span>
              <span className="shrink-0" style={{ color: "var(--muted)" }}>
                {sourceBadgeLabel(s.sourceType)}
              </span>
              {s.note && !isEditingNote && (
                <span
                  className="truncate hidden sm:inline"
                  style={{ color: "var(--placeholder)" }}
                >
                  · {s.note}
                </span>
              )}
            </div>

            <div className="flex items-center gap-1 shrink-0">
              <button
                type="button"
                className="mg-icon-btn"
                title="打开技能目录"
                onClick={() => onOpenSkillFolder(s.storagePath)}
              >
                <FolderOpen size={13} />
              </button>
              <button
                type="button"
                className="mg-icon-btn"
                title="编辑备注"
                onClick={() => {
                  if (isEditingNote) {
                    setEditingNoteId(null);
                  } else {
                    setEditingNoteId(s.id);
                    setNoteDraft(s.note ?? "");
                  }
                }}
              >
                <MessageSquare size={13} />
              </button>
              {confirmingDelete ? (
                <button
                  type="button"
                  disabled={isBusy}
                  className="mg-pill mg-pill-danger"
                  style={{ height: 24, padding: "0 8px", fontSize: 11 }}
                  onClick={() => {
                    setConfirmDeleteKey(null);
                    onDeleteSkill(s);
                  }}
                >
                  确认删除
                </button>
              ) : (
                <button
                  type="button"
                  disabled={isBusy}
                  className="mg-icon-btn"
                  title="删除技能"
                  onClick={() => setConfirmDeleteKey(`skill:${s.id}`)}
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
                title={s.enabled ? "关闭技能" : "启用技能"}
                onClick={() => onToggleEnabled(s)}
              />
            </div>
          </div>

          <div className="pl-[17px] flex flex-wrap items-center justify-between gap-2">
            <span
              className="truncate max-w-[340px]"
              style={{ color: "var(--muted)" }}
              title={s.description ?? undefined}
            >
              {s.description ?? "SKILL.md 技能包"}
            </span>
            <AgentToggleBar
              agents={agents}
              selected={s.agents}
              disabled={isBusy || !s.enabled}
              kind="skill"
              onChange={(next) => onSetAgents(s, next)}
            />
          </div>
        </div>

        {isEditingNote && (
          <div className="mg-drawer px-4 py-2.5 flex items-center gap-2 text-xs">
            <input
              value={noteDraft}
              onChange={(e) => setNoteDraft(e.target.value)}
              placeholder="输入个人备注（仅保存在 Switchyard，不写入技能目录）"
              className="mg-input flex-1 px-2.5 py-1.5"
            />
            <button
              type="button"
              className="mg-pill"
              onClick={() => setEditingNoteId(null)}
            >
              取消
            </button>
            <button
              type="button"
              className="mg-pill mg-pill-primary"
              onClick={async () => {
                await onUpdateNote(s.id, noteDraft.trim() || null);
                setEditingNoteId(null);
              }}
            >
              保存
            </button>
          </div>
        )}
      </div>
    );
  };

  return (
    <div className="space-y-4">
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
              资源库 ({skills.length})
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
                  Antigravity 自动以带校验实拷贝同步，避开软链限制
                </span>
                {skills.length > 1 && (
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
                      onAdoptSkills(Array.from(selectedDiscovered));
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
          skills.length === 0 ? (
            <div className="mg-group">
              <EmptyState
                compact
                icon={<Sparkles size={16} />}
                title="还没有技能"
                description="可从本地目录或 GitHub 仓库导入 SKILL.md，或切换到「Agent 中已有」接管现有技能。"
                action={
                  <>
                    <button
                      type="button"
                      className="mg-pill"
                      onClick={onImportLocal}
                    >
                      <FolderOpen size={13} />
                      本地导入
                    </button>
                    <button
                      type="button"
                      className="mg-pill"
                      onClick={onImportGithub}
                    >
                      <Github size={13} />
                      GitHub 导入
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
              {enabledSkills.length > 0 && (
                <div className="mg-group">
                  {enabledSkills.map(renderSkillRow)}
                </div>
              )}

              {disabledSkills.length > 0 && (
                <div className="space-y-2">
                  <button
                    type="button"
                    className="px-1 inline-flex items-center gap-1 text-xs bg-transparent border-0 cursor-pointer"
                    style={{ color: "var(--muted)" }}
                    onClick={() => setShowDisabled((v) => !v)}
                  >
                    <span>已关闭 ({disabledSkills.length})</span>
                    {showDisabled ? (
                      <ChevronDown size={13} />
                    ) : (
                      <ChevronRight size={13} />
                    )}
                  </button>
                  {showDisabled && (
                    <div className="mg-group">
                      {disabledSkills.map(renderSkillRow)}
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
              icon={<FolderOpen size={16} />}
              title="没有待接管的技能"
              description="当前已检测到的本机 Agent 技能目录中，所有技能均已纳入资源库或为空。"
            />
          </div>
        ) : (
          <div className="mg-group">
            {unmanagedDiscovered.map((item) => {
              const checked = selectedDiscovered.has(item.name);
              const adopting = adoptingNames.has(item.name);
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
                      {item.description && (
                        <div
                          className="truncate mt-0.5"
                          style={{ color: "var(--muted)" }}
                        >
                          {item.description}
                        </div>
                      )}
                    </div>
                  </div>
                  <button
                    type="button"
                    disabled={adopting}
                    className="mg-pill shrink-0"
                    onClick={() => onAdoptSkills([item.name])}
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

      {/* Project-level Skills */}
      {innerTab === "library" && (
        <div className="space-y-2">
          <div className="px-1 flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-2 min-w-0">
              <span className="section-label shrink-0">项目技能</span>
              <span
                className="text-[11px] font-mono-num truncate hidden sm:inline"
                style={{ color: "var(--placeholder)" }}
                title={`写入项目的 ${projectSkillsHint}`}
              >
                {projectSkillsHint}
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
                const boundCount = Object.keys(proj.skillBindings).length;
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
                              {boundCount} 个技能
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
                          title="移除项目"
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
                        {enabledSkills.length === 0 ? (
                          <div style={{ color: "var(--muted)" }}>
                            请先在上方资源库导入并启用至少一个技能。
                          </div>
                        ) : (
                          enabledSkills.map((skl) => (
                            <div
                              key={skl.id}
                              className="flex flex-wrap items-center justify-between gap-2"
                            >
                              <div className="min-w-0 flex items-center gap-2">
                                <span className="font-medium">{skl.name}</span>
                                {skl.description && (
                                  <span
                                    className="truncate max-w-[240px]"
                                    style={{ color: "var(--muted)" }}
                                  >
                                    {skl.description}
                                  </span>
                                )}
                              </div>
                              <AgentToggleBar
                                agents={agents}
                                selected={proj.skillBindings[skl.id] ?? []}
                                kind="skill"
                                showAllButton={false}
                                onChange={(next) =>
                                  onSetProjectSkill(proj.id, skl.id, next)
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
