import { useState } from "react";
import { X } from "lucide-react";

interface Props {
  open: boolean;
  onClose: () => void;
  onSubmit: (payload: {
    email: string;
    planType: string;
    note?: string;
  }) => Promise<void>;
}

export function ManualAntigravityAccountModal({
  open,
  onClose,
  onSubmit,
}: Props) {
  const [email, setEmail] = useState("");
  const [plan, setPlan] = useState("Google AI Pro");
  const [note, setNote] = useState("");
  const [saving, setSaving] = useState(false);

  if (!open) return null;

  const handleSave = async () => {
    setSaving(true);
    try {
      await onSubmit({
        email,
        planType: plan,
        note: note || undefined,
      });
      setEmail("");
      setNote("");
      onClose();
    } finally {
      setSaving(false);
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center p-4 mg-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget && !saving) onClose();
      }}
    >
      <div className="mg-sheet w-full max-w-[420px] overflow-hidden">
        <div className="px-5 pt-4 pb-3 flex items-center justify-between gap-2">
          <h2 className="text-sm font-semibold tracking-tight m-0">
            手动登记 Antigravity 账号
          </h2>
          <button
            type="button"
            className="mg-icon-btn"
            onClick={onClose}
            aria-label="关闭"
          >
            <X size={16} />
          </button>
        </div>
        <div className="px-5 pb-4 space-y-3 text-xs">
          <div className="space-y-1">
            <label
              className="block font-medium"
              style={{ color: "var(--muted)" }}
            >
              Google 邮箱
            </label>
            <input
              value={email}
              onChange={(e) => setEmail(e.target.value)}
              placeholder="user@example.com"
              className="mg-input w-full px-3 py-1.5"
            />
          </div>
          <div className="space-y-1">
            <label
              className="block font-medium"
              style={{ color: "var(--muted)" }}
            >
              订阅计划
            </label>
            <input
              value={plan}
              onChange={(e) => setPlan(e.target.value)}
              placeholder="Google AI Pro"
              className="mg-input w-full px-3 py-1.5"
            />
          </div>
          <div className="space-y-1">
            <label
              className="block font-medium"
              style={{ color: "var(--muted)" }}
            >
              备注（可选）
            </label>
            <input
              value={note}
              onChange={(e) => setNote(e.target.value)}
              placeholder="主力号 / 备用号"
              className="mg-input w-full px-3 py-1.5"
            />
          </div>
        </div>
        <div
          className="px-5 py-3 flex justify-end gap-2"
          style={{ borderTop: "1px solid var(--line-2)" }}
        >
          <button type="button" className="mg-pill" onClick={onClose}>
            取消
          </button>
          <button
            type="button"
            disabled={saving}
            className="mg-pill mg-pill-primary px-4"
            onClick={() => void handleSave()}
          >
            {saving ? "保存中…" : "保存账号"}
          </button>
        </div>
      </div>
    </div>
  );
}
