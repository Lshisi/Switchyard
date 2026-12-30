import { useEffect, useMemo, useState } from "react";
import { Check, Download, RefreshCw, Search } from "lucide-react";
import { SegmentedControl } from "../../components/SegmentedControl";
import { api } from "../../lib/api";
import type {
  ImportCommitResult,
  ImportPreview,
  ImportPreviewItem,
} from "../../types/domain";

interface Props {
  onRefreshAll: () => void;
  onNotify: (msg: string) => void;
}

type CategoryFilter =
  | "all"
  | "provider"
  | "account"
  | "mcp"
  | "skill"
  | "unreadable";

const CATEGORY_ORDER: Exclude<CategoryFilter, "all">[] = [
  "provider",
  "account",
  "mcp",
  "skill",
  "unreadable",
];

const CATEGORY_LABELS: Record<Exclude<CategoryFilter, "all">, string> = {
  provider: "中转站",
  account: "官方账号",
  mcp: "MCP 服务器",
  skill: "技能",
  unreadable: "无法读取",
};

function isActionable(item: ImportPreviewItem): boolean {
  return item.action === "add" || item.action === "update";
}

function formatImportToast(res: ImportCommitResult): string {
  const parts = [
    res.importedAccounts ? `${res.importedAccounts} 账号` : null,
    res.importedProviders ? `${res.importedProviders} 中转站` : null,
    res.importedModels ? `${res.importedModels} 模型` : null,
    res.importedMcpServers ? `${res.importedMcpServers} MCP` : null,
    res.importedSkills ? `${res.importedSkills} 技能` : null,
  ].filter(Boolean);
  return parts.length > 0 ? `导入完成：${parts.join("、")}` : "没有可写入的新条目";
}

