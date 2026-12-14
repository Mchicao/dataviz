import type { RemoteDurableVersion } from '../authoring/types';
import { connectionCopy } from './copy';
import type { ConnectionsLocale } from './copy';
import { decodeRefreshRuns, decodeRefreshSchedule, decodeRefreshSchedules } from './refresh';
import type { RefreshScheduleDraft } from './refresh';

export interface ManagedSource {
  id: string;
  name: string;
  row_count: number;
  schema: { name: string; physical_type: string; nullable: boolean }[];
  refresh_modes: string[];
}

export interface CsvColumn {
  name: string;
  physical_type: 'string' | 'int64' | 'decimal' | 'boolean' | 'date';
  nullable: boolean;
  precision?: number;
  scale?: number;
}

export interface CsvPreview { schema: CsvColumn[]; row_count: number }

export interface PostgresProfile { id: string; source_id: string; name: string }

export interface ConnectionState {
  base_version: number;
  base_checksum: string;
  status: 'ready' | 'requires_snapshot_backfill';
  sources: ManagedSource[];
  max_import_bytes: number;
  postgres_status?: 'configured' | 'unconfigured';
  postgres_profiles?: PostgresProfile[];
  dataset_refresh_status?: 'configured' | 'unconfigured';
}

export interface ImportResult {
  version: RemoteDurableVersion;
  replayed: boolean;
  source_rows?: number;
  target_rows?: number;
}

export interface ConnectionsConfig {
  apiBaseUrl: string;
  projectId: string;
  getAccessToken: () => string | Promise<string>;
  fetchImpl?: typeof fetch;
  locale?: ConnectionsLocale;
}

const record = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);
const positiveInteger = (value: unknown): value is number => Number.isSafeInteger(value) && Number(value) > 0;
const checksum = (value: unknown): value is string => typeof value === 'string' && /^[a-f0-9]{64}$/.test(value);

function managedSource(value: unknown): value is ManagedSource {
  return record(value) && typeof value.id === 'string' && typeof value.name === 'string'
    && Number.isSafeInteger(value.row_count) && Number(value.row_count) >= 0
    && Array.isArray(value.refresh_modes) && value.refresh_modes.every((mode: unknown) => typeof mode === 'string')
    && Array.isArray(value.schema) && value.schema.every((field: unknown) => record(field)
      && typeof field.name === 'string' && typeof field.physical_type === 'string' && typeof field.nullable === 'boolean');
}

function postgresProfile(value: unknown): value is PostgresProfile {
  return record(value) && typeof value.id === 'string' && typeof value.source_id === 'string' && typeof value.name === 'string';
}

function connectionState(value: unknown, locale?: ConnectionsLocale): ConnectionState {
  if (!record(value) || !positiveInteger(value.base_version) || !checksum(value.base_checksum)
    || !positiveInteger(value.max_import_bytes)
    || (value.status !== 'ready' && value.status !== 'requires_snapshot_backfill')
    || (value.postgres_status !== undefined && value.postgres_status !== 'configured' && value.postgres_status !== 'unconfigured')
    || (value.dataset_refresh_status !== undefined && value.dataset_refresh_status !== 'configured' && value.dataset_refresh_status !== 'unconfigured')
    || (value.postgres_status === 'configured' && !Array.isArray(value.postgres_profiles))
    || (value.postgres_profiles !== undefined && (!Array.isArray(value.postgres_profiles)
      || !value.postgres_profiles.every(postgresProfile)))
    || !Array.isArray(value.sources) || !value.sources.every(managedSource)) {
    throw new Error(connectionCopy(locale).invalidSchema);
  }
  return { base_version: value.base_version, base_checksum: value.base_checksum,
    max_import_bytes: value.max_import_bytes, status: value.status, sources: value.sources,
    postgres_status: value.postgres_status ?? 'unconfigured',
    postgres_profiles: value.postgres_profiles ?? [], dataset_refresh_status: value.dataset_refresh_status ?? 'unconfigured' };
}

function importResult(value: unknown, projectId: string, locale?: ConnectionsLocale): ImportResult {
  const copy = connectionCopy(locale);
  if (!record(value) || typeof value.replayed !== 'boolean' || !record(value.version)) {
    throw new Error(copy.unconfirmedVersion);
  }
  const version = value.version;
  if (typeof version.id !== 'string' || version.project_id !== projectId
    || !positiveInteger(version.version_number) || !checksum(version.checksum)
    || typeof version.is_active !== 'boolean' || typeof version.created_at !== 'string') {
    throw new Error(copy.wrongProject);
  }
  if (!value.replayed && (!Number.isSafeInteger(value.source_rows) || Number(value.source_rows) < 0
      || value.source_rows !== value.target_rows)) {
    throw new Error(copy.invalidCounts);
  }
  return { version: { id: version.id, project_id: projectId, version_number: version.version_number,
    checksum: version.checksum, is_active: version.is_active, created_at: version.created_at },
    replayed: value.replayed,
    ...(typeof value.source_rows === 'number' ? { source_rows: value.source_rows, target_rows: value.source_rows } : {}) };
}

export class ConnectionsApi {
  private readonly config: ConnectionsConfig;

  constructor(config: ConnectionsConfig) { this.config = config; }

