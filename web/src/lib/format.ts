const AVATAR_PALETTE = [
  '#2c6bed',
  '#0891b2',
  '#059669',
  '#7c3aed',
  '#d97706',
  '#db2777',
  '#0d9488',
  '#4f46e5',
];

const SENDER_PALETTE = [
  '#60a5fa',
  '#34d399',
  '#f472b6',
  '#fbbf24',
  '#a78bfa',
  '#2dd4bf',
  '#fb923c',
  '#38bdf8',
];

function hashId(id: string): number {
  let h = 0;
  for (let i = 0; i < id.length; i++) h = (h * 31 + id.charCodeAt(i)) | 0;
  return Math.abs(h);
}

export function avatarColor(id: string): string {
  return AVATAR_PALETTE[hashId(id) % AVATAR_PALETTE.length];
}

export function senderColor(id: string): string {
  return SENDER_PALETTE[hashId(id) % SENDER_PALETTE.length];
}

export function initials(title: string): string {
  const words = title
    .trim()
    .split(/[\s/|<>&–—\-+]+/)
    .map((w) => w.replace(/^[^\p{L}\p{N}]+|[^\p{L}\p{N}]+$/gu, ''))
    .filter((w) => w.length > 0 && w.toLowerCase() !== 'x');
  if (words.length >= 2) {
    return (Array.from(words[0])[0] + Array.from(words[1])[0]).toUpperCase();
  }
  if (words.length === 1) {
    return Array.from(words[0]).slice(0, 2).join('').toUpperCase();
  }
  return Array.from(title.trim()).slice(0, 2).join('').toUpperCase() || '?';
}

export function formatDayLabel(ts: number): string {
  const d = new Date(ts);
  const now = new Date();
  if (d.toDateString() === now.toDateString()) return 'Today';
  const yesterday = new Date(now);
  yesterday.setDate(now.getDate() - 1);
  if (d.toDateString() === yesterday.toDateString()) return 'Yesterday';
  const sameYear = d.getFullYear() === now.getFullYear();
  return d.toLocaleDateString([], {
    weekday: 'short',
    month: 'short',
    day: 'numeric',
    ...(sameYear ? {} : { year: 'numeric' }),
  });
}

export function sameCalendarDay(a: number, b: number): boolean {
  const da = new Date(a);
  const db = new Date(b);
  return (
    da.getFullYear() === db.getFullYear() &&
    da.getMonth() === db.getMonth() &&
    da.getDate() === db.getDate()
  );
}
