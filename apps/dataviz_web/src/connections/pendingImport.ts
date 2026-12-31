import type { UploadedSource } from './upload';
import { UploadError } from './uploadError';

export interface PendingStart { source: UploadedSource; version: string; key: string }
export type PendingImport = { id: string; name: string } | { start: PendingStart; name: string };

function validStart(value: unknown): value is PendingStart {
  if (!value || typeof value !== 'object' || !('key' in value) || !('version' in value) || !('source' in value)) { return false; }
  const { source, version, key } = value;
  return typeof key === 'string' && /^[a-f0-9-]{36}$/i.test(key)
    && typeof version === 'string' && version.length > 0 && version.length <= 200 && !['.', '..'].includes(version)
    && typeof source === 'object' && source !== null && 'source_key' in source && 'source_name' in source && 'source_kind' in source
    && typeof source.source_key === 'string' && source.source_key.length > 0 && source.source_key.length <= 2048
    && typeof source.source_name === 'string' && source.source_name.length <= 512
    && (source.source_kind === 'tableau' || source.source_kind === 'power_bi');
}

export function pendingImportKey(principal: { id: string; tenantId: string }, projectId: string): string {
  return `dataviz:import:${JSON.stringify([principal.tenantId, principal.id, projectId])}`;
}

export function readPendingImport(key: string): PendingImport | null {
  try {
    const value: unknown = JSON.parse(sessionStorage.getItem(key) ?? 'null');
    if (typeof value !== 'object' || value === null || !('name' in value) || typeof value.name !== 'string') { return null; }
    if ('start' in value && validStart(value.start)) { return { start: value.start, name: value.name }; }
    if (!('id' in value)) { return null; }
    const { id, name } = value;
    return typeof id === 'string' && id.length > 0 && id.length <= 200 && typeof name === 'string' ? { id, name } : null;
  } catch { return null; }
}

export function savePendingImport(key: string, value: PendingImport | null): void {
  try {
    if (value) { sessionStorage.setItem(key, JSON.stringify(value)); } else { sessionStorage.removeItem(key); }
  } catch { throw new UploadError('IMPORT_STORAGE_UNAVAILABLE'); }
}
