import { useEffect, useState } from "react";
import { Check, FolderOpen, Github, Search, X } from "lucide-react";
import { api } from "../../lib/api";
import type {
  LibraryAgentInfo,
  LibraryMutationResult,
  SkillImportPreview,
} from "../../types/domain";

interface Props {
  open: boolean;
  initialMode: "local" | "github";
  agents: LibraryAgentInfo[];
  onClose: () => void;
  onImported: (res: LibraryMutationResult) => void;
  onNotify: (msg: string) => void;
}

export function ImportSkillModal({
  open,
  initialMode,
  agents,
  onClose,
  onImported,
  onNotify,
}: Props) {
  const [mode, setMode] = useState<"local" | "github">(initialMode);
  const [inputVal, setInputVal] = useState("");
  const [scanning, setScanning] = useState(false);
  const [importing, setImporting] = useState(false);
  const [preview, setPreview] = useState<SkillImportPreview | null>(null);
  const [selectedRels, setSelectedRels] = useState<Set<string>>(new Set());
  const [targetAgents, setTargetAgents] = useState<string[]>([]);

  useEffect(() => {
    if (!open) return;
    setMode(initialMode);
    setInputVal("");
    setPreview(null);
    setSelectedRels(new Set());
    setTargetAgents(agents.filter((a) => a.primary).map((a) => a.id));
  }, [open, initialMode, agents]);

  if (!open) return null;

  const handleBrowseLocal = async () => {
    try {
      const picked = await api.pickDirectory("选择技能目录或包含多个技能的文件夹");
      if (picked) {
        setInputVal(picked);
        setPreview(null);
      }
    } catch (err) {
      onNotify(String(err));
    }
  };

  const handleScan = async () => {
    const trimmed = inputVal.trim();
    if (!trimmed) {
      onNotify(
        mode === "local" ? "请先输入或选择本地目录" : "请先输入 GitHub 仓库地址",
      );
      return;
    }
    setScanning(true);
    try {
      const res =
        mode === "local"
          ? await api.previewLocalSkillSource(trimmed)
          : await api.previewGithubSkillSource(trimmed);
      setPreview(res);
      setSelectedRels(new Set(res.candidates.map((c) => c.relativePath)));
      if (res.candidates.length === 0) {
        onNotify("未发现包含 SKILL.md 的技能目录");
      }
    } catch (err) {
      setPreview(null);
      onNotify(String(err));
    } finally {
      setScanning(false);
    }
  };

  const toggleRel = (rel: string) => {
    setSelectedRels((prev) => {
      const next = new Set(prev);
      if (next.has(rel)) next.delete(rel);
      else next.add(rel);
      return next;
    });
  };

  const toggleAgent = (id: string) => {
    setTargetAgents((prev) =>
      prev.includes(id) ? prev.filter((a) => a !== id) : [...prev, id],
    );
  };

  const handleCommit = async () => {
    if (!preview || selectedRels.size === 0) return;
    setImporting(true);
    try {
      const rels = Array.from(selectedRels);
      const res =
        mode === "local"
          ? await api.importSkillsFromLocal(
              inputVal.trim(),
              rels,
              targetAgents,
            )
          : await api.importSkillsFromGithub(
              inputVal.trim(),
              rels,
              targetAgents,
            );
      onImported(res);
      onClose();
    } catch (err) {
      onNotify(String(err));
    } finally {
      setImporting(false);
    }
  };

  return (
    <div className="fixed inset-0 z-50 mg-backdrop flex items-center justify-center p-4">
      <div className="mg-sheet w-full max-w-[540px] max-h-[86vh] flex flex-col overflow-hidden">
        <div
          className="px-5 py-3.5 flex items-center justify-between gap-2 shrink-0"
          style={{ borderBottom: "1px solid var(--line-2)" }}
        >
          <div className="flex items-center gap-2">
            <span className="text-sm font-semibold">导入技能到资源库</span>
            <div className="flex items-center gap-1">
              <button
                type="button"
                className={`mg-pill ${mode === "local" ? "mg-pill-primary" : ""}`}
                style={{ height: 22, padding: "0 8px", fontSize: 11 }}
                onClick={() => {
                  setMode("local");
                  setPreview(null);
                }}
              >
                <FolderOpen size={11} />
                本地目录
              </button>
              <button
                type="button"
                className={`mg-pill ${mode === "github" ? "mg-pill-primary" : ""}`}
                style={{ height: 22, padding: "0 8px", fontSize: 11 }}
                onClick={() => {
                  setMode("github");
                  setPreview(null);
                }}
              >
                <Github size={11} />
                GitHub 仓库
              </button>
            </div>
          </div>
          <button
            type="button"
            className="mg-icon-btn"
            onClick={onClose}
            aria-label="关闭"
          >
            <X size={15} />
          </button>
        </div>

        <div className="p-5 overflow-y-auto space-y-4 text-xs">
          <div className="space-y-2">
            <div className="flex items-center gap-2">
              <input
                value={inputVal}
                onChange={(e) => {
                  setInputVal(e.target.value);
                  setPreview(null);
                }}
                placeholder={
                  mode === "local"
                    ? "输入包含 SKILL.md 的目录或技能集合目录路径"
                    : "https://github.com/owner/repo 或 owner/repo/path"
                }
                className="mg-input flex-1 min-w-0 px-3 py-2 font-mono-num"
              />
              {mode === "local" && (
                <button
                  type="button"
                  className="mg-pill shrink-0"
                  onClick={() => void handleBrowseLocal()}
                >
                  <FolderOpen size={13} />
                  选择
                </button>
              )}
              <button
                type="button"
                disabled={scanning || !inputVal.trim()}
                className="mg-pill mg-pill-primary shrink-0 px-3.5"
                onClick={() => void handleScan()}
              >
                <Search size={13} />
                {scanning ? "扫描中…" : "扫描"}
              </button>
            </div>
            <p className="m-0" style={{ color: "var(--muted)" }}>
              {mode === "local"
                ? "支持单个技能目录（直接包含 SKILL.md）或存放多个技能的父目录，导入时会完整复制到 Switchyard 资源库中。"
                : "支持仓库根地址、/tree/branch/subdir 子路径或 owner/repo 简写；将自动递归发现 SKILL.md。"}
            </p>
          </div>

          {preview && (
            <div className="space-y-3">
              <div className="flex items-center justify-between">
                <span style={{ color: "var(--muted)" }}>
                  发现 <strong>{preview.candidates.length}</strong> 个技能
                  {preview.resolvedRef ? ` · ref ${preview.resolvedRef}` : ""}
                </span>
                {preview.candidates.length > 1 && (
                  <button
                    type="button"
                    className="mg-pill"
                    style={{ height: 22, padding: "0 8px", fontSize: 11 }}
                    onClick={() =>
                      setSelectedRels(
                        selectedRels.size === preview.candidates.length
                          ? new Set()
                          : new Set(
                              preview.candidates.map((c) => c.relativePath),
                            ),
                      )
                    }
                  >
                    {selectedRels.size === preview.candidates.length
                      ? "取消全选"
                      : "全选"}
                  </button>
                )}
              </div>

              {preview.candidates.length === 0 ? (
                <div
                  className="mg-group p-6 text-center"
                  style={{ color: "var(--muted)" }}
                >
                  未在该位置发现有效的 SKILL.md
                </div>
              ) : (
                <div className="mg-group max-h-[220px] overflow-y-auto">
                  {preview.candidates.map((c) => {
                    const checked = selectedRels.has(c.relativePath);
                    return (
                      <button
                        key={c.relativePath}
                        type="button"
                        onClick={() => toggleRel(c.relativePath)}
                        className="mg-row w-full text-left px-3.5 py-2.5 flex items-start gap-2.5 mg-row-head cursor-pointer bg-transparent border-0"
                      >
                        <span
                          className="mt-0.5 w-4 h-4 rounded flex items-center justify-center shrink-0"
                          style={{
                            background: checked ? "var(--fg)" : "var(--card-2)",
                            color: checked ? "var(--bg)" : "transparent",
                            border: "1px solid var(--line)",
                          }}
                        >
                          <Check size={11} />
                        </span>
                        <div className="min-w-0 flex-1">
                          <div className="flex items-center gap-1.5">
                            <span className="font-medium truncate">
                              {c.name}
                            </span>
                            {c.alreadyExists && (
                              <span
                                className="px-1.5 py-0.5 rounded text-[10px]"
                                style={{
                                  background: "var(--amber-soft)",
                                  color: "var(--amber)",
                                }}
                              >
                                已存在·将更新
                              </span>
                            )}
                          </div>
                          {c.description && (
                            <div
                              className="truncate mt-0.5"
                              style={{ color: "var(--muted)" }}
                            >
                              {c.description}
                            </div>
                          )}
                        </div>
                      </button>
                    );
                  })}
                </div>
              )}

              {preview.candidates.length > 0 && (
                <div className="space-y-1.5">
                  <span style={{ color: "var(--muted)" }}>
                    导入后立即开启的 Agent
                  </span>
                  <div className="flex flex-wrap gap-1.5">
                    {agents.map((agent) => {
                      const on = targetAgents.includes(agent.id);
                      return (
                        <button
                          key={agent.id}
                          type="button"
                          className="inline-flex items-center gap-1.5 px-2.5 h-[24px] rounded-full text-[11.5px] font-medium transition-colors cursor-pointer"
                          style={{
                            background: on ? "var(--card-2)" : "transparent",
                            border: on
                              ? "1px solid var(--line)"
                              : "1px solid var(--line-2)",
                            color: on ? "var(--fg)" : "var(--muted)",
                          }}
                          onClick={() => toggleAgent(agent.id)}
                        >
                          <span
                            className="w-1.5 h-1.5 rounded-full shrink-0"
                            style={{
                              background: on
                                ? "var(--green)"
                                : "color-mix(in srgb, var(--fg) 18%, transparent)",
                            }}
                          />
                          <span>{agent.name}</span>
                        </button>
                      );
                    })}
                  </div>
                </div>
              )}
            </div>
          )}
        </div>

        <div
          className="px-5 py-3 flex items-center justify-end gap-2 shrink-0"
          style={{ borderTop: "1px solid var(--line-2)" }}
        >
          <button type="button" className="mg-pill" onClick={onClose}>
            取消
          </button>
          <button
            type="button"
            disabled={importing || !preview || selectedRels.size === 0}
            className="mg-pill mg-pill-primary px-4"
            onClick={() => void handleCommit()}
          >
            {importing
              ? "导入并同步…"
              : `导入选中 (${selectedRels.size})`}
          </button>
        </div>
      </div>
    </div>
  );
}
