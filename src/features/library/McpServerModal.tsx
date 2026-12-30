import { useEffect, useState } from "react";
import { Code2, Eye, EyeOff, Plus, Trash2, X } from "lucide-react";
import { api } from "../../lib/api";
import type {
  LibraryAgentInfo,
  McpServerDetail,
  SaveMcpServerRequest,
} from "../../types/domain";

interface Props {
  open: boolean;
  editingId: string | null;
  agents: LibraryAgentInfo[];
  onClose: () => void;
  onSave: (req: SaveMcpServerRequest) => Promise<void>;
  onNotify: (msg: string) => void;
}

interface KvRow {
  key: string;
  value: string;
}

function recordToRows(rec: Record<string, string>): KvRow[] {
  const entries = Object.entries(rec);
  return entries.map(([key, value]) => ({ key, value }));
}

function rowsToRecord(rows: KvRow[]): Record<string, string> {
  const out: Record<string, string> = {};
  for (const row of rows) {
    const k = row.key.trim();
    if (k) out[k] = row.value;
  }
  return out;
}

function splitArgs(raw: string): string[] {
  const out: string[] = [];
  let cur = "";
  let quote: '"' | "'" | null = null;
  for (let i = 0; i < raw.length; i += 1) {
    const ch = raw[i];
    if (quote) {
      if (ch === quote) {
        quote = null;
      } else {
        cur += ch;
      }
    } else if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (/\s/.test(ch)) {
      if (cur.length > 0) {
        out.push(cur);
        cur = "";
      }
    } else {
      cur += ch;
    }
  }
  if (cur.length > 0) out.push(cur);
  return out;
}

function joinArgs(args: string[]): string {
  return args
    .map((a) => (/\s/.test(a) ? `"${a.replace(/"/g, '\\"')}"` : a))
    .join(" ");
}

