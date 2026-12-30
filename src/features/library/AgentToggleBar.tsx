import type { LibraryAgentInfo } from "../../types/domain";

interface Props {
  agents: LibraryAgentInfo[];
  selected: string[];
  disabled?: boolean;
  transport?: string;
  kind: "mcp" | "skill";
  onChange: (nextAgents: string[]) => void;
  showAllButton?: boolean;
}

/** Switchyard-native quiet monochrome agent toggle strip matching quota/status pills in Codex & Antigravity views. */
export function AgentToggleBar({
  agents,
  selected,
  disabled = false,
  transport,
  kind,
  onChange,
  showAllButton = true,
}: Props) {
  const compatibleAgents = agents.filter(
    (a) => !(kind === "mcp" && transport === "sse" && !a.supportsSse),
  );
  const allSelected =
    compatibleAgents.length > 0 &&
    compatibleAgents.every((a) => selected.includes(a.id));

  const toggleOne = (agentId: string) => {
    const next = selected.includes(agentId)
      ? selected.filter((id) => id !== agentId)
      : [...selected, agentId];
    onChange(next);
  };

  const toggleAll = () => {
    if (allSelected) {
      onChange([]);
    } else {
      onChange(compatibleAgents.map((a) => a.id));
    }
  };

  return (
    <div className="flex flex-wrap items-center gap-1.5">
      {showAllButton && compatibleAgents.length > 1 && (
        <button
          type="button"
          disabled={disabled}
          className="inline-flex items-center px-2 h-[22px] rounded-full text-[11px] font-medium transition-colors cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
          style={{
            background: allSelected ? "var(--pill-hover)" : "transparent",
            border: "1px solid var(--line-2)",
            color: allSelected ? "var(--fg)" : "var(--muted)",
          }}
          title={allSelected ? "取消全部 Agent" : "为全部兼容 Agent 开启"}
          onClick={toggleAll}
        >
          全部
        </button>
      )}
      {agents.map((agent) => {
        const unsupportedSse =
          kind === "mcp" && transport === "sse" && !agent.supportsSse;
        const active = selected.includes(agent.id);
        const tooltip = unsupportedSse
          ? `${agent.name} 原生不支持 SSE 协议`
          : kind === "skill" && agent.requiresSkillCopy
            ? `${agent.name} · ${active ? "已开启" : "未开启"}（实拷贝同步至 ${agent.skillsDir}）`
            : `${agent.name} · ${active ? "已开启" : "未开启"}（${kind === "mcp" ? agent.mcpPath : agent.skillsDir}）`;

        return (
          <button
            key={agent.id}
            type="button"
            disabled={disabled || unsupportedSse}
            title={tooltip}
            onClick={() => toggleOne(agent.id)}
            className="inline-flex items-center gap-1.5 px-2.5 h-[22px] rounded-full text-[11px] font-medium transition-colors cursor-pointer disabled:opacity-35 disabled:cursor-not-allowed"
            style={{
              background: active ? "var(--card-2)" : "transparent",
              border: active
                ? "1px solid var(--line)"
                : "1px solid var(--line-2)",
              color: active ? "var(--fg)" : "var(--placeholder)",
            }}
          >
            <span
              className="w-1.5 h-1.5 rounded-full shrink-0"
              style={{
                background: active
                  ? "var(--green)"
                  : "color-mix(in srgb, var(--fg) 18%, transparent)",
              }}
            />
            <span>{agent.shortLabel}</span>
          </button>
        );
      })}
    </div>
  );
}
