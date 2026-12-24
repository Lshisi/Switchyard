import { useEffect, useMemo, useState } from "react";
import { Activity, Check, Eye, EyeOff, Plus, RefreshCw, X } from "lucide-react";
import { api } from "../lib/api";
import type {
  ConnectivityTestResult,
  ModelCatalogEntry,
  ProviderSummary,
  SaveProviderResult,
} from "../types/domain";

interface Props {
  open: boolean;
  editing: ProviderSummary | null;
  existingModels: ModelCatalogEntry[];
  onClose: () => void;
  onSaved: (res: SaveProviderResult, isEdit: boolean) => void;
  onNotify: (msg: string) => void;
}

export function ProviderModal({
  open,
  editing,
  existingModels,
  onClose,
  onSaved,
  onNotify,
}: Props) {
  const [name, setName] = useState("");
  const [wireApi, setWireApi] = useState("responses");
  const [baseUrl, setBaseUrl] = useState("https://");
  const [apiKey, setApiKey] = useState("");
  const [showKey, setShowKey] = useState(false);

  const [availableModels, setAvailableModels] = useState<string[]>([]);
  const [selectedModels, setSelectedModels] = useState<string[]>([]);
  const [modelContextK, setModelContextK] = useState<Record<string, string>>({});
  const [modelQuery, setModelQuery] = useState("");
  const [customModel, setCustomModel] = useState("");

  const [fetching, setFetching] = useState(false);
  const [testing, setTesting] = useState(false);
  const [testResult, setTestResult] = useState<ConnectivityTestResult | null>(null);
  const [fetchError, setFetchError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  const officialContextBySlug = useMemo(() => {
    const map = new Map<string, number>();
    for (const m of existingModels) {
      if (m.sourceType === "official" && m.contextWindow && m.contextWindow > 0) {
        map.set(m.modelId.toLowerCase(), Math.round(m.contextWindow / 1000));
      }
    }
    return map;
  }, [existingModels]);

  useEffect(() => {
    if (!open) return;
    setShowKey(false);
    setModelQuery("");
    setCustomModel("");
    setFetchError(null);
    setTestResult(null);
    if (editing) {
      setName(editing.name);
      setWireApi(editing.wireApi);
      setBaseUrl(editing.baseUrl);
      setApiKey("");
      const ownedEntries = existingModels.filter(
        (m) => m.sourceType === "provider" && m.sourceId === editing.id,
      );
      const owned = ownedEntries.map((m) => m.modelId);
      const ctxMap: Record<string, string> = {};
      for (const m of ownedEntries) {
        if (m.contextWindow && m.contextWindow > 0) {
          ctxMap[m.modelId] = String(Math.round(m.contextWindow / 1000));
        } else {
          const inferred = officialContextBySlug.get(m.modelId.toLowerCase());
          if (inferred) ctxMap[m.modelId] = String(inferred);
        }
      }
      setAvailableModels(owned);
      setSelectedModels(owned);
      setModelContextK(ctxMap);
    } else {
      setName("");
      setWireApi("responses");
      setBaseUrl("https://");
      setApiKey("");
      setAvailableModels([]);
      setSelectedModels([]);
      setModelContextK({});
    }
  }, [open, editing, existingModels, officialContextBySlug]);

  const filteredModels = useMemo(() => {
    const q = modelQuery.trim().toLowerCase();
    if (!q) return availableModels;
    return availableModels.filter((m) => m.toLowerCase().includes(q));
  }, [availableModels, modelQuery]);

  if (!open) return null;

  const ensureInferredContext = (slugs: string[]) => {
    setModelContextK((prev) => {
      let changed = false;
      const next = { ...prev };
      for (const s of slugs) {
        if (next[s] === undefined) {
          const inferred = officialContextBySlug.get(s.toLowerCase());
          if (inferred) {
            next[s] = String(inferred);
            changed = true;
          }
        }
      }
      return changed ? next : prev;
    });
  };

  const toggleModel = (slug: string) => {
    setSelectedModels((prev) => {
      if (prev.includes(slug)) {
        return prev.filter((item) => item !== slug);
      }
      ensureInferredContext([slug]);
      return [...prev, slug];
    });
  };

  const handleAddCustomModel = () => {
    const clean = customModel.trim();
    if (!clean) return;
    setAvailableModels((prev) => (prev.includes(clean) ? prev : [clean, ...prev]));
    setSelectedModels((prev) => (prev.includes(clean) ? prev : [...prev, clean]));
    ensureInferredContext([clean]);
    setCustomModel("");
  };

  const handleTestConnectivity = async () => {
    const trimmedUrl = baseUrl.trim();
    if (!trimmedUrl.startsWith("http://") && !trimmedUrl.startsWith("https://")) {
      setFetchError("请先填写有效的 Base URL（以 http:// 或 https:// 开头）");
      return;
    }
    setTesting(true);
    setFetchError(null);
    try {
      const res = await api.probeProviderConnectivity(
        name.trim() || editing?.name || "中转站",
        trimmedUrl,
        apiKey.trim() || undefined,
        editing?.id,
      );
      setTestResult(res);
    } catch (err) {
      setFetchError(String(err));
    } finally {
      setTesting(false);
    }
  };

  const handleFetchModels = async () => {
    const trimmedUrl = baseUrl.trim();
    if (!trimmedUrl.startsWith("http://") && !trimmedUrl.startsWith("https://")) {
      setFetchError("请先填写有效的 Base URL（以 http:// 或 https:// 开头）");
      return;
    }
    setFetching(true);
    setFetchError(null);
    try {
      const fetched = await api.probeProviderModels(
        trimmedUrl,
        apiKey.trim() || undefined,
        editing?.id,
      );
      if (fetched.length === 0) {
        setFetchError("接口返回成功，但未包含任何模型条目，可下方手动添加");
        return;
      }
      setAvailableModels((prev) => {
        const merged = [...prev];
        for (const id of fetched) {
          if (!merged.includes(id)) merged.push(id);
        }
        return merged;
      });
      ensureInferredContext(fetched);
      // When adding a brand new provider (no selection yet), pre-select fetched models if <= 12
      setSelectedModels((prev) => {
        if (prev.length === 0 && fetched.length <= 12) {
          return fetched;
        }
        return prev;
      });
      onNotify(`已从供应商拉取 ${fetched.length} 个模型`);
    } catch (err) {
      setFetchError(String(err));
    } finally {
      setFetching(false);
    }
  };

  const handleSave = async () => {
    if (!name.trim()) {
      onNotify("请输入供应商名称");
      return;
    }
    if (!baseUrl.trim().startsWith("http://") && !baseUrl.trim().startsWith("https://")) {
      onNotify("Base URL 必须以 http:// 或 https:// 开头");
      return;
    }
    const modelConfigs = selectedModels.map((slug) => {
      const rawK = (modelContextK[slug] ?? "").trim();
      const parsedK = rawK ? Number(rawK) : NaN;
      const contextWindow =
        Number.isFinite(parsedK) && parsedK > 0
          ? Math.round(parsedK * 1000)
          : null;
      return { modelId: slug, contextWindow };
    });

    setSaving(true);
    try {
      const res = editing
        ? await api.updateProvider({
            id: editing.id,
            name: name.trim(),
            wireApi,
            baseUrl: baseUrl.trim(),
            apiKey: apiKey.trim() || undefined,
            models: selectedModels,
            modelConfigs,
          })
        : await api.createProvider({
            name: name.trim(),
            protocol: "openai",
            wireApi,
            baseUrl: baseUrl.trim(),
            apiKey: apiKey.trim() || undefined,
            models: selectedModels,
            modelConfigs,
          });
      onSaved(res, Boolean(editing));
      onClose();
    } catch (err) {
      onNotify(String(err));
    } finally {
      setSaving(false);
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center p-4 mg-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="mg-sheet w-full max-w-[490px] max-h-[88vh] flex flex-col overflow-hidden">
        <div className="px-5 pt-4 pb-3 flex items-start justify-between gap-3">
          <div className="min-w-0">
            <h2 className="text-sm font-semibold tracking-tight m-0">
              {editing ? `编辑中转站 · ${editing.name}` : "添加中转站"}
            </h2>
            <p className="text-xs mt-1 mb-0" style={{ color: "var(--muted)" }}>
              填写地址与 Key 后可直接拉取上游模型列表，勾选需要显示的模型。
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            className="mg-icon-btn shrink-0"
            aria-label="关闭"
          >
            <X size={16} />
          </button>
        </div>

        <div className="px-5 pb-4 space-y-3 overflow-y-auto text-xs">
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
            <div className="space-y-1">
              <label className="block font-medium" style={{ color: "var(--muted)" }}>
                供应商名称
              </label>
              <input
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="如 OpenRouter / 自建中转"
                className="mg-input w-full px-3 py-1.5"
              />
            </div>
            <div className="space-y-1">
              <label className="block font-medium" style={{ color: "var(--muted)" }}>
                接口协议
              </label>
              <select
                value={wireApi}
                onChange={(e) => setWireApi(e.target.value)}
                className="mg-select w-full"
              >
                <option value="responses">Responses API（Codex 原生直连）</option>
                <option value="chat_completions">Chat Completions（仅记录）</option>
              </select>
            </div>
          </div>

          <div className="space-y-1">
            <label className="block font-medium" style={{ color: "var(--muted)" }}>
              Base URL
            </label>
            <input
              value={baseUrl}
              onChange={(e) => setBaseUrl(e.target.value)}
              placeholder="https://api.example.com/v1"
              className="mg-input w-full px-3 py-1.5 font-mono-num"
            />
          </div>

          <div className="space-y-1">
            <label className="block font-medium" style={{ color: "var(--muted)" }}>
              API Key
            </label>
            <div className="flex items-center gap-1.5">
              <input
                type={showKey ? "text" : "password"}
                value={apiKey}
                onChange={(e) => setApiKey(e.target.value)}
                placeholder={
                  editing && editing.hasApiKey
                    ? "已配置 Key，留空则保持不变"
                    : "sk-..."
                }
                className="mg-input flex-1 px-3 py-1.5 font-mono-num"
              />
              <button
                type="button"
                className="mg-icon-btn shrink-0"
                title={showKey ? "隐藏 Key" : "显示 Key"}
                onClick={() => setShowKey((v) => !v)}
              >
                {showKey ? <EyeOff size={14} /> : <Eye size={14} />}
              </button>
            </div>
          </div>

          <div
            className="pt-2.5 space-y-2"
            style={{ borderTop: "1px solid var(--line-2)" }}
          >
            <div className="flex items-center justify-between gap-2">
              <div className="flex items-center gap-2">
                <span className="font-medium" style={{ color: "var(--fg)" }}>
                  供应商模型
                </span>
                <span style={{ color: "var(--muted)" }}>
                  已选 {selectedModels.length}
                  {availableModels.length > 0 ? ` / ${availableModels.length}` : ""}
                </span>
              </div>
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  disabled={testing}
                  className="mg-pill"
                  onClick={handleTestConnectivity}
                >
                  <Activity size={12} />
                  {testing ? "测试中…" : "测试连通"}
                </button>
                <button
                  type="button"
                  disabled={fetching}
                  className="mg-pill"
                  onClick={handleFetchModels}
                >
                  <RefreshCw size={12} className={fetching ? "animate-spin" : ""} />
                  {fetching ? "拉取中…" : "拉取模型"}
                </button>
              </div>
            </div>

            {testResult && (
              <div
                className="px-2.5 py-1.5 rounded-lg flex items-center gap-2"
                style={{ background: "var(--pill)" }}
              >
                <span className={testResult.ok ? "dot-live" : "dot-warn"} />
                <span className="truncate">
                  {testResult.message}（
                  <span className="font-mono-num">{testResult.latencyMs}ms</span>
                  {testResult.httpStatus ? ` · HTTP ${testResult.httpStatus}` : ""}）
                </span>
              </div>
            )}

            {fetchError && (
              <div
                className="px-2.5 py-1.5 rounded-lg"
                style={{ background: "var(--pill)", color: "var(--amber)" }}
              >
                {fetchError}
              </div>
            )}

            {availableModels.length > 0 && (
              <div className="space-y-2">
                <div className="flex items-center gap-1.5">
                  <input
                    value={modelQuery}
                    onChange={(e) => setModelQuery(e.target.value)}
                    placeholder="搜索模型名称…"
                    className="mg-input flex-1 px-2.5 py-1"
                  />
                  <button
                    type="button"
                    className="mg-pill"
                    style={{ height: 26 }}
                    onClick={() => {
                      ensureInferredContext(filteredModels);
                      setSelectedModels(filteredModels);
                    }}
                  >
                    全选
                  </button>
                  <button
                    type="button"
                    className="mg-pill"
                    style={{ height: 26 }}
                    onClick={() => setSelectedModels([])}
                  >
                    清空
                  </button>
                </div>

                <div
                  className="max-h-36 overflow-y-auto p-2 rounded-xl flex flex-wrap gap-1.5"
                  style={{
                    background: "var(--bg)",
                    border: "1px solid var(--line-2)",
                  }}
                >
                  {filteredModels.length === 0 ? (
                    <span className="px-1 py-2" style={{ color: "var(--muted)" }}>
                      没有匹配的模型
                    </span>
                  ) : (
                    filteredModels.map((slug) => {
                      const picked = selectedModels.includes(slug);
                      return (
                        <button
                          key={slug}
                          type="button"
                          onClick={() => toggleModel(slug)}
                          className={`mg-pill font-mono-num ${
                            picked ? "mg-pill-primary" : ""
                          }`}
                          style={{ height: 24, padding: "0 9px", fontSize: 11 }}
                        >
                          {picked && <Check size={11} />}
                          {slug}
                        </button>
                      );
                    })
                  )}
                </div>
              </div>
            )}

            {selectedModels.length > 0 && (
              <div className="space-y-1.5">
                <div className="flex items-center justify-between">
                  <span style={{ color: "var(--muted)" }}>
                    已选模型上下文窗口（K tokens，留空自动推断）
                  </span>
                </div>
                <div
                  className="max-h-32 overflow-y-auto rounded-xl divide-y"
                  style={{
                    background: "var(--bg)",
                    border: "1px solid var(--line-2)",
                    borderColor: "var(--line-2)",
                  }}
                >
                  {selectedModels.map((slug) => (
                    <div
                      key={slug}
                      className="px-2.5 py-1.5 flex items-center justify-between gap-2"
                      style={{ borderColor: "var(--line-2)" }}
                    >
                      <span className="font-mono-num truncate text-[11.5px]">
                        {slug}
                      </span>
                      <div className="flex items-center gap-1 shrink-0">
                        <input
                          type="number"
                          min={1}
                          step={1}
                          value={modelContextK[slug] ?? ""}
                          onChange={(e) =>
                            setModelContextK((prev) => ({
                              ...prev,
                              [slug]: e.target.value,
                            }))
                          }
                          placeholder={String(
                            officialContextBySlug.get(slug.toLowerCase()) ?? 272,
                          )}
                          className="mg-input w-[72px] px-2 py-0.5 text-right font-mono-num text-[11.5px]"
                        />
                        <span
                          className="font-mono-num text-[11px] w-3"
                          style={{ color: "var(--muted)" }}
                        >
                          K
                        </span>
                      </div>
                    </div>
                  ))}
                </div>
              </div>
            )}

            <div className="flex items-center gap-1.5">
              <input
                value={customModel}
                onChange={(e) => setCustomModel(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    handleAddCustomModel();
                  }
                }}
                placeholder="手动补充模型 ID（如 gpt-5.3-codex），回车添加"
                className="mg-input flex-1 px-2.5 py-1.5 font-mono-num"
              />
              <button
                type="button"
                className="mg-pill shrink-0"
                onClick={handleAddCustomModel}
              >
                <Plus size={12} />
                添加
              </button>
            </div>
          </div>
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
            disabled={saving}
            className="mg-pill mg-pill-primary px-4"
            onClick={handleSave}
          >
            {saving ? "保存中…" : editing ? "保存修改" : "保存中转站"}
          </button>
        </div>
      </div>
    </div>
  );
}
