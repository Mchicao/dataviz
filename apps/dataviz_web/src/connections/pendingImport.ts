export interface PendingImport { id: string; name: string }

export function pendingImportKey(principal: { id: string; tenantId: string }, projectId: string): string {
  return `dataviz:import:${JSON.stringify([principal.tenantId, principal.id, projectId])}`;
}

export function readPendingImport(key: string): PendingImport | null {
  try {
    const value: unknown = JSON.parse(sessionStorage.getItem(key) ?? 'null');
    if (typeof value !== 'object' || value === null || !('id' in value) || !('name' in value)) { return null; }
    const { id, name } = value;
    return typeof id === 'string' && id.length > 0 && id.length <= 200 && typeof name === 'string' ? { id, name } : null;
  } catch { return null; }
}

export function savePendingImport(key: string, value: PendingImport | null): void {
  try {
    if (value) { sessionStorage.setItem(key, JSON.stringify(value)); } else { sessionStorage.removeItem(key); }
  } catch { return; }
}
