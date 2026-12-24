import { useLayoutEffect, useRef, useState } from "react";

export interface SegmentedOption<T extends string> {
  value: T;
  label: string;
  count?: number | string;
}

interface Props<T extends string> {
  options: SegmentedOption<T>[];
  value: T;
  onChange: (value: T) => void;
  variant?: "track" | "ghost";
}

export function SegmentedControl<T extends string>({
  options,
  value,
  onChange,
  variant = "track",
}: Props<T>) {
  const containerRef = useRef<HTMLDivElement>(null);
  const [thumb, setThumb] = useState<{ left: number; width: number }>({
    left: 0,
    width: 0,
  });

  useLayoutEffect(() => {
    const sync = () => {
      const root = containerRef.current;
      if (!root) return;
      const active = root.querySelector<HTMLButtonElement>(
        `button[data-val="${value}"]`,
      );
      if (!active) return;
      setThumb({ left: active.offsetLeft - 2, width: active.offsetWidth });
    };
    sync();
    window.addEventListener("resize", sync);
    return () => window.removeEventListener("resize", sync);
  }, [value, options]);

  return (
    <div
      ref={containerRef}
      className={`mg-seg max-w-full overflow-x-auto ${variant === "ghost" ? "mg-seg-ghost" : ""}`}
      role="tablist"
    >
      {thumb.width > 0 && (
        <div
          className="mg-seg-thumb"
          style={{
            width: `${thumb.width}px`,
            transform: `translateX(${thumb.left}px)`,
          }}
        />
      )}
      {options.map((opt) => (
        <button
          key={opt.value}
          type="button"
          role="tab"
          aria-selected={opt.value === value}
          data-val={opt.value}
          onClick={() => onChange(opt.value)}
          className={`mg-seg-btn ${opt.value === value ? "active" : ""}`}
        >
          {opt.label}
          {opt.count !== undefined && (
            <span className="ml-1 opacity-60 font-mono-num">{opt.count}</span>
          )}
        </button>
      ))}
    </div>
  );
}
