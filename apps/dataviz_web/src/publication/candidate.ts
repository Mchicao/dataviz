import type { RemotePublicationCandidate } from '../authoring/types';

export function record(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) { throw new Error('Invalid publication evidence'); }
  return value as Record<string, unknown>;
}
export function text(value: unknown): string {
  if (typeof value !== 'string' || !value.trim()) { throw new Error('Invalid publication identity'); }
  return value;
}
export function positive(value: unknown): number {
  if (typeof value !== 'number' || !Number.isSafeInteger(value) || value < 1) { throw new Error('Invalid publication version'); }
  return value;
}
export function nullableVersion(value: unknown): number | null { return value === null ? null : positive(value); }
export function sha(value: unknown): string {
  if (typeof value !== 'string' || !/^[a-f0-9]{64}$/.test(value)) { throw new Error('Invalid publication digest'); }
  return value;
}

export function decodeCandidate(value: unknown, project: string, target?: number): RemotePublicationCandidate {
  const row = record(value);
  if (row.project_id !== project || (target !== undefined && row.target_version !== target)
    || (row.kind !== 'publish' && row.kind !== 'rollback')) { throw new Error('Publication candidate does not match this project/version'); }
  const requestedAt = text(row.requested_at);
  if (!Number.isFinite(Date.parse(requestedAt))) { throw new Error('Invalid publication date'); }
  return {
    diff_sha256: sha(row.diff_sha256), expected_published_version: nullableVersion(row.expected_published_version),
    id: text(row.id), kind: row.kind, project_id: project, requested_at: requestedAt,
    requested_by: text(row.requested_by), target_checksum: sha(row.target_checksum), target_version: positive(row.target_version),
  };
}