export function McpServerModal({
  open,
  editingId,
  agents,
  onClose,
  onSave,
  onNotify,
}: Props) {
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [showJsonPaste, setShowJsonPaste] = useState(false);
  const [jsonSnippet, setJsonSnippet] = useState("");
  const [revealSecrets, setRevealSecrets] = useState(false);

  const [name, setName] = useState("");
  const [transport, setTransport] = useState<"stdio" | "http" | "sse">("stdio");
  const [command, setCommand] = useState("");
  const [argsText, setArgsText] = useState("");
  const [url, setUrl] = useState("");
  const [envRows, setEnvRows] = useState<KvRow[]>([]);
  const [headerRows, setHeaderRows] = useState<KvRow[]>([]);
  const [selectedAgents, setSelectedAgents] = useState<string[]>([
    "codex",
    "antigravity",
  ]);
  const [enabled, setEnabled] = useState(true);
  const [note, setNote] = useState("");
  const [startupTimeout, setStartupTimeout] = useState("");
  const [toolTimeout, setToolTimeout] = useState("");

  useEffect(() => {
    if (!open) return;
    setShowJsonPaste(false);
    setJsonSnippet("");
    setRevealSecrets(false);

    if (!editingId) {
      setName("");
      setTransport("stdio");
      setCommand("");
      setArgsText("");
      setUrl("");
      setEnvRows([]);
      setHeaderRows([]);
      setSelectedAgents(agents.filter((a) => a.primary).map((a) => a.id));
      setEnabled(true);
      setNote("");
      setStartupTimeout("");
      setToolTimeout("");
      return;
    }

    let cancelled = false;
    setLoading(true);
    api
      .getMcpServerDetail(editingId)
      .then((detail: McpServerDetail) => {
        if (cancelled) return;
        const s = detail.summary;
        setName(s.name);
        setTransport(
          s.transport === "http" || s.transport === "sse"
            ? s.transport
            : "stdio",
        );
        setCommand(s.command ?? "");
        setArgsText(joinArgs(s.args));
        setUrl(s.url ?? "");
        setEnvRows(recordToRows(detail.env));
        setHeaderRows(recordToRows(detail.headers));
        setSelectedAgents(s.agents);
        setEnabled(s.enabled);
        setNote(s.note ?? "");
        setStartupTimeout(
          s.startupTimeoutSec ? String(s.startupTimeoutSec) : "",
        );
        setToolTimeout(s.toolTimeoutSec ? String(s.toolTimeoutSec) : "");
      })
      .catch((err) => {
        if (!cancelled) onNotify(String(err));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });

    return () => {
      cancelled = true;
    };
  }, [open, editingId, agents, onNotify]);

  if (!open) return null;

  const handleParseJson = async () => {
    try {
      const parsed = await api.parseMcpJson(jsonSnippet);
      if (parsed.length === 0) return;
      const first = parsed[0];
      if (first.name && first.name !== "mcp-server") setName(first.name);
      setTransport(
        first.transport === "http" || first.transport === "sse"
          ? first.transport
          : "stdio",
      );
      setCommand(first.command ?? "");
      setArgsText(joinArgs(first.args));
      setUrl(first.url ?? "");
      setEnvRows(recordToRows(first.env));
      setHeaderRows(recordToRows(first.headers));
      setShowJsonPaste(false);
      setJsonSnippet("");
      onNotify(
        parsed.length > 1
          ? `已解析首个服务器「${first.name}」（共检测到 ${parsed.length} 个）`
          : `已从 JSON 填入「${first.name}」`,
      );
    } catch (err) {
      onNotify(String(err));
    }
  };

  const toggleAgent = (id: string) => {
    setSelectedAgents((prev) =>
      prev.includes(id) ? prev.filter((a) => a !== id) : [...prev, id],
    );
  };

  const handleSubmit = async () => {
    setSaving(true);
    try {
      const startupNum = Number.parseInt(startupTimeout.trim(), 10);
      const toolNum = Number.parseInt(toolTimeout.trim(), 10);
      await onSave({
        id: editingId,
        name: name.trim(),
        transport,
        command: transport === "stdio" ? command.trim() : null,
        args: transport === "stdio" ? splitArgs(argsText) : [],
        url: transport !== "stdio" ? url.trim() : null,
        env: transport === "stdio" ? rowsToRecord(envRows) : {},
        headers: transport !== "stdio" ? rowsToRecord(headerRows) : {},
        enabled,
        agents: selectedAgents,
        note: note.trim() || null,
        startupTimeoutSec:
          Number.isFinite(startupNum) && startupNum > 0 ? startupNum : null,
        toolTimeoutSec:
          Number.isFinite(toolNum) && toolNum > 0 ? toolNum : null,
      });
      onClose();
    } catch (err) {
      onNotify(String(err));
    } finally {
      setSaving(false);
    }
  };

  const kvRows = transport === "stdio" ? envRows : headerRows;
  const setKvRows = transport === "stdio" ? setEnvRows : setHeaderRows;

  return (
    <div className="fixed inset-0 z-50 mg-backdrop flex items-center justify-center p-4">
      <div className="mg-sheet w-full max-w-[540px] max-h-[88vh] flex flex-col overflow-hidden">
        <div
          className="px-5 py-3.5 flex items-center justify-between gap-2 shrink-0"
          style={{ borderBottom: "1px solid var(--line-2)" }}
        >
          <div className="flex items-center gap-2">
            <span className="text-sm font-semibold">
              {editingId ? "编辑 MCP 服务器" : "添加 MCP 服务器"}
            </span>
            {!editingId && (
              <button
                type="button"
                className="mg-pill"
                style={{ height: 22, padding: "0 8px", fontSize: 11 }}
                onClick={() => setShowJsonPaste((v) => !v)}
              >
                <Code2 size={11} />
                粘贴 JSON
              </button>
            )}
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

        <div className="p-5 overflow-y-auto space-y-3.5 text-xs">
          {loading ? (
            <div
              className="py-10 text-center"
              style={{ color: "var(--muted)" }}
            >
              读取配置中…
            </div>
          ) : (
            <>
              {showJsonPaste && (
                <div
                  className="p-3 rounded-lg space-y-2"
                  style={{
                    background: "var(--card-2)",
                    border: "1px solid var(--line)",
                  }}
                >
                  <div style={{ color: "var(--muted)" }}>
                    直接粘贴标准 MCP JSON（如{" "}
                    <code>{`{"mcpServers": {"dbx": {"command": "npx", ...}}}`}</code>
                    ）
                  </div>
                  <textarea
                    value={jsonSnippet}
                    onChange={(e) => setJsonSnippet(e.target.value)}
                    rows={4}
                    placeholder='{"mcpServers": { ... }}'
                    className="mg-input w-full p-2.5 font-mono-num"
                  />
                  <div className="flex justify-end gap-1.5">
                    <button
                      type="button"
                      className="mg-pill"
                      onClick={() => setShowJsonPaste(false)}
                    >
                      取消
                    </button>
                    <button
                      type="button"
                      className="mg-pill mg-pill-primary"
                      onClick={() => void handleParseJson()}
                    >
                      解析并填入
                    </button>
                  </div>
                </div>
              )}

              <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
                <label className="space-y-1 block">
                  <span style={{ color: "var(--muted)" }}>名称 *</span>
                  <input
                    value={name}
                    onChange={(e) => setName(e.target.value)}
                    placeholder="如 dbx / agentscope-java"
                    className="mg-input w-full px-3 py-2 font-mono-num"
                  />
                </label>

                <label className="space-y-1 block">
                  <span style={{ color: "var(--muted)" }}>传输协议</span>
                  <select
                    value={transport}
                    onChange={(e) =>
                      setTransport(e.target.value as "stdio" | "http" | "sse")
                    }
                    className="mg-input w-full h-[35px] px-3"
                  >
                    <option value="stdio">stdio（本地命令）</option>
                    <option value="http">Streamable HTTP（远程 URL）</option>
                    <option value="sse">SSE（旧版远程流，Codex 不支持）</option>
                  </select>
                </label>
              </div>

              {transport === "stdio" ? (
                <>
                  <div className="grid grid-cols-1 sm:grid-cols-3 gap-3">
                    <label className="space-y-1 block">
                      <span style={{ color: "var(--muted)" }}>启动命令 *</span>
                      <input
                        value={command}
                        onChange={(e) => setCommand(e.target.value)}
                        placeholder="npx / uvx / node"
                        className="mg-input w-full px-3 py-2 font-mono-num"
                      />
                    </label>
                    <label className="space-y-1 block sm:col-span-2">
                      <span style={{ color: "var(--muted)" }}>命令参数</span>
                      <input
                        value={argsText}
                        onChange={(e) => setArgsText(e.target.value)}
                        placeholder="-y @dbx-app/mcp-server"
                        className="mg-input w-full px-3 py-2 font-mono-num"
                      />
                    </label>
                  </div>
                </>
              ) : (
                <label className="space-y-1 block">
                  <span style={{ color: "var(--muted)" }}>服务器 URL *</span>
                  <input
                    value={url}
                    onChange={(e) => setUrl(e.target.value)}
                    placeholder="https://example.com/mcp"
                    className="mg-input w-full px-3 py-2 font-mono-num"
                  />
                </label>
              )}

              <div className="space-y-1.5">
                <div className="flex items-center justify-between">
                  <span style={{ color: "var(--muted)" }}>
                    {transport === "stdio"
                      ? "环境变量（加密存储于 LocalVault，支持 ${ENV} 引用）"
                      : "HTTP 请求头（加密存储于 LocalVault，支持 Bearer ${TOKEN}）"}
                  </span>
                  <div className="flex items-center gap-1">
                    {kvRows.length > 0 && (
                      <button
                        type="button"
                        className="mg-icon-btn"
                        style={{ width: 22, height: 22 }}
                        title={revealSecrets ? "隐藏值" : "显示值"}
                        onClick={() => setRevealSecrets((v) => !v)}
                      >
                        {revealSecrets ? <EyeOff size={12} /> : <Eye size={12} />}
                      </button>
                    )}
                    <button
                      type="button"
                      className="mg-pill"
                      style={{ height: 22, padding: "0 8px", fontSize: 11 }}
                      onClick={() =>
                        setKvRows((prev) => [...prev, { key: "", value: "" }])
                      }
                    >
                      <Plus size={11} />
                      添加
                    </button>
                  </div>
                </div>
                {kvRows.length > 0 && (
                  <div className="space-y-1.5">
                    {kvRows.map((row, idx) => (
                      <div key={idx} className="flex items-center gap-1.5">
                        <input
                          value={row.key}
                          onChange={(e) =>
                            setKvRows((prev) =>
                              prev.map((r, i) =>
                                i === idx ? { ...r, key: e.target.value } : r,
                              ),
                            )
                          }
                          placeholder={
                            transport === "stdio" ? "API_KEY" : "Authorization"
                          }
                          className="mg-input w-[38%] px-2.5 py-1.5 font-mono-num"
                        />
                        <input
                          type={revealSecrets ? "text" : "password"}
                          value={row.value}
                          onChange={(e) =>
                            setKvRows((prev) =>
                              prev.map((r, i) =>
                                i === idx ? { ...r, value: e.target.value } : r,
                              ),
                            )
                          }
                          placeholder={
                            transport === "stdio"
                              ? "值或 ${ENV_VAR}"
                              : "Bearer ${TOKEN}"
                          }
                          className="mg-input flex-1 px-2.5 py-1.5 font-mono-num"
                        />
                        <button
                          type="button"
                          className="mg-icon-btn"
                          onClick={() =>
                            setKvRows((prev) =>
                              prev.filter((_, i) => i !== idx),
                            )
                          }
                        >
                          <Trash2 size={13} />
                        </button>
                      </div>
                    ))}
                  </div>
                )}
              </div>

              <div className="grid grid-cols-2 gap-3">
                <label className="space-y-1 block">
                  <span style={{ color: "var(--muted)" }}>
                    启动超时（秒，可选）
                  </span>
                  <input
                    value={startupTimeout}
                    onChange={(e) => setStartupTimeout(e.target.value)}
                    placeholder="默认"
                    className="mg-input w-full px-3 py-1.5 font-mono-num"
                  />
                </label>
                <label className="space-y-1 block">
                  <span style={{ color: "var(--muted)" }}>
                    工具调用超时（秒，可选）
                  </span>
                  <input
                    value={toolTimeout}
                    onChange={(e) => setToolTimeout(e.target.value)}
                    placeholder="默认"
                    className="mg-input w-full px-3 py-1.5 font-mono-num"
                  />
                </label>
              </div>

              <label className="space-y-1 block">
                <span style={{ color: "var(--muted)" }}>备注（可选）</span>
                <input
                  value={note}
                  onChange={(e) => setNote(e.target.value)}
                  placeholder="说明这个 MCP 服务器的用途"
                  className="mg-input w-full px-3 py-1.5"
                />
              </label>

              <div className="space-y-1.5">
                <span style={{ color: "var(--muted)" }}>启用该服务器的 Agent</span>
                <div className="flex flex-wrap gap-1.5">
                  {agents.map((agent) => {
                    const unsupported =
                      transport === "sse" && !agent.supportsSse;
                    const on = selectedAgents.includes(agent.id);
                    return (
                      <button
                        key={agent.id}
                        type="button"
                        disabled={unsupported}
                        className="inline-flex items-center gap-1.5 px-2.5 h-[24px] rounded-full text-[11.5px] font-medium transition-colors cursor-pointer disabled:opacity-35 disabled:cursor-not-allowed"
                        style={{
                          background: on ? "var(--card-2)" : "transparent",
                          border: on
                            ? "1px solid var(--line)"
                            : "1px solid var(--line-2)",
                          color: on ? "var(--fg)" : "var(--muted)",
                        }}
                        title={
                          unsupported
                            ? `${agent.name} 原生不支持 SSE 协议`
                            : agent.mcpPath
                        }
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
            </>
          )}
        </div>

        <div
          className="px-5 py-3 flex items-center justify-between gap-2 shrink-0"
          style={{ borderTop: "1px solid var(--line-2)" }}
        >
          <label className="inline-flex items-center gap-2 text-xs cursor-pointer">
            <button
              type="button"
              role="switch"
              aria-checked={enabled}
              className={`mg-switch ${enabled ? "on" : ""}`}
              onClick={() => setEnabled((v) => !v)}
            />
            <span>保存后立即启用并同步</span>
          </label>
          <div className="flex items-center gap-2">
            <button type="button" className="mg-pill" onClick={onClose}>
              取消
            </button>
            <button
              type="button"
              disabled={saving || loading || !name.trim()}
              className="mg-pill mg-pill-primary px-4"
              onClick={() => void handleSubmit()}
            >
              {saving ? "保存并同步…" : "保存并同步"}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
