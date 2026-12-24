import type { ReactNode } from "react";

interface Props {
  icon: ReactNode;
  title: string;
  description: string;
  action?: ReactNode;
  compact?: boolean;
}

export function EmptyState({
  icon,
  title,
  description,
  action,
  compact = false,
}: Props) {
  return (
    <div
      className={`flex flex-col items-center justify-center text-center px-6 ${
        compact ? "py-7" : "flex-1 py-10 pb-12"
      }`}
    >
      <div
        className="w-10 h-10 rounded-full flex items-center justify-center mb-3"
        style={{
          background: "var(--pill)",
          color: "var(--muted)",
        }}
      >
        {icon}
      </div>
      <div className="text-sm font-medium">{title}</div>
      <p
        className="text-xs mt-1 mb-0 max-w-[320px] leading-relaxed"
        style={{ color: "var(--muted)" }}
      >
        {description}
      </p>
      {action && <div className="mt-4 flex flex-wrap items-center justify-center gap-2">{action}</div>}
    </div>
  );
}