export function ExternalImportTab({ onRefreshAll, onNotify }: Props) {
  const [importSource, setImportSource] = useState<"magpie" | "cockpit_tools">(
    "magpie",
  );
  const [importPath, setImportPath] = useState("");
  const [preview, setPreview] = useState<ImportPreview | null>(null);
  const [scanning, setScanning] = useState(false);
  const [importingAll, setImportingAll] = useState(false);
  const [importingKey, setImportingKey] = useState<string | null>(null);
  const [category, setCategory] = useState<CategoryFilter>("all");
  const [hideSkipped, setHideSkipped] = useState(false);
  const [selectedKeys, setSelectedKeys] = useState<Set<string>>(
    () => new Set(),
  );

  const handleSuggestPath = async (src: "magpie" | "cockpit_tools") => {
    setImportSource(src);
    setPreview(null);
    setCategory("all");
    setSelectedKeys(new Set());
    try {
      const dir = await api.suggestImportDir(src);
      setImportPath(dir);
    } catch {
      // ignore
    }
  };

  useEffect(() => {
    void handleSuggestPath("magpie");
  }, []);

  const syncPreviewSelection = (res: ImportPreview) => {
    setPreview(res);
    setSelectedKeys(
      new Set(res.items.filter(isActionable).map((i) => i.itemKey)),
    );
  };

  const handlePreviewImport = async (silent = false) => {
    let targetPath = importPath.trim();
    if (!targetPath) {
      targetPath = await api.suggestImportDir(importSource);
      setImportPath(targetPath);
    }
    setScanning(true);
    try {
      const res = await api.previewExternalImport(importSource, targetPath);
      syncPreviewSelection(res);
      if (!silent) {
        onNotify(
          `扫描完成：新增 ${res.addCount}、更新 ${res.updateCount}、跳过 ${res.skipCount}、无法读取 ${res.unreadableCount}`,
        );
      }
    } catch (err) {
      if (!silent) {
        setPreview(null);
        onNotify(String(err));
      }
    } finally {
      setScanning(false);
    }
  };

  const handleImportSingle = async (item: ImportPreviewItem) => {
    if (!preview || !isActionable(item)) return;
    setImportingKey(item.itemKey);
    try {
      const res = await api.commitExternalImport(
        importSource,
        preview.sourceDir,
        [item.itemKey],
      );
      onRefreshAll();
      onNotify(`${item.name} · ${formatImportToast(res)}`);
      await handlePreviewImport(true);
    } catch (err) {
      onNotify(String(err));
    } finally {
      setImportingKey(null);
    }
  };

  const handleImportSelected = async (keys: string[]) => {
    if (!preview || keys.length === 0) return;
    setImportingAll(true);
    try {
      const res = await api.commitExternalImport(
        importSource,
        preview.sourceDir,
        keys,
      );
      onRefreshAll();
      onNotify(formatImportToast(res));
      await handlePreviewImport(true);
    } catch (err) {
      onNotify(String(err));
    } finally {
      setImportingAll(false);
    }
  };

  const categoryCounts = useMemo(() => {
    const counts: Record<Exclude<CategoryFilter, "all">, number> = {
      provider: 0,
      account: 0,
      mcp: 0,
      skill: 0,
      unreadable: 0,
    };
    if (!preview) return counts;
    for (const item of preview.items) {
      if (item.kind in counts) {
        counts[item.kind as Exclude<CategoryFilter, "all">] += 1;
      }
    }
    return counts;
  }, [preview]);

  const categoryOptions = useMemo(() => {
    if (!preview) return [];
    const opts: Array<{ value: CategoryFilter; label: string; count: number }> =
      [{ value: "all", label: "全部", count: preview.items.length }];
    for (const k of CATEGORY_ORDER) {
      if (categoryCounts[k] > 0) {
        opts.push({
          value: k,
          label:
            k === "provider"
              ? "中转站"
              : k === "account"
                ? "账号"
                : k === "mcp"
                  ? "MCP"
                  : k === "skill"
                    ? "技能"
                    : "异常",
          count: categoryCounts[k],
        });
      }
    }
    return opts;
  }, [preview, categoryCounts]);

  const visibleItems = useMemo(() => {
    if (!preview) return [];
    return preview.items.filter((item) => {
      if (category !== "all" && item.kind !== category) return false;
      if (hideSkipped && item.action === "skip") return false;
      return true;
    });
  }, [preview, category, hideSkipped]);

  const visibleActionableKeys = useMemo(
    () => visibleItems.filter(isActionable).map((i) => i.itemKey),
    [visibleItems],
  );

  const selectedVisibleKeys = useMemo(
    () => visibleActionableKeys.filter((k) => selectedKeys.has(k)),
    [visibleActionableKeys, selectedKeys],
  );

  const allVisibleSelected =
    visibleActionableKeys.length > 0 &&
    selectedVisibleKeys.length === visibleActionableKeys.length;

  const toggleSelectKey = (key: string) => {
    setSelectedKeys((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };

  const toggleSelectVisible = () => {
    setSelectedKeys((prev) => {
      const next = new Set(prev);
      if (allVisibleSelected) {
        for (const k of visibleActionableKeys) next.delete(k);
      } else {
        for (const k of visibleActionableKeys) next.add(k);
      }
      return next;
    });
  };

  const groupedSections = useMemo(() => {
    const groups: Array<{
      kind: Exclude<CategoryFilter, "all">;
      label: string;
      items: ImportPreviewItem[];
    }> = [];
    for (const kind of CATEGORY_ORDER) {
      const list = visibleItems.filter((i) => i.kind === kind);
      if (list.length > 0) {
        groups.push({ kind, label: CATEGORY_LABELS[kind], items: list });
      }
    }
    return groups;
  }, [visibleItems]);

  const renderItemRow = (item: ImportPreviewItem) => {
    const actionable = isActionable(item);
    const checked = selectedKeys.has(item.itemKey);
    const busy = importingKey === item.itemKey || importingAll;

    return (
      <div
        key={item.itemKey}
        className={`mg-row px-4 py-2.5 flex items-center justify-between gap-3 ${
          item.action === "skip" ? "opacity-60" : ""
        }`}
      >
        <div className="flex items-center gap-2.5 min-w-0 flex-1">
          {actionable ? (
            <button
              type="button"
              role="checkbox"
              aria-checked={checked}
              disabled={busy}
              onClick={() => toggleSelectKey(item.itemKey)}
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
          ) : (
            <span
              className={
                item.action === "unreadable" ? "dot-warn" : "dot-idle"
              }
            />
          )}
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-2 min-w-0">
              <span className="text-sm font-medium truncate">{item.name}</span>
              {item.kind === "account" && (
                <span className="shrink-0" style={{ color: "var(--muted)" }}>
                  {item.platform === "codex" ? "Codex" : "Antigravity"}
                </span>
              )}
            </div>
            <div
              className="truncate mt-0.5 font-mono-num"
              style={{ color: "var(--muted)" }}
            >
              {item.detail}
            </div>
          </div>
        </div>

        <div className="flex items-center gap-2 shrink-0">
          {actionable ? (
            <button
              type="button"
              disabled={busy}
              className="mg-pill"
              onClick={() => void handleImportSingle(item)}
            >
              {importingKey === item.itemKey ? (
                <RefreshCw size={11} className="animate-spin" />
              ) : (
                <Download size={11} />
              )}
              {importingKey === item.itemKey
                ? "导入中…"
                : item.action === "update"
                  ? "更新"
                  : "导入"}
            </button>
          ) : (
            <span
              className="px-2 py-0.5 rounded-md"
              style={{
                background: "var(--pill)",
                color:
                  item.action === "unreadable"
                    ? "var(--amber)"
                    : "var(--muted)",
              }}
            >
              {item.action === "skip" ? "已存在" : "无法读取"}
            </span>
          )}
        </div>
      </div>
    );
  };

  return (
    <div className="space-y-3 text-xs">
      <div className="mg-group p-4 space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="text-sm font-medium">从外部工具预览导入</div>
          <div className="flex items-center gap-1.5">
            <button
              type="button"
              className={`mg-pill ${importSource === "magpie" ? "mg-pill-primary" : ""}`}
              onClick={() => void handleSuggestPath("magpie")}
            >
              Magpie
            </button>
            <button
              type="button"
              className={`mg-pill ${importSource === "cockpit_tools" ? "mg-pill-primary" : ""}`}
              onClick={() => void handleSuggestPath("cockpit_tools")}
            >
              Cockpit Tools
            </button>
          </div>
        </div>
        <div className="flex items-center gap-2">
          <input
            value={importPath}
            onChange={(e) => setImportPath(e.target.value)}
            placeholder="输入源应用数据目录或导出 JSON 文件路径"
            className="mg-input flex-1 min-w-0 px-3 py-2 font-mono-num"
          />
          <button
            type="button"
            disabled={scanning}
            className="mg-pill mg-pill-primary px-3.5 shrink-0"
            onClick={() => void handlePreviewImport(false)}
          >
            <Search size={13} />
            {scanning ? "扫描中…" : "扫描预览"}
          </button>
        </div>
        <p className="m-0" style={{ color: "var(--muted)" }}>
          仅只读扫描指定路径，按类别分组展示；可对单条直接点「导入」，或勾选后批量导入。
        </p>
      </div>

      {preview && (
        <div className="space-y-3">
          {/* Category filter & batch actions bar */}
          <div className="flex flex-wrap items-center justify-between gap-2">
            <SegmentedControl
              value={category}
              onChange={setCategory}
              options={categoryOptions}
            />
            <div className="flex flex-wrap items-center gap-1.5">
              {preview.skipCount > 0 && (
                <button
                  type="button"
                  className="mg-pill"
                  style={{
                    color: hideSkipped ? "var(--fg)" : "var(--muted)",
                    background: hideSkipped ? "var(--pill-hover)" : "var(--pill)",
                  }}
                  onClick={() => setHideSkipped((v) => !v)}
                >
                  {hideSkipped
                    ? `显示已存在 (${preview.skipCount})`
                    : `隐藏已存在 (${preview.skipCount})`}
                </button>
              )}
              {visibleActionableKeys.length > 0 && (
                <button
                  type="button"
                  className="mg-pill"
                  onClick={toggleSelectVisible}
                >
                  {allVisibleSelected ? "取消全选" : "全选当前"}
                </button>
              )}
              <button
                type="button"
                disabled={
                  importingAll ||
                  importingKey !== null ||
                  selectedVisibleKeys.length === 0
                }
                className="mg-pill mg-pill-primary px-3.5"
                onClick={() => void handleImportSelected(selectedVisibleKeys)}
              >
                <Download size={13} />
                {importingAll
                  ? "导入中…"
                  : `导入选中 (${selectedVisibleKeys.length})`}
              </button>
            </div>
          </div>

          {groupedSections.length === 0 ? (
            <div
              className="mg-group px-4 py-6 text-center"
              style={{ color: "var(--muted)" }}
            >
              当前筛选下没有可展示的条目
            </div>
          ) : (
            groupedSections.map((group) => (
              <div key={group.kind} className="space-y-1.5">
                <div className="px-1 flex items-center justify-between gap-2">
                  <span className="section-label">
                    {group.label} ({group.items.length})
                  </span>
                  {group.items.some(isActionable) && (
                    <span
                      className="text-[11px]"
                      style={{ color: "var(--placeholder)" }}
                    >
                      可单条导入，或勾选批量导入
                    </span>
                  )}
                </div>
                <div className="mg-group">
                  {group.items.map(renderItemRow)}
                </div>
              </div>
            ))
          )}
        </div>
      )}
    </div>
  );
}
