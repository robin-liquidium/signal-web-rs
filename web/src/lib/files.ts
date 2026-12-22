// Keep in sync with backend limits in src/api/chat_routes.rs and inline allowlist in src/api/media_routes.rs.
export const MAX_ATTACHMENTS = 10;
export const MAX_TOTAL_UPLOAD_BYTES = 55 * 1024 * 1024; // 55 MiB

const PREVIEWABLE_IMAGE_TYPES = new Set([
  'image/jpeg',
  'image/png',
  'image/gif',
  'image/webp',
  'image/avif',
]);

const VIDEO_TYPES = new Set(['video/mp4', 'video/webm', 'video/quicktime']);
const AUDIO_TYPES = new Set([
  'audio/mpeg',
  'audio/mp4',
  'audio/aac',
  'audio/ogg',
  'audio/webm',
  'audio/wav',
]);

export type StagedFileKind = 'image' | 'video' | 'audio' | 'file';

export interface DataTransferLike {
  types?: ArrayLike<string> | readonly string[] | null;
  files?: ArrayLike<File> | readonly File[] | null;
  items?: ArrayLike<DataTransferItemLike> | readonly DataTransferItemLike[] | null;
}

export interface DataTransferItemLike {
  kind: string;
  getAsFile: () => File | null;
  webkitGetAsEntry?: () => { isDirectory?: boolean; isFile?: boolean } | null;
}

export function baseMimeType(ct: string | undefined | null): string {
  if (!ct) return '';
  return ct.split(';', 1)[0].trim().toLowerCase();
}

export function isPreviewableImage(file: Pick<File, 'type'>): boolean {
  return PREVIEWABLE_IMAGE_TYPES.has(baseMimeType(file.type));
}

export function stagedFileKind(file: Pick<File, 'type'>): StagedFileKind {
  const mime = baseMimeType(file.type);
  if (PREVIEWABLE_IMAGE_TYPES.has(mime)) return 'image';
  if (VIDEO_TYPES.has(mime) || mime.startsWith('video/')) return 'video';
  if (AUDIO_TYPES.has(mime) || mime.startsWith('audio/')) return 'audio';
  return 'file';
}

export function formatFileSize(bytes: number | null | undefined): string {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes) || bytes < 0) return '';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

/**
 * Returns true only when a drag event actually carries OS files, ignoring text or link drags.
 */
export function isFileDrag(dt: DataTransferLike | null | undefined): boolean {
  if (!dt?.types) return false;
  for (let i = 0; i < dt.types.length; i++) {
    if (dt.types[i] === 'Files') return true;
  }
  return false;
}

/**
 * Extracts dropped files while filtering out folders (directories) when webkitGetAsEntry is available.
 */
export function extractDroppedFiles(
  dt: DataTransferLike | null | undefined
): { files: File[]; skippedDirectories: number } {
  if (!dt) return { files: [], skippedDirectories: 0 };

  if (dt.items && dt.items.length > 0) {
    const files: File[] = [];
    let skippedDirectories = 0;
    let sawFileKind = false;

    for (let i = 0; i < dt.items.length; i++) {
      const item = dt.items[i];
      if (item.kind !== 'file') continue;
      sawFileKind = true;
      const entry = typeof item.webkitGetAsEntry === 'function' ? item.webkitGetAsEntry() : null;
      if (entry?.isDirectory) {
        skippedDirectories++;
        continue;
      }
      const file = item.getAsFile();
      if (file) files.push(file);
    }

    if (sawFileKind) {
      return { files, skippedDirectories };
    }
  }

  const fallback = dt.files ? Array.from(dt.files) : [];
  return { files: fallback, skippedDirectories: 0 };
}

export interface MergeStagedResult {
  added: File[];
  warnings: string[];
}

/**
 * Validates incoming files against backend constraints (non-empty, max 10 files, max 55 MiB total).
 */
export function validateIncomingFiles(
  existing: readonly Pick<File, 'size'>[],
  incoming: readonly File[]
): MergeStagedResult {
  const added: File[] = [];
  const warnings: string[] = [];

  let count = existing.length;
  let totalBytes = existing.reduce((sum, f) => sum + Math.max(0, f.size), 0);
  let emptySkipped = 0;
  let countSkipped = 0;
  let sizeSkipped = 0;

  for (const file of incoming) {
    if (file.size <= 0) {
      emptySkipped++;
      continue;
    }
    if (count >= MAX_ATTACHMENTS) {
      countSkipped++;
      continue;
    }
    if (totalBytes + file.size > MAX_TOTAL_UPLOAD_BYTES) {
      sizeSkipped++;
      continue;
    }
    added.push(file);
    count++;
    totalBytes += file.size;
  }

  if (emptySkipped > 0) {
    warnings.push(
      emptySkipped === 1 ? 'Skipped 1 empty file' : `Skipped ${emptySkipped} empty files`
    );
  }
  if (countSkipped > 0) {
    warnings.push(`Max ${MAX_ATTACHMENTS} attachments per message`);
  }
  if (sizeSkipped > 0) {
    warnings.push('Total attachment size exceeds 55 MB limit');
  }

  return { added, warnings };
}
