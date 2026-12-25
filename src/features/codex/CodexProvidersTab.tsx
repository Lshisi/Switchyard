import { useRef, useState } from "react";
import {
  Check,
  GripVertical,
  Layers,
  Pencil,
  Plus,
  RefreshCw,
  Server,
  Trash2,
} from "lucide-react";
import { EmptyState } from "../../components/EmptyState";
import { api } from "../../lib/api";
import { maskUrl } from "../../lib/format";
import type { ModelCatalogEntry, ProviderSummary } from "../../types/domain";

interface Props {
  providers: ProviderSummary[];
  models: ModelCatalogEntry[];
  hasCodexOauthAccount: boolean;
  isRelayGatewayActive: boolean;
  enabledRelayCount: number;
  masked: boolean;
  syncingOfficialModels: boolean;
  syncingCatalog: boolean;
  onOpenAddProvider: () => void;
  onOpenEditProvider: (p: ProviderSummary) => void;
  onToggleProviderEnabled: (p: ProviderSummary) => void;
  onDeleteProvider: (id: string, name: string) => void;
  onCreateInstanceForProvider: (p: ProviderSummary) => void;
  onSyncOfficialModels: () => void;
  onSyncCatalogToCodex: () => void;
  onModelsChange: (next: ModelCatalogEntry[]) => void;
  onNotify: (msg: string) => void;
}

