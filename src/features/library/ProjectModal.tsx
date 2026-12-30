import { useEffect, useState } from "react";
import { FolderOpen, X } from "lucide-react";
import { api } from "../../lib/api";

interface Props {
  open: boolean;
  onClose: () => void;
  onAdd: (rootPath: string, name?: string | null) => Promise<void>;
  onNotify: (msg: string) => void;
}

export function ProjectModal({ open, onClose, onAdd, onNotify }: Props) {
  const [rootPath, setRootPath] = useState("");
  const [name, setName] = useState("");
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    if (!open) return;
    setRootPath("");
    setName("");
  }, [open]);

  if (!open) return null;

  const handlePick = async () => {
    try {
      const picked = await api.pickDirectory("选择项目根目录");
      if (picked) {
        setRootPath(picked);
        if (!name.trim()) {
          const base = picked.split(/[\\/]/).filter(Boolean).pop();
          if (base) setName(base);
        }
      }
    } catch (err) {
      onNotify(String(err));
    }
  };

  const handleSubmit = async () => {
    if (!rootPath.trim()) return;
    setSaving(true);
    try {
      await onAdd(rootPath.trim(), name.trim() || null);
      onClose();
    } catch (err) {
      onNotify(String(err));
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="fixed inset-0 z-50 mg-backdrop flex items-center justify-center p-4">
      <div className="mg-sheet w-full max-w-[460px] overflow-hidden">
        <div
          className="px-5 py-3.5 flex items-center justify-between"
          style={{ borderBottom: "1px solid var(--line-2)" }}
        >
          <span className="text-sm font-semibold">添加项目目录</span>
          <button
            type="button"
            className="mg-icon-btn"
            onClick={onClose}
            aria-label="关闭"
          >
            <X size={15} />
          </button>
        </div>

        <div className="p-5 space-y-3 text-xs">
          <div className="space-y-1">
            <span style={{ color: "var(--muted)" }}>项目根目录 *</span>
            <div className="flex items-center gap-2">
              <input
                value={rootPath}
                onChange={(e) => setRootPath(e.target.value)}
                placeholder="/path/to/your/project"
                className="mg-input flex-1 min-w-0 px-3 py-2 font-mono-num"
              />
              <button
                type="button"
                className="mg-pill shrink-0"
                onClick={() => void handlePick()}
              >
                <FolderOpen size={13} />
                选择
              </button>
            </div>
          </div>

          <label className="space-y-1 block">
            <span style={{ color: "var(--muted)" }}>项目名称（可选）</span>
            <input
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="默认使用目录名"
              className="mg-input w-full px-3 py-2"
            />
          </label>

          <p className="m-0" style={{ color: "var(--muted)" }}>
            为该项目勾选 MCP 或技能后，Switchyard 会按各 Agent 规范写入项目的{" "}
            <code>.codex/config.toml</code>、
            <code>.agents/mcp_config.json</code>、
            <code>.agents/skills</code> 等文件，其余内容保持不变。
          </p>
        </div>

        <div
          className="px-5 py-3 flex items-center justify-end gap-2"
          style={{ borderTop: "1px solid var(--line-2)" }}
        >
          <button type="button" className="mg-pill" onClick={onClose}>
            取消
          </button>
          <button
            type="button"
            disabled={saving || !rootPath.trim()}
            className="mg-pill mg-pill-primary px-4"
            onClick={() => void handleSubmit()}
          >
            {saving ? "添加中…" : "确认添加"}
          </button>
        </div>
      </div>
    </div>
  );
}
