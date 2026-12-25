export function formatResetTime(iso: string | null | undefined): string {
  if (!iso) return "";
  const target = new Date(iso).getTime();
  if (Number.isNaN(target)) return "";
  const diffSec = Math.floor((target - Date.now()) / 1000);
  if (diffSec <= 0) return "now";
  const days = Math.floor(diffSec / 86400);
  const hours = Math.floor((diffSec % 86400) / 3600);
  const mins = Math.floor((diffSec % 3600) / 60);
  if (days > 0) return hours > 0 ? `${days}d ${hours}h` : `${days}d`;
  if (hours > 0) return mins > 0 ? `${hours}h ${mins}m` : `${hours}h`;
  return `${mins}m`;
}

export function statusDotColor(pct: number | null | undefined): string {
  if (pct === null || pct === undefined) return "var(--placeholder)";
  if (pct <= 15) return "var(--red)";
  if (pct <= 35) return "var(--amber)";
  return "var(--green)";
}

export function formatBytes(bytes: number): string {
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  return `${bytes} B`;
}

export function maskEmail(email: string, masked: boolean): string {
  if (!masked || !email) return email;
  const [user, domain] = email.split("@");
  if (!domain) return "••••••";
  return `${user.slice(0, 2)}•••@${domain.slice(0, 2)}•••`;
}

export function maskUrl(url: string, masked: boolean): string {
  if (!masked || !url) return url;
  return url.replace(/(https?:\/\/)[^/]+/, "$1••••••");
}