export function CodexProvidersTab({
  providers,
  models,
  hasCodexOauthAccount,
  isRelayGatewayActive,
  enabledRelayCount,
  masked,
  syncingOfficialModels,
  syncingCatalog,
  onOpenAddProvider,
  onOpenEditProvider,
  onToggleProviderEnabled,
  onDeleteProvider,
  onCreateInstanceForProvider,
  onSyncOfficialModels,
  onSyncCatalogToCodex,
  onModelsChange,
  onNotify,
}: Props) {
  const [modelFilter, setModelFilter] = useState<"all" | "official" | "provider">("all");
  const [modelQuery, setModelQuery] = useState("");
  const [draggingModelId, setDraggingModelId] = useState<string | null>(null);
  const [dragOverModel, setDragOverModel] = useState<{
    id: string;
    pos: "before" | "after";
  } | null>(null);
  const modelRowRefs = useRef<Map<string, HTMLDivElement>>(new Map());

  const handleToggleModel = async (
    model: ModelCatalogEntry,
    patch: { visible?: boolean; favorite?: boolean; isDefault?: boolean },
  ) => {
    try {
      const next = await api.updateModelPreference({
        modelUid: model.id,
        ...patch,
      });
      onModelsChange(next);
    } catch (err) {
      onNotify(String(err));
    }
  };

  const handleStartModelDrag = (
    e: React.PointerEvent<HTMLElement>,
    sourceId: string,
  ) => {
    if (e.button !== 0) return;
    e.preventDefault();
    setDraggingModelId(sourceId);

    let currentTarget: { id: string; pos: "before" | "after" } | null = null;

    const onMove = (ev: PointerEvent) => {
      let best: { id: string; pos: "before" | "after" } | null = null;
      for (const [id, el] of modelRowRefs.current.entries()) {
        const rect = el.getBoundingClientRect();
        if (ev.clientY >= rect.top && ev.clientY <= rect.bottom) {
          const mid = rect.top + rect.height / 2;
          best = { id, pos: ev.clientY < mid ? "before" : "after" };
          break;
        }
      }
      currentTarget = best;
      setDragOverModel(best);
    };

    const onUp = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onUp);
      setDraggingModelId(null);
      setDragOverModel(null);

      if (!currentTarget || currentTarget.id === sourceId) return;
      const fromIdx = models.findIndex((m) => m.id === sourceId);
      if (fromIdx < 0) return;

      const copy = [...models];
      const [moved] = copy.splice(fromIdx, 1);
      const targetIdx = copy.findIndex((m) => m.id === currentTarget!.id);
      if (targetIdx < 0) return;
      const insertIdx =
        currentTarget.pos === "after" ? targetIdx + 1 : targetIdx;
      copy.splice(insertIdx, 0, moved);

      onModelsChange(copy);
      api
        .reorderModels(copy.map((m) => m.id))
        .then(onModelsChange)
        .catch((err) => onNotify(String(err)));
    };

    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onUp);
  };

  const filteredModels = models.filter((m) => {
    if (modelFilter !== "all" && m.sourceType !== modelFilter) return false;
    if (
      modelQuery.trim() &&
      !`${m.displayName} ${m.modelId} ${m.sourceName}`
        .toLowerCase()
        .includes(modelQuery.toLowerCase())
    ) {
      return false;
    }
    return true;
  });

  return (
    <>
      <div className="space-y-2">
        <div className="px-1 flex items-center justify-between gap-2">
          <span className="section-label">中转站</span>
          {providers.length > 0 && (
            <span
              className="text-[11px]"
              style={{ color: "var(--placeholder)" }}
            >
              {isRelayGatewayActive
                ? `已聚合 ${enabledRelayCount} 个已启用中转站 · 官方账号始终直连`
                : `勾选启用后点右上「切换为中转」，一个窗口共用全部中转模型`}
            </span>
          )}
        </div>
        <div className="mg-group">
          {providers.length === 0 ? (
            <EmptyState
              compact
              icon={<Server size={16} />}
              title="还没有中转站"
              description="添加自定义中转站地址与 API Key，勾选启用后一键切至中转模式共用全部中转模型。"
              action={
                <button
                  type="button"
                  className="mg-pill"
                  onClick={onOpenAddProvider}
                >
                  <Plus size={13} />
                  添加中转站
                </button>
              }
            />
          ) : (
            providers.map((p) => {
              const compatible = p.wireApi === "responses";
              const isLiveInGateway =
                (isRelayGatewayActive && p.enabled && compatible) || p.isActive;
              return (
                <div
                  key={p.id}
                  className={`mg-row transition-opacity ${
                    p.enabled ? "" : "opacity-55"
                  }`}
                >
                  <div className="mg-row-head px-4 py-3 flex flex-wrap sm:flex-nowrap items-center justify-between gap-3 text-xs">
                    <div className="flex items-center gap-2.5 min-w-0 flex-1">
                      <button
                        type="button"
                        role="checkbox"
                        aria-checked={p.enabled}
                        title={p.enabled ? "已启用，点击停用" : "已停用，点击启用"}
                        onClick={() => onToggleProviderEnabled(p)}
                        className="w-4 h-4 rounded-full flex items-center justify-center shrink-0 transition-colors cursor-pointer"
                        style={{
                          background: p.enabled ? "var(--fg)" : "transparent",
                          border: p.enabled
                            ? "1.5px solid var(--fg)"
                            : "1.5px solid var(--line)",
                          color: "var(--bg)",
                        }}
                      >
                        {p.enabled && <Check size={10} strokeWidth={3} />}
                      </button>
                      <span
                        className={
                          isLiveInGateway
                            ? "dot-live"
                            : compatible
                              ? "dot-idle"
                              : "dot-warn"
                        }
                      />
                      <div className="min-w-0">
                        <div className="flex items-center gap-2">
                          <span className="text-sm font-medium truncate">
                            {p.name}
                          </span>
                          <span
                            style={{
                              color: compatible
                                ? "var(--muted)"
                                : "var(--amber)",
                            }}
                          >
                            {compatible ? "Responses API" : "仅 Chat"}
                          </span>
                          {!p.enabled && (
                            <span style={{ color: "var(--muted)" }}>
                              · 已停用
                            </span>
                          )}
                        </div>
                        <div
                          className="font-mono-num truncate mt-0.5"
                          style={{ color: "var(--muted)" }}
                        >
                          {maskUrl(p.baseUrl, masked)} ·{" "}
                          {p.hasApiKey ? "已配置 Key" : "未填 Key"}
                        </div>
                      </div>
                    </div>
                    <div className="flex flex-wrap items-center gap-1 shrink-0">
                      <button
                        type="button"
                        className="mg-icon-btn"
                        title="编辑中转站 / 上下文 / 测试 / 拉取模型"
                        onClick={() => onOpenEditProvider(p)}
                      >
                        <Pencil size={13} />
                      </button>
                      <button
                        type="button"
                        className="mg-icon-btn"
                        title="创建独立实例"
                        disabled={!compatible || !p.enabled}
                        onClick={() => onCreateInstanceForProvider(p)}
                      >
                        <Layers size={13} />
                      </button>
                      <button
                        type="button"
                        className="mg-icon-btn"
                        title="删除中转站"
                        onClick={() => onDeleteProvider(p.id, p.name)}
                      >
                        <Trash2 size={13} />
                      </button>
                    </div>
                  </div>
                </div>
              );
            })
          )}
        </div>
      </div>

      <div className="space-y-2 pt-1">
        <div className="flex flex-wrap items-center justify-between gap-2 px-1">
          <div className="flex items-center gap-2">
            <span className="section-label">模型目录与排序</span>
            {(
              [
                ["all", "全部"],
                ["official", "官方"],
                ["provider", "中转"],
              ] as const
            ).map(([k, label]) => (
              <button
                key={k}
                type="button"
                onClick={() => setModelFilter(k)}
                className={`mg-pill ${modelFilter === k ? "mg-pill-primary" : ""}`}
                style={{ height: 24, padding: "0 9px" }}
              >
                {label}
              </button>
            ))}
          </div>
          <div className="flex items-center gap-1.5">
            {hasCodexOauthAccount && (
              <button
                type="button"
                disabled={syncingOfficialModels}
                className="mg-pill"
                style={{ height: 26, padding: "0 9px" }}
                title="通过已登录的 Codex 官方账号从 OpenAI 拉取真实官方模型列表"
                onClick={onSyncOfficialModels}
              >
                <RefreshCw
                  size={11}
                  className={syncingOfficialModels ? "animate-spin" : ""}
                />
                {syncingOfficialModels ? "拉取中…" : "拉取官方模型"}
              </button>
            )}
            <button
              type="button"
              disabled={syncingCatalog}
              className="mg-pill"
              style={{ height: 26, padding: "0 9px" }}
              title="将当前模型排序、隐藏状态与默认模型立即写入 Codex 并重载"
              onClick={onSyncCatalogToCodex}
            >
              {syncingCatalog ? (
                <RefreshCw size={11} className="animate-spin" />
              ) : (
                <Check size={11} />
              )}
              {syncingCatalog ? "同步中…" : "同步顺序到 Codex"}
            </button>
            <input
              value={modelQuery}
              onChange={(e) => setModelQuery(e.target.value)}
              placeholder="筛选模型…"
              className="mg-input px-2.5 py-1 text-xs w-32"
            />
          </div>
        </div>

        <div className="mg-group">
          {filteredModels.length === 0 ? (
            <div
              className="px-4 py-6 text-center text-xs"
              style={{ color: "var(--muted)" }}
            >
              没有匹配的模型条目
            </div>
          ) : (
            filteredModels.map((m) => {
              const isDragging = draggingModelId === m.id;
              const dropBefore =
                dragOverModel?.id === m.id &&
                dragOverModel.pos === "before" &&
                draggingModelId !== m.id;
              const dropAfter =
                dragOverModel?.id === m.id &&
                dragOverModel.pos === "after" &&
                draggingModelId !== m.id;

              return (
                <div
                  key={m.id}
                  ref={(el) => {
                    if (el) {
                      modelRowRefs.current.set(m.id, el);
                    } else {
                      modelRowRefs.current.delete(m.id);
                    }
                  }}
                  className={`mg-row group relative transition-opacity ${
                    isDragging ? "opacity-45" : ""
                  }`}
                  style={{
                    boxShadow: dropBefore
                      ? "inset 0 2px 0 0 var(--fg)"
                      : dropAfter
                        ? "inset 0 -2px 0 0 var(--fg)"
                        : undefined,
                  }}
                >
                  <div className="mg-row-head px-3.5 py-2.5 flex items-center justify-between gap-2.5 text-xs select-none">
                    <div className="flex items-center gap-2.5 min-w-0 flex-1">
                      <span
                        onPointerDown={(e) => handleStartModelDrag(e, m.id)}
                        className="cursor-grab active:cursor-grabbing p-1 -ml-1 rounded shrink-0 opacity-40 group-hover:opacity-90 transition-opacity touch-none"
                        style={{ color: "var(--muted)" }}
                        title="按住上下拖动排序"
                      >
                        <GripVertical size={14} />
                      </span>

                      <button
                        type="button"
                        role="checkbox"
                        aria-checked={m.visible}
                        title={
                          m.visible
                            ? "已勾选：在 Codex 中显示"
                            : "未勾选：不在 Codex 中显示"
                        }
                        onClick={() =>
                          void handleToggleModel(m, { visible: !m.visible })
                        }
                        className="w-4 h-4 rounded-[5px] flex items-center justify-center shrink-0 transition-colors cursor-pointer"
                        style={{
                          background: m.visible ? "var(--fg)" : "transparent",
                          border: m.visible
                            ? "1.5px solid var(--fg)"
                            : "1.5px solid var(--line)",
                          color: "var(--bg)",
                        }}
                      >
                        {m.visible && <Check size={11} strokeWidth={2.75} />}
                      </button>

                      <div
                        onPointerDown={(e) => handleStartModelDrag(e, m.id)}
                        className={`min-w-0 flex-1 cursor-grab active:cursor-grabbing touch-none ${
                          m.visible ? "" : "opacity-45"
                        }`}
                      >
                        <div className="flex items-center gap-1.5">
                          <span className="text-sm font-medium truncate">
                            {m.displayName}
                          </span>
                          {m.isDefault && (
                            <span
                              className="px-1.5 py-0.5 rounded text-[10px] shrink-0"
                              style={{
                                background: "var(--pill)",
                                color: "var(--fg)",
                              }}
                            >
                              默认
                            </span>
                          )}
                        </div>
                        <div
                          className="font-mono-num truncate"
                          style={{ color: "var(--muted)" }}
                        >
                          {m.sourceName} · {m.modelId}
                          {m.contextWindow
                            ? ` · ${Math.round(m.contextWindow / 1000)}K`
                            : ""}
                        </div>
                      </div>
                    </div>

                    <div className="flex items-center gap-1 shrink-0">
                      {!m.isDefault && (
                        <button
                          type="button"
                          className="mg-pill opacity-0 group-hover:opacity-100 focus:opacity-100 transition-opacity"
                          style={{ height: 24, padding: "0 9px" }}
                          onClick={() =>
                            void handleToggleModel(m, { isDefault: true })
                          }
                        >
                          设为默认
                        </button>
                      )}
                    </div>
                  </div>
                </div>
              );
            })
          )}
        </div>
      </div>
    </>
  );
}
