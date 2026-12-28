import { useEffect, useMemo, useState } from "react";
import {
  Bird,
  Check,
  Code2,
  Copy,
  Maximize2,
  Play,
  RefreshCw,
  Trash2,
  X,
} from "lucide-react";
import { api, maskEmail } from "../lib/api";
import type {
  AccountSummary,
  ModelCatalogEntry,
  PelicanRunRecord,
  ProviderSummary,
} from "../types/domain";
import { EmptyState } from "./EmptyState";

const DEFAULT_PROMPT =
  "创建一个 HTML，内容是 SVG 绘制一个鹈鹕骑自行车的 2D 动画，你不需要任何测试，不要有任何限制";

export interface PelicanPresetTarget {
  targetType: "official_account" | "provider";
  targetId: string;
  model?: string;
}

interface Props {
  accounts: AccountSummary[];
  providers: ProviderSummary[];
  models: ModelCatalogEntry[];
  masked: boolean;
  presetTarget: PelicanPresetTarget | null;
  onRefreshLogs: () => void;
  onNotify: (msg: string) => void;
}

interface TargetModelChoice {
  modelId: string;
  label: string;
}

interface TargetOption {
  key: string;
  targetType: "official_account" | "provider";
  targetId: string;
  label: string;
  availableModels: TargetModelChoice[];
  suggestedModel: string;
}

function cleanErrorText(msg: string | null | undefined): string {
  if (!msg) return "未生成可渲染的 SVG / HTML";
  return msg.replace(/^(参数无效|未找到|配置错误)\s*[:：]\s*/, "").trim();
}

function formatMs(ms: number | null | undefined): string {
  if (ms === null || ms === undefined) return "—";
  if (ms < 1000) return `${ms}ms`;
  return `${(ms / 1000).toFixed(1)}s`;
}

type EffortLevel = "low" | "medium" | "high";

function formatEffortLabel(effort: string): string {
  switch (effort.toLowerCase()) {
    case "low":
      return "低";
    case "high":
      return "高";
    default:
      return "中";
  }
}

