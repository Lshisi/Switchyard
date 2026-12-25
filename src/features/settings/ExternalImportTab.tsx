import { useEffect, useState } from "react";
import { Download, Search } from "lucide-react";
import { api } from "../../lib/api";
import type { ImportPreview } from "../../types/domain";

interface Props {
  onRefreshAll: () => void;
  onNotify: (msg: string) => void;
}

export function ExternalImportTab({ onRefreshAll, onNotify }: Props) {
  const [importSource, setImportSource] = useState<"magpie" | "cockpit_tools">(
    "magpie",
  );
  const [importPath, setImportPath] = useState("");
  const [preview, setPreview] = useState<ImportPreview | null>(null);
  const [importing, setImporting] = useState(false);

  const handleSuggestPath = async (src: "magpie" | "cockpit_tools") => {
    setImportSource(src);
    setPreview(null);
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

  const handlePreviewImport = async () => {
    let targetPath = importPath.trim();
    if (!targetPath) {
      targetPath = await api.suggestImportDir(importSource);
      setImportPath(targetPath);
    }
    setImporting(true);
    try {
      const res = await api.previewExternalImport(importSource, targetPath);
      setPreview(res);
      onNotify(
        `扫描完成：新增 ${res.addCount}、更新 ${res.updateCount}、跳过 ${res.skipCount}、无法读取 ${res.unreadableCount}`,
      );
    } catch (err) {
      setPreview(null);
      onNotify(String(err));
    } finally {
      setImporting(false);
    }
  };

  const handleCommitImport = async () => {
    if (!preview) return;
    setImporting(true);
    try {
      const res = await api.commitExternalImport(
        importSource,
        preview.sourceDir,
      );
      setPreview(null);
      onRefreshAll();
      onNotify(
        `导入完成：${res.importedAccounts} 账号、${res.importedProviders} 中转站、${res.importedModels} 模型`,
      );
    } catch (err) {
      onNotify(String(err));
    } finally {
      setImporting(false);
    }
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
            disabled={importing}
            className="mg-pill mg-pill-primary px-3.5 shrink-0"
            onClick={handlePreviewImport}
          >
            <Search size={13} />
            {importing ? "扫描中…" : "扫描预览"}
          </button>
        </div>
        <p className="m-0" style={{ color: "var(--muted)" }}>
          仅只读扫描你指定的路径，预览 新增 / 更新 / 跳过 / 无法读取 清单并按唯一身份去重，绝不上传任何本地数据。
        </p>
      </div>

      {preview && (
        <div className="mg-group">
          <div
            className="px-4 py-2.5 flex flex-wrap items-center justify-between gap-2"
            style={{ borderBottom: "1px solid var(--line-2)" }}
          >
            <span>
              预览结果：新增 <strong>{preview.addCount}</strong> · 更新{" "}
              <strong>{preview.updateCount}</strong> · 跳过{" "}
              <strong>{preview.skipCount}</strong> · 无法读取{" "}
              <strong>{preview.unreadableCount}</strong>
            </span>
            <button
              type="button"
              disabled={
                importing || (preview.addCount === 0 && preview.updateCount === 0)
              }
              className="mg-pill mg-pill-primary px-3.5"
              onClick={handleCommitImport}
            >
              <Download size={13} />
              确认导入
            </button>
          </div>
          {preview.items.length === 0 ? (
            <div
              className="px-4 py-6 text-center"
              style={{ color: "var(--muted)" }}
            >
              该目录下未发现可识别的账号或供应商数据
            </div>
          ) : (
            preview.items.map((item, idx) => (
              <div
                key={`${item.kind}-${item.name}-${idx}`}
                className="mg-row px-4 py-2.5 flex items-center justify-between gap-3"
              >
                <div className="min-w-0">
                  <div className="flex items-center gap-1.5 min-w-0">
                    <span
                      className="shrink-0 px-1.5 py-0.5 rounded text-[10px]"
                      style={{
                        background: "var(--pill)",
                        color: "var(--muted)",
                      }}
                    >
                      {item.kind === "provider"
                        ? "中转站"
                        : item.kind === "unreadable"
                          ? "受加密保护"
                          : item.platform === "codex"
                            ? "Codex"
                            : "Antigravity"}
                    </span>
                    <span className="font-medium truncate">{item.name}</span>
                  </div>
                  <div
                    className="truncate mt-0.5"
                    style={{ color: "var(--muted)" }}
                  >
                    {item.detail}
                  </div>
                </div>
                <span
                  className="shrink-0 px-2 py-0.5 rounded-md"
                  style={{
                    background: "var(--pill)",
                    color:
                      item.action === "unreadable"
                        ? "var(--amber)"
                        : item.action === "add"
                          ? "var(--green)"
                          : "var(--muted)",
                  }}
                >
                  {item.action === "add"
                    ? "新增"
                    : item.action === "update"
                      ? "更新"
                      : item.action === "skip"
                        ? "跳过"
                        : "无法读取"}
                </span>
              </div>
            ))
          )}
        </div>
      )}
    </div>
  );
}
