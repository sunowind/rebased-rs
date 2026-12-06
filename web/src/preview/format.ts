// Small presentation helpers shared by the file viewer and the rich media preview
// (byte sizes on the binary / oversized / image metadata notices).

/** Human readable byte size ("1.4 MB"), for the binary / oversized / image metadata notices. */
export function formatBytes(size: number): string {
  if (!Number.isFinite(size) || size < 0) return '';
  if (size < 1024) return `${size} B`;
  const units = ['KB', 'MB', 'GB'];
  let value = size / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return `${value >= 10 ? Math.round(value) : value.toFixed(1)} ${units[unit]}`;
}

/** Error text of a rejected RPC / render, for the inline notices. */
export function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}