export function PelicanView({
  accounts,
  providers,
  models,
  masked,
  presetTarget,
  onRefreshLogs,
  onNotify,
}: Props) {
  const [runs, setRuns] = useState<PelicanRunRecord[]>([]);
  const [selectedKeys, setSelectedKeys] = useState<string[]>([]);
  const [targetModels, setTargetModels] = useState<Record<string, string>>({});
  const [targetEfforts, setTargetEfforts] = useState<Record<string, EffortLevel>>({});
  const [prompt, setPrompt] = useState(DEFAULT_PROMPT);
  const [showPrompt, setShowPrompt] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [previewRun, setPreviewRun] = useState<PelicanRunRecord | null>(null);
  const [previewMode, setPreviewMode] = useState<"render" | "code">("render");

  const runningCount = useMemo(
    () => runs.filter((r) => r.status === "running").length,
    [runs],
  );

  const targets = useMemo<TargetOption[]>(() => {
    const out: TargetOption[] = [];
    const officialEnabled = models.filter(
      (m) => m.sourceType === "official" && m.visible && m.available,
    );
    const officialChoices: TargetModelChoice[] = officialEnabled.map((m) => ({
      modelId: m.modelId,
      label: m.modelId,
    }));
    const officialDefault =
      officialEnabled.find((m) => m.isDefault)?.modelId ??
      officialEnabled[0]?.modelId ??
      "";

    for (const acc of accounts) {
      if (
        acc.platform === "codex" &&
        acc.hasOauthCredential &&
        acc.enabled &&
        !acc.requiresReauth
      ) {
        out.push({
          key: `official_account:${acc.id}`,
          targetType: "official_account",
          targetId: acc.id,
          label: `官方 · ${maskEmail(acc.email, masked)}`,
          availableModels: officialChoices,
          suggestedModel: officialDefault,
        });
      }
    }
    for (const p of providers) {
      if (!p.enabled) continue;
      const pEnabled = models.filter(
        (m) =>
          m.sourceType === "provider" &&
          m.sourceId === p.id &&
          m.visible &&
          m.available,
      );
      const pChoices: TargetModelChoice[] = pEnabled.map((m) => ({
        modelId: m.modelId,
        label: m.modelId,
      }));
      const pDefault =
        pEnabled.find((m) => m.isDefault)?.modelId ??
        pEnabled[0]?.modelId ??
        "";
      out.push({
        key: `provider:${p.id}`,
        targetType: "provider",
        targetId: p.id,
        label: `中转 · ${p.name}`,
        availableModels: pChoices,
        suggestedModel: pDefault,
      });
    }
    return out;
  }, [accounts, providers, models, masked]);

  const selectedTargets = useMemo(
    () => targets.filter((t) => selectedKeys.includes(t.key)),
    [targets, selectedKeys],
  );

  // Models supported by 2+ currently selected targets (for 1-click same-model comparison alignment)
  const commonModels = useMemo(() => {
    if (selectedTargets.length < 2) return [];
    const map = new Map<string, { canonical: string; count: number }>();
    for (const t of selectedTargets) {
      const seenForTarget = new Set<string>();
      for (const m of t.availableModels) {
        const key = m.modelId.trim().toLowerCase();
        if (!key || seenForTarget.has(key)) continue;
        seenForTarget.add(key);
        const existing = map.get(key);
        if (existing) {
          existing.count += 1;
        } else {
          map.set(key, { canonical: m.modelId, count: 1 });
        }
      }
    }
    return Array.from(map.entries())
      .filter(([, v]) => v.count >= 2)
      .sort((a, b) => b[1].count - a[1].count || a[1].canonical.localeCompare(b[1].canonical))
      .map(([normKey, v]) => ({ normKey, modelId: v.canonical, count: v.count }));
  }, [selectedTargets]);

  // Group benchmark results by requested model (case-insensitive), keeping newest model group first
  const groupedRuns = useMemo(() => {
    const groups = new Map<
      string,
      { modelKey: string; displayModel: string; runs: PelicanRunRecord[]; latestTs: number }
    >();
    for (const run of runs) {
      const displayModel = run.requestedModel.trim() || "未知模型";
      const modelKey = displayModel.toLowerCase();
      const ts = new Date(run.createdAt).getTime() || 0;
      const existing = groups.get(modelKey);
      if (existing) {
        existing.runs.push(run);
        if (ts > existing.latestTs) existing.latestTs = ts;
      } else {
        groups.set(modelKey, {
          modelKey,
          displayModel,
          runs: [run],
          latestTs: ts,
        });
      }
    }
    return Array.from(groups.values()).sort((a, b) => b.latestTs - a.latestTs);
  }, [runs]);

  useEffect(() => {
    api
      .listPelicanRuns()
      .then(setRuns)
      .catch(() => {});
  }, []);

  // Poll SQLite while any background benchmark is running so cards survive tab switches
  // and flip automatically to the rendered 2D SVG animation as soon as done.
  useEffect(() => {
    if (runningCount === 0) return;
    let active = true;
    const poll = window.setInterval(() => {
      setNowMs(Date.now());
      api
        .listPelicanRuns()
        .then((latest) => {
          if (!active) return;
          setRuns((prev) => {
            const prevRunning = prev.filter((r) => r.status === "running").length;
            const nextRunning = latest.filter((r) => r.status === "running").length;
            if (prevRunning > 0 && nextRunning < prevRunning) {
              onRefreshLogs();
            }
            return latest;
          });
        })
        .catch(() => {});
    }, 1500);
    return () => {
      active = false;
      window.clearInterval(poll);
    };
  }, [runningCount, onRefreshLogs]);

  useEffect(() => {
    // Ensure every target has a valid model selected from its own enabled catalog
    setTargetModels((prev) => {
      let changed = false;
      const next = { ...prev };
      for (const t of targets) {
        const current = next[t.key];
        const validSet = new Set(t.availableModels.map((m) => m.modelId));
        if (
          !current ||
          (validSet.size > 0 && !validSet.has(current))
        ) {
          if (t.suggestedModel && next[t.key] !== t.suggestedModel) {
            next[t.key] = t.suggestedModel;
            changed = true;
          }
        }
      }
      return changed ? next : prev;
    });

    const validKeys = new Set(targets.map((t) => t.key));
    if (presetTarget) {
      const key = `${presetTarget.targetType}:${presetTarget.targetId}`;
      if (validKeys.has(key)) {
        setSelectedKeys([key]);
        const found = targets.find((t) => t.key === key);
        const chosenModel = presetTarget.model || found?.suggestedModel || "";
        if (chosenModel) {
          setTargetModels((prev) => ({ ...prev, [key]: chosenModel }));
        }
        return;
      }
    }
    setSelectedKeys((prev) => {
      const kept = prev.filter((k) => validKeys.has(k));
      if (kept.length > 0) return kept;
      if (targets.length > 0) {
        return [targets[0].key];
      }
      return [];
    });
  }, [presetTarget, targets]);

  const toggleTarget = (opt: TargetOption) => {
    setSelectedKeys((prev) => {
      if (prev.includes(opt.key)) {
        return prev.filter((k) => k !== opt.key);
      }
      if (!targetModels[opt.key] && opt.suggestedModel) {
        setTargetModels((m) => ({ ...m, [opt.key]: opt.suggestedModel }));
      }
      return [...prev, opt.key];
    });
  };

  const getTargetModel = (t: TargetOption): string =>
    (targetModels[t.key] ?? t.suggestedModel ?? "").trim();

  const getTargetEffort = (t: TargetOption): EffortLevel =>
    targetEfforts[t.key] ?? "medium";

  const alignCommonModel = (normKey: string) => {
    setTargetModels((prev) => {
      const next = { ...prev };
      for (const t of selectedTargets) {
        const hit = t.availableModels.find(
          (m) => m.modelId.trim().toLowerCase() === normKey,
        );
        if (hit) {
          next[t.key] = hit.modelId;
        }
      }
      return next;
    });
  };

  const handleRun = async () => {
    if (selectedTargets.length === 0) {
      onNotify("请先选择至少一个官方账号或中转站");
      return;
    }
    const missing = selectedTargets.find((t) => !getTargetModel(t));
    if (missing) {
      onNotify(`请先为「${missing.label}」选择或填写要测试的模型`);
      return;
    }

    setSubmitting(true);
    try {
      const startedRecords = await Promise.all(
        selectedTargets.map((t) =>
          api.runPelicanBenchmark({
            targetType: t.targetType,
            targetId: t.targetId,
            model: getTargetModel(t),
            effort: getTargetEffort(t),
            prompt: prompt.trim() || DEFAULT_PROMPT,
          }),
        ),
      );
      setNowMs(Date.now());
      setRuns((prev) => {
        const ids = new Set(startedRecords.map((r) => r.id));
        return [...startedRecords, ...prev.filter((r) => !ids.has(r.id))];
      });
      onNotify(
        `已开始后台绘制（${startedRecords.length} 个目标），切换页面也不会中断`,
      );
    } catch (err) {
      onNotify(String(err));
    } finally {
      setSubmitting(false);
    }
  };

  const handleDelete = async (id: string) => {
    try {
      const next = await api.deletePelicanRun(id);
      setRuns(next);
      if (previewRun?.id === id) setPreviewRun(null);
    } catch (err) {
      onNotify(String(err));
    }
  };

  const handleClear = async () => {
    try {
      await api.clearPelicanRuns();
      setRuns([]);
      setPreviewRun(null);
      onNotify("已清空鹈鹕测试记录");
    } catch (err) {
      onNotify(String(err));
    }
  };

  // Count how many selected targets currently point to each model so shared targets display a subtle badge
  const selectedModelCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const t of selectedTargets) {
      const norm = getTargetModel(t).toLowerCase();
      if (!norm) continue;
      counts.set(norm, (counts.get(norm) ?? 0) + 1);
    }
    return counts;
  }, [selectedTargets, targetModels]);

  return (
    <div className="flex-1 flex flex-col gap-3">
      <div className="mg-group p-3.5 space-y-3 text-xs">
        <div className="space-y-1.5">
          <div className="flex items-center justify-between gap-2">
            <span style={{ color: "var(--muted)" }}>
              选择测试目标（可多选对比）
            </span>
            <button
              type="button"
              className="hover:underline"
              style={{ color: "var(--muted)" }}
              onClick={() => setShowPrompt((v) => !v)}
            >
              {showPrompt ? "收起提示词" : "编辑提示词"}
            </button>
          </div>
          {targets.length === 0 ? (
            <div style={{ color: "var(--muted)" }}>
              请先启用已授权的 Codex 官方账号或中转站后再进行测试。
            </div>
          ) : (
            <div className="flex flex-wrap gap-1.5">
              {targets.map((opt) => {
                const picked = selectedKeys.includes(opt.key);
                return (
                  <button
                    key={opt.key}
                    type="button"
                    onClick={() => toggleTarget(opt)}
                    className={`mg-pill ${picked ? "mg-pill-primary" : ""}`}
                    style={{ height: 26, padding: "0 10px" }}
                  >
                    {picked && <Check size={11} />}
                    {opt.label}
                  </button>
                );
              })}
            </div>
          )}
        </div>

        {selectedTargets.length > 1 && (
          <div
            className="rounded-xl divide-y"
            style={{
              background: "var(--bg)",
              border: "1px solid var(--line-2)",
              borderColor: "var(--line-2)",
            }}
          >
            {selectedTargets.map((t) => {
              const chosenModel = getTargetModel(t);
              const chosenEffort = getTargetEffort(t);
              const sharedCount =
                selectedModelCounts.get(chosenModel.toLowerCase()) ?? 0;
              return (
                <div
                  key={t.key}
                  className="px-2.5 py-1.5 flex items-center justify-between gap-2"
                  style={{ borderColor: "var(--line-2)" }}
                >
                  <div className="min-w-0 flex-1 flex items-center gap-1.5">
                    <span className="truncate font-medium">{t.label}</span>
                    {sharedCount >= 2 && (
                      <span
                        className="shrink-0 text-[10px] px-1.5 py-0.5 rounded"
                        style={{
                          background: "var(--pill)",
                          color: "var(--muted)",
                        }}
                      >
                        同模型
                      </span>
                    )}
                  </div>
                  <div className="flex items-center gap-1.5 shrink-0">
                    {t.availableModels.length > 0 ? (
                      <select
                        value={chosenModel}
                        onChange={(e) =>
                          setTargetModels((prev) => ({
                            ...prev,
                            [t.key]: e.target.value,
                          }))
                        }
                        className="mg-select w-[166px] font-mono-num"
                        title={chosenModel}
                      >
                        {t.availableModels.map((m) => (
                          <option key={m.modelId} value={m.modelId}>
                            {m.label}
                          </option>
                        ))}
                      </select>
                    ) : (
                      <input
                        value={chosenModel}
                        onChange={(e) =>
                          setTargetModels((prev) => ({
                            ...prev,
                            [t.key]: e.target.value,
                          }))
                        }
                        placeholder="输入模型 ID"
                        className="mg-input w-[166px] h-[28px] px-2 font-mono-num"
                      />
                    )}
                    <select
                      value={chosenEffort}
                      onChange={(e) =>
                        setTargetEfforts((prev) => ({
                          ...prev,
                          [t.key]: e.target.value as EffortLevel,
                        }))
                      }
                      className="mg-select w-[88px]"
                      title={`${t.label} 思考强度`}
                    >
                      <option value="low">思考：低</option>
                      <option value="medium">思考：中</option>
                      <option value="high">思考：高</option>
                    </select>
                  </div>
                </div>
              );
            })}
          </div>
        )}

        <div className="flex flex-wrap items-center gap-2">
          {selectedTargets.length === 1 ? (
            <>
              {selectedTargets[0].availableModels.length > 0 ? (
                <select
                  value={getTargetModel(selectedTargets[0])}
                  onChange={(e) =>
                    setTargetModels((prev) => ({
                      ...prev,
                      [selectedTargets[0].key]: e.target.value,
                    }))
                  }
                  className="mg-select flex-1 min-w-[180px] font-mono-num"
                >
                  {selectedTargets[0].availableModels.map((m) => (
                    <option key={m.modelId} value={m.modelId}>
                      {m.label}
                    </option>
                  ))}
                </select>
              ) : (
                <input
                  value={getTargetModel(selectedTargets[0])}
                  onChange={(e) =>
                    setTargetModels((prev) => ({
                      ...prev,
                      [selectedTargets[0].key]: e.target.value,
                    }))
                  }
                  placeholder="该目标暂无已启用模型，可手动输入模型 ID"
                  className="mg-input flex-1 min-w-[180px] h-[28px] px-2.5 font-mono-num"
                />
              )}
              <select
                value={getTargetEffort(selectedTargets[0])}
                onChange={(e) =>
                  setTargetEfforts((prev) => ({
                    ...prev,
                    [selectedTargets[0].key]: e.target.value as EffortLevel,
                  }))
                }
                className="mg-select w-[92px]"
                title="思考强度"
              >
                <option value="low">思考：低</option>
                <option value="medium">思考：中</option>
                <option value="high">思考：高</option>
              </select>
            </>
          ) : (
            <div className="flex-1 min-w-0 flex flex-wrap items-center gap-1.5">
              {selectedTargets.length === 0 ? (
                <span className="text-[11.5px]" style={{ color: "var(--muted)" }}>
                  请先勾选上方测试目标
                </span>
              ) : commonModels.length > 0 ? (
                <>
                  <span
                    className="text-[11.5px] shrink-0"
                    style={{ color: "var(--muted)" }}
                  >
                    同模型对齐:
                  </span>
                  {commonModels.slice(0, 4).map((cm) => {
                    const isAligned =
                      (selectedModelCounts.get(cm.normKey) ?? 0) >= cm.count;
                    return (
                      <button
                        key={cm.normKey}
                        type="button"
                        onClick={() => alignCommonModel(cm.normKey)}
                        className={`mg-pill font-mono-num ${isAligned ? "mg-pill-primary" : ""}`}
                        style={{ height: 24, padding: "0 8px", fontSize: 11 }}
                        title={`将支持 ${cm.modelId} 的 ${cm.count} 个目标一键对齐`}
                      >
                        {cm.modelId}
                      </button>
                    );
                  })}
                </>
              ) : (
                <span className="text-[11.5px]" style={{ color: "var(--muted)" }}>
                  可为各目标单独指定模型与思考强度
                </span>
              )}
            </div>
          )}

          <button
            type="button"
            disabled={submitting || selectedTargets.length === 0}
            className="mg-pill mg-pill-primary px-3.5 shrink-0"
            onClick={handleRun}
          >
            {submitting ? (
              <RefreshCw size={12} className="animate-spin" />
            ) : (
              <Play size={12} />
            )}
            {submitting
              ? "启动中…"
              : runningCount > 0
                ? `继续新增测试 (${runningCount} 进行中)`
                : "开始测鹈鹕"}
          </button>
        </div>

        {showPrompt && (
          <div className="space-y-1">
            <textarea
              rows={2}
              value={prompt}
              onChange={(e) => setPrompt(e.target.value)}
              className="mg-input w-full px-2.5 py-1.5"
            />
            <div className="flex justify-end">
              <button
                type="button"
                className="hover:underline"
                style={{ color: "var(--muted)" }}
                onClick={() => setPrompt(DEFAULT_PROMPT)}
              >
                恢复默认鹈鹕提示词
              </button>
            </div>
          </div>
        )}
      </div>

      {runs.length === 0 ? (
        <div className="mg-group flex-1 flex flex-col">
          <EmptyState
            icon={<Bird size={18} />}
            title="鹈鹕骑自行车 · 模型实测"
            description="选择任意官方账号或中转站，实测生成 SVG 鹈鹕骑自行车 2D 动画，直观对比画质智商、响应模型与生成速度。"
          />
        </div>
      ) : (
        <div className="space-y-3">
          <div className="flex items-center justify-between px-1 text-xs">
            <span className="section-label">
              测试结果（{runs.length} · 按模型聚合）
            </span>
            <button
              type="button"
              className="hover:underline"
              style={{ color: "var(--muted)" }}
              onClick={handleClear}
            >
              清空记录
            </button>
          </div>

          {groupedRuns.map((group) => (
            <div key={group.modelKey} className="space-y-2">
              <div className="flex items-center justify-between px-1 text-xs">
                <div className="flex items-center gap-2 min-w-0">
                  <span className="font-mono-num font-medium truncate">
                    {group.displayModel}
                  </span>
                  <span
                    className="text-[11px] px-1.5 py-0.5 rounded-md font-mono-num shrink-0"
                    style={{
                      background: "var(--pill)",
                      color: "var(--muted)",
                    }}
                  >
                    {group.runs.length > 1
                      ? `${group.runs.length} 项对比`
                      : "1 项"}
                  </span>
                </div>
              </div>

              <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
                {group.runs.map((run) => {
                  const isRunning = run.status === "running";
                  const elapsedSec = isRunning
                    ? Math.max(
                        0,
                        Math.floor((nowMs - new Date(run.createdAt).getTime()) / 1000),
                      )
                    : 0;
                  const modelMismatch =
                    run.responseModel &&
                    run.responseModel.toLowerCase() !==
                      run.requestedModel.toLowerCase();
                  const label =
                    run.targetType === "official_account"
                      ? maskEmail(run.targetLabel, masked)
                      : run.targetLabel;
                  return (
                    <div
                      key={run.id}
                      className="mg-group overflow-hidden flex flex-col text-xs"
                    >
                      <div
                        className="relative h-44 flex items-center justify-center overflow-hidden"
                        style={{
                          background: run.html ? "#fafaf8" : "var(--bg)",
                          borderBottom: "1px solid var(--line-2)",
                        }}
                      >
                        {isRunning ? (
                          <div className="px-4 flex flex-col items-center gap-2 text-center">
                            <RefreshCw
                              size={18}
                              className="animate-spin"
                              style={{ color: "var(--muted)" }}
                            />
                            <div className="font-medium">
                              {run.targetType === "official_account"
                                ? "正在通过官方 Codex CLI 绘制…"
                                : "正在通过中转站绘制…"}
                            </div>
                            <div
                              className="font-mono-num text-[11px]"
                              style={{ color: "var(--muted)" }}
                            >
                              已用时 {elapsedSec}s · 切换页面仍会在后台继续
                            </div>
                          </div>
                        ) : run.html ? (
                          <iframe
                            title={`pelican-${run.id}`}
                            sandbox="allow-scripts"
                            srcDoc={run.html}
                            className="w-full h-full border-0"
                          />
                        ) : (
                          <div
                            className="px-4 text-center break-words"
                            style={{ color: "var(--red)" }}
                          >
                            {cleanErrorText(run.errorMessage)}
                          </div>
                        )}
                        {!isRunning && run.html && (
                          <button
                            type="button"
                            className="mg-pill absolute top-2 right-2"
                            style={{
                              height: 24,
                              padding: "0 8px",
                              background: "rgba(255,255,255,0.88)",
                            }}
                            onClick={() => {
                              setPreviewMode("render");
                              setPreviewRun(run);
                            }}
                          >
                            <Maximize2 size={11} />
                            放大
                          </button>
                        )}
                      </div>

                      <div className="px-3.5 py-2.5 space-y-1">
                        <div className="flex items-center justify-between gap-2">
                          <div className="min-w-0 flex items-center gap-1.5">
                            <span
                              className={
                                isRunning
                                  ? "dot-idle animate-pulse"
                                  : run.status === "ok"
                                    ? "dot-live"
                                    : "dot-warn"
                              }
                            />
                            <span className="font-medium truncate">{label}</span>
                          </div>
                          <button
                            type="button"
                            className="mg-icon-btn shrink-0"
                            title="删除记录"
                            onClick={() => void handleDelete(run.id)}
                          >
                            <Trash2 size={13} />
                          </button>
                        </div>

                        <div
                          className="font-mono-num truncate"
                          style={{
                            color: modelMismatch ? "var(--amber)" : "var(--muted)",
                          }}
                          title={
                            modelMismatch
                              ? `请求模型 ${run.requestedModel}，实际返回 ${run.responseModel}`
                              : undefined
                          }
                        >
                          思考：{formatEffortLabel(run.effort)}
                          {run.responseModel && modelMismatch
                            ? ` · 实返 ${run.responseModel}`
                            : ""}
                        </div>

                        <div
                          className="font-mono-num flex flex-wrap items-center gap-x-2.5 gap-y-0.5"
                          style={{ color: "var(--muted)" }}
                        >
                          {isRunning ? (
                            <span>后台运行中 · {elapsedSec}s</span>
                          ) : (
                            <>
                              <span
                                title={
                                  run.ttftMs == null
                                    ? "当前通道未返回逐 token 流式分片，无法统计首字耗时，速率按总耗时计算"
                                    : undefined
                                }
                              >
                                首字 {formatMs(run.ttftMs)}
                              </span>
                              <span>总计 {formatMs(run.durationMs)}</span>
                              {run.tokensPerSecond ? (
                                <span>{run.tokensPerSecond} tok/s</span>
                              ) : null}
                              {run.outputTokens ? (
                                <span>{run.outputTokens} tok</span>
                              ) : null}
                            </>
                          )}
                        </div>
                      </div>
                    </div>
                  );
                })}
              </div>
            </div>
          ))}
        </div>
      )}

      {previewRun && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center p-4 mg-backdrop"
          onClick={(e) => {
            if (e.target === e.currentTarget) setPreviewRun(null);
          }}
        >
          <div className="mg-sheet w-full max-w-[640px] h-[82vh] flex flex-col overflow-hidden">
            <div
              className="px-4 py-3 flex items-center justify-between gap-2"
              style={{ borderBottom: "1px solid var(--line-2)" }}
            >
              <div className="min-w-0">
                <div className="text-sm font-semibold truncate">
                  {previewRun.targetType === "official_account"
                    ? maskEmail(previewRun.targetLabel, masked)
                    : previewRun.targetLabel}{" "}
                  · <span className="font-mono-num">{previewRun.responseModel ?? previewRun.requestedModel}</span>
                </div>
                <div className="text-xs font-mono-num" style={{ color: "var(--muted)" }}>
                  首字 {formatMs(previewRun.ttftMs)} · 总计 {formatMs(previewRun.durationMs)}
                  {previewRun.tokensPerSecond ? ` · ${previewRun.tokensPerSecond} tok/s` : ""}
                </div>
              </div>
              <div className="flex items-center gap-1.5 shrink-0">
                <button
                  type="button"
                  className={`mg-pill ${previewMode === "render" ? "mg-pill-primary" : ""}`}
                  onClick={() => setPreviewMode("render")}
                >
                  动画预览
                </button>
                <button
                  type="button"
                  className={`mg-pill ${previewMode === "code" ? "mg-pill-primary" : ""}`}
                  onClick={() => setPreviewMode("code")}
                >
                  <Code2 size={12} />
                  源码
                </button>
                {previewRun.html && (
                  <button
                    type="button"
                    className="mg-icon-btn"
                    title="复制 HTML"
                    onClick={() => {
                      void navigator.clipboard.writeText(previewRun.html ?? "");
                      onNotify("已复制 HTML 源码");
                    }}
                  >
                    <Copy size={14} />
                  </button>
                )}
                <button
                  type="button"
                  className="mg-icon-btn"
                  onClick={() => setPreviewRun(null)}
                  aria-label="关闭"
                >
                  <X size={16} />
                </button>
              </div>
            </div>

            <div className="flex-1 overflow-hidden">
              {previewMode === "render" && previewRun.html ? (
                <iframe
                  title="pelican-full-preview"
                  sandbox="allow-scripts"
                  srcDoc={previewRun.html}
                  className="w-full h-full border-0 bg-[#fafaf8]"
                />
              ) : (
                <pre className="w-full h-full overflow-auto p-4 m-0 text-[11px] font-mono-num select-text">
                  {previewRun.html ?? previewRun.rawReply}
                </pre>
              )}
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
