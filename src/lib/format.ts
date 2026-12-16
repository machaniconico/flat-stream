export function formatClock(ms: number) {
  const total = Math.max(0, Math.floor(ms / 1000));
  const pad = (value: number) => String(value).padStart(2, "0");
  return `${pad(Math.floor(total / 3600))}:${pad(Math.floor(total / 60) % 60)}:${pad(total % 60)}`;
}

export const formatDb = (db: number) =>
  db <= -96 ? "-∞" : `${db > 0 ? "+" : ""}${db.toFixed(1)}`;