  private async request(path: string, signal: AbortSignal, init?: RequestInit,
    resource: 'tabular-sources' | 'dataset-refresh-schedules' = 'tabular-sources'): Promise<unknown> {
    const token = await this.config.getAccessToken();
    if (!token.trim()) { throw new Error(connectionCopy(this.config.locale).signIn); }
    signal.throwIfAborted();
    const response = await (this.config.fetchImpl ?? fetch)(`${this.config.apiBaseUrl.replace(/\/$/, '')}/api/projects/${encodeURIComponent(this.config.projectId)}/${resource}${path}`, {
      ...init, signal, cache: 'no-store', credentials: 'omit', redirect: 'error', headers: { ...init?.headers, Authorization: `Bearer ${token}` },
    });
    const body: unknown = await response.json().catch(() => null);
    if (!response.ok) {
      if (response.status === 409 && record(body) && body.error === 'TABULAR_CONFLICT') {
        throw Object.assign(new Error(connectionCopy(this.config.locale).tabularConflict), { code: 'TABULAR_CONFLICT' });
      }
      if (record(body) && body.error === 'POSTGRES_SOURCES_UNCONFIGURED') {
        throw new Error(connectionCopy(this.config.locale).postgresUnconfigured);
      }
      if (record(body) && body.error === 'POSTGRES_SCHEMA_DRIFT') {
        throw new Error(connectionCopy(this.config.locale).postgresSchemaDrift);
      }
      throw new Error(connectionCopy(this.config.locale).http(response.status));
    }
    return body;
  }

  async discover(signal: AbortSignal): Promise<ConnectionState> {
    return connectionState(await this.request('', signal), this.config.locale);
  }

  async schedules(signal: AbortSignal) {
    return decodeRefreshSchedules(await this.request('', signal, undefined, 'dataset-refresh-schedules'), this.config.projectId);
  }
  async saveSchedule(draft: RefreshScheduleDraft, signal: AbortSignal) {
    const saved = decodeRefreshSchedule(await this.request('', signal, { method: 'POST', body: JSON.stringify(draft),
      headers: { 'Content-Type': 'application/json' } }, 'dataset-refresh-schedules'), this.config.projectId);
    if (saved.profile_id !== draft.profile_id || saved.interval_seconds !== draft.interval_seconds || !saved.enabled) { throw new Error('Unconfirmed schedule'); }
    return saved;
  }
  async cancelSchedule(scheduleId: string, signal: AbortSignal) {
    const saved = decodeRefreshSchedule(await this.request(`/${encodeURIComponent(scheduleId)}/cancel`, signal,
      { method: 'POST' }, 'dataset-refresh-schedules'), this.config.projectId);
    if (saved.id !== scheduleId || saved.enabled) { throw new Error('Unconfirmed cancellation'); }
    return saved;
  }
  async refreshRuns(scheduleId: string, signal: AbortSignal) {
    return decodeRefreshRuns(await this.request(`/${encodeURIComponent(scheduleId)}/runs?limit=20`, signal,
      undefined, 'dataset-refresh-schedules'), this.config.projectId, scheduleId);
  }

  async postgres(profileId: string, mode: 'import' | 'refresh', base: Pick<ConnectionState, 'base_version' | 'base_checksum'>,
    idempotencyKey: string, signal: AbortSignal): Promise<ImportResult> {
    return importResult(await this.request('/postgres', signal, { method: 'POST',
      body: JSON.stringify({ profile_id: profileId, mode, base_version: base.base_version, base_checksum: base.base_checksum }),
      headers: { 'Content-Type': 'application/json', 'Idempotency-Key': idempotencyKey } }), this.config.projectId, this.config.locale);
  }

  async preview(file: Blob, signal: AbortSignal): Promise<CsvPreview> {
    const body = await this.request('/preview', signal, { method: 'POST', body: file, headers: { 'Content-Type': 'text/csv' } });
    if (!record(body) || !Number.isSafeInteger(body.row_count) || Number(body.row_count) < 0
      || !Array.isArray(body.schema) || body.schema.length === 0 || body.schema.length > 128) {
      throw new Error(connectionCopy(this.config.locale).invalidSchema);
    }
    const schema: CsvColumn[] = body.schema.map((field: unknown) => {
      if (!record(field) || typeof field.name !== 'string' || field.physical_type !== 'string' || typeof field.nullable !== 'boolean') {
        throw new Error(connectionCopy(this.config.locale).invalidSchema);
      }
      return { name: field.name, physical_type: 'string', nullable: field.nullable };
    });
    return { schema, row_count: Number(body.row_count) };
  }

  async create(sourceId: string, file: Blob, schema: CsvColumn[], base: Pick<ConnectionState, 'base_version' | 'base_checksum'>,
    idempotencyKey: string, signal: AbortSignal): Promise<ImportResult> {
    const query = new URLSearchParams({ source_id: sourceId, schema: JSON.stringify(schema), base_version: String(base.base_version), base_checksum: base.base_checksum });
    return importResult(await this.request(`/create?${query}`, signal, { method: 'POST', body: file,
      headers: { 'Content-Type': 'text/csv', 'Idempotency-Key': idempotencyKey } }), this.config.projectId, this.config.locale);
  }

  async reimport(sourceId: string, file: Blob, base: Pick<ConnectionState, 'base_version' | 'base_checksum'>,
    idempotencyKey: string, signal: AbortSignal): Promise<ImportResult> {
    const query = new URLSearchParams({ base_version: String(base.base_version), base_checksum: base.base_checksum });
    const body = await this.request(`/${encodeURIComponent(sourceId)}/reimport?${query}`, signal, {
      method: 'POST', body: file, headers: { 'Content-Type': 'text/csv', 'Idempotency-Key': idempotencyKey },
    });
    return importResult(body, this.config.projectId, this.config.locale);
  }
}
