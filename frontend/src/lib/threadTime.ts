export function formatThreadAge(date?: string | number | null): string {
  if (!date && date !== 0) return "";
  let timestamp = Number(date);
  if (typeof date === "string" && !(timestamp > 0)) {
    timestamp = new Date(date).getTime();
  } else if (timestamp <= 1e12) {
    timestamp *= 1000;
  }
  if (!timestamp) return "";

  const minutes = Math.floor((Date.now() - timestamp) / 60000);
  if (minutes < 1) return "now";
  if (minutes < 60) return `${minutes}m ago`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h ago`;
  const days = Math.floor(hours / 24);
  if (days < 30) return `${days}d ago`;
  const months = Math.floor(days / 30);
  if (months < 12) return `${months}mo ago`;
  return `${Math.floor(months / 12)}y ago`;
}
