import type { RemoteDurableVersion } from '../authoring/types';
import { connectionCopy } from './copy';
import type { ConnectionsLocale } from './copy';
import { decodeRefreshRuns, decodeRefreshSchedule, decodeRefreshSchedules } from './refresh';
import type { RefreshScheduleDraft } from './refresh';
import { decodeMigratedReport, decodeSkippedByTable, decodeSkippedColumns } from './migrated';
import type { MigratedReport, SkippedColumn } from './migrated';
import { decodeSourceQueries } from './sourceCode';
import type { SourceCode } from './sourceCode';
import { stepReason, validSample, validStep } from './preparation';
import type { Preparation, Step } from './preparation';

interface ManagedSource {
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

export interface ModelTable {
  entity: string;
  columns: { name: string; aliases: string[]; data_type: string; nullable: boolean }[];
}

function modelTable(value: unknown): value is ModelTable {
  return record(value) && typeof value.entity === 'string' && !!value.entity
    && Array.isArray(value.columns) && value.columns.length > 0
    && value.columns.every((column: unknown) => record(column) && typeof column.name === 'string'
      && typeof column.data_type === 'string' && typeof column.nullable === 'boolean'
      && Array.isArray(column.aliases) && column.aliases.every((alias: unknown) => typeof alias === 'string'));
}

export interface ConnectionState {
  model_tables?: ModelTable[];
  base_version: number;
  base_checksum: string;
  status: 'ready' | 'requires_snapshot_backfill';
  sources: ManagedSource[];
  max_import_bytes: number;
  postgres_status?: 'configured' | 'unconfigured';
  postgres_profiles?: PostgresProfile[];
  dataset_refresh_status?: 'configured' | 'unconfigured';
  migrated_sources?: number;
  migration_warnings?: number;
  migration_review?: number;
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
    || (value.model_tables !== undefined && (!Array.isArray(value.model_tables) || !value.model_tables.every(modelTable)))
    || (value.status !== 'ready' && value.status !== 'requires_snapshot_backfill')
    || (value.postgres_status !== undefined && value.postgres_status !== 'configured' && value.postgres_status !== 'unconfigured')
    || (value.dataset_refresh_status !== undefined && value.dataset_refresh_status !== 'configured' && value.dataset_refresh_status !== 'unconfigured')
    || (value.postgres_status === 'configured' && !Array.isArray(value.postgres_profiles))
    || (value.postgres_profiles !== undefined && (!Array.isArray(value.postgres_profiles)
      || !value.postgres_profiles.every(postgresProfile)))
    || (value.migrated_sources !== undefined && !positiveInteger(value.migrated_sources))
    || (value.migration_warnings !== undefined && !positiveInteger(value.migration_warnings))
    || (value.migration_review !== undefined && value.migration_review !== 0 && !positiveInteger(value.migration_review))
    || !Array.isArray(value.sources) || !value.sources.every(managedSource)) {
    throw new Error(connectionCopy(locale).invalidSchema);
  }
  return { base_version: value.base_version, base_checksum: value.base_checksum,
    ...(value.model_tables === undefined ? {} : { model_tables: value.model_tables }),
    max_import_bytes: value.max_import_bytes, status: value.status, sources: value.sources,
    postgres_status: value.postgres_status ?? 'unconfigured',
    postgres_profiles: value.postgres_profiles ?? [], dataset_refresh_status: value.dataset_refresh_status ?? 'unconfigured',
    ...(value.migrated_sources === undefined ? {} : { migrated_sources: value.migrated_sources }),
    ...(value.migration_warnings === undefined ? {} : { migration_warnings: value.migration_warnings }),
    ...(value.migration_review === undefined
      ? value.migration_review_complete === true ? { migration_review: 0 } : {}
      : { migration_review: value.migration_review }) };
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

export const isTabularConflict = (error: unknown): error is Error =>
  error instanceof Error && 'code' in error && error.code === 'TABULAR_CONFLICT';

export class ConnectionsApi {
  private readonly config: ConnectionsConfig;

  constructor(config: ConnectionsConfig) { this.config = config; }

  private async request(path: string, signal: AbortSignal, init?: RequestInit,
    resource: 'tabular-sources' | 'dataset-refresh-schedules' | 'data-sources' = 'tabular-sources'): Promise<unknown> {
    const token = await this.config.getAccessToken();
    if (!token.trim()) { throw new Error(connectionCopy(this.config.locale).signIn); }
    signal.throwIfAborted();
    const response = await (this.config.fetchImpl ?? fetch)(`${this.config.apiBaseUrl.replace(/\/$/, '')}/api/projects/${encodeURIComponent(this.config.projectId)}/${resource}${path}`, {
      ...init, signal, cache: 'no-store', credentials: 'omit', redirect: 'error', headers: { ...init?.headers, Authorization: `Bearer ${token}` },
    });
    const body: unknown = await response.json().catch(() => null);
    if (!response.ok) {
      const texts = connectionCopy(this.config.locale);
      const fail = (message: string, code?: string): never => { throw Object.assign(new Error(message), { status: response.status, ...(code ? { code } : {}) }); };
      if (response.status === 409 && record(body) && body.error === 'TABULAR_CONFLICT') { fail(texts.tabularConflict, 'TABULAR_CONFLICT'); }
      if (record(body) && body.error === 'POSTGRES_SOURCES_UNCONFIGURED') { fail(texts.postgresUnconfigured); }
      if (record(body) && body.error === 'POSTGRES_SCHEMA_DRIFT') { fail(texts.postgresSchemaDrift); }
      if (record(body) && body.error === 'WORKER_TENANT_UNSERVED') { fail(texts.upload.errors.WORKER_TENANT_UNSERVED, body.error); }
      if (resource === 'data-sources' && record(body) && typeof body.error === 'string') {
        const reason = texts.migrated.errors[body.error];
        const table = typeof body.detail === 'string' && body.detail ? `${body.detail}: ` : '';
        if (reason) { fail(`${table}${reason}`, body.error); }
      }
      if (record(body) && body.error === 'DATA_SOURCES_BUSY') { fail(texts.migrated.errors.DATA_SOURCES_BUSY); }
      if (record(body) && body.error === 'UPLOAD_NOT_FOUND') { fail(texts.uploadNotFound, 'UPLOAD_NOT_FOUND'); }
      if (path.startsWith('/bind?') && record(body) && body.error === 'INVALID_MODEL_CSV' && typeof body.detail === 'string') {
        const detail = body.detail;
        if (this.config.locale === 'es') {
          fail(detail.replace(/^Missing CSV columns: /, 'Faltan columnas en el CSV: ')
            .replace(/^CSV row (\d+), column (.*): expected (.*)\.$/, 'Fila $1, columna $2 del CSV. Se esperaba $3.')
            .replace(/^Ambiguous CSV header for (.*)\. Use one distinct header per model column\.$/, 'Encabezado ambiguo para $1. Usa un encabezado distinto por columna.')
            .replace('Include a header and at least one data row.', 'Incluye encabezados y al menos una fila de datos.'));
        }
        fail(detail);
      }
      if (response.status === 413 && resource === 'tabular-sources') {
        if (path === '/postgres') { fail(texts.postgresBudget); }
        const es = this.config.locale === 'es';
        if (path === '/prepare') {
          fail(es ? 'La preparación admite hasta 8 MiB y 100.000 filas. Reduce los datos o los pasos.' : 'Preparation accepts up to 8 MiB and 100,000 rows. Reduce the data or steps.');
        }
        fail(es ? 'El CSV supera los límites de importación. Máximo de 64 MiB, 1.000.000 de filas, 128 columnas y 1 MiB por celda. Reduce los datos si se supera el límite de memoria o tiempo.'
          : 'CSV import limit exceeded. Maximum 64 MiB, 1,000,000 rows, 128 columns and 1 MiB per cell. Reduce the data if memory or time limits are exceeded.');
      }
      const message = texts.http(response.status);
      if (path === '/prepare' && record(body) && typeof body.error === 'string' && [400, 422].includes(response.status)) {
        const index = body.step_index;
        const prefix = typeof index === 'number' && Number.isSafeInteger(index) && index >= 0 && index < 64
          ? `${this.config.locale === 'es' ? 'Paso' : 'Step'} ${index + 1}: ` : '';
        fail(`${prefix}${stepReason(body.error, this.config.locale ?? 'en') || message}`);
      }
      fail(message);
    }
    return body;
  }

  async discover(signal: AbortSignal): Promise<ConnectionState> {
    return connectionState(await this.request('', signal), this.config.locale);
  }

  private prepare(body: object, signal: AbortSignal, key?: string) {
    return this.request('/prepare', signal, { method: 'POST', body: JSON.stringify(body),
      headers: { 'Content-Type': 'application/json', ...(key ? { 'Idempotency-Key': key } : {}) } });
  }

  async recipe(sourceId: string, signal: AbortSignal): Promise<Step[]> {
    const body = await this.prepare({ action: 'recipe', source_id: sourceId }, signal);
    if (!record(body) || body.source_id !== sourceId || !Array.isArray(body.steps) || body.steps.length > 64 || !body.steps.every(validStep)) {
      throw new Error(connectionCopy(this.config.locale).invalidSchema);
    }
    return body.steps;
  }

  async sample(input: Preparation, offset: number, signal: AbortSignal) {
    const limit = 50;
    const body = await this.prepare({ ...input, action: 'preview', offset, limit }, signal);
    if (!validSample(body, offset, limit)) { throw new Error(connectionCopy(this.config.locale).invalidSchema); }
    return body;
  }

  async savePrepared(input: Preparation, action: 'create' | 'reimport', sourceId: string, base: ConnectionState, key: string, signal: AbortSignal) {
    return importResult(await this.prepare({ ...input, action, source_id: sourceId, base_version: base.base_version,
      base_checksum: base.base_checksum }, signal, key), this.config.projectId, this.config.locale);
  }

  private sendSource(path: string, body: object, signal: AbortSignal, key?: string) {
    return this.request(path, signal, { method: 'POST', body: JSON.stringify(body),
      headers: { 'Content-Type': 'application/json', ...(key ? { 'Idempotency-Key': key } : {}) } }, 'data-sources');
  }

  async migratedReport(signal: AbortSignal): Promise<MigratedReport> {
    const report = decodeMigratedReport(await this.request('', signal, undefined, 'data-sources'));
    if (!report) { throw new Error(connectionCopy(this.config.locale).invalidSchema); }
    return report;
  }

  async sourceQueries(signal: AbortSignal): Promise<SourceCode[]> {
    const found = decodeSourceQueries(await this.request('/queries', signal, undefined, 'data-sources'));
    if (!found) { throw new Error(connectionCopy(this.config.locale).invalidSchema); }
    return found;
  }

  async saveLogin(server: string, username: string, password: string, signal: AbortSignal): Promise<void> {
    await this.sendSource('/credentials', { server, username, password }, signal);
  }

  async removeLogin(server: string, signal: AbortSignal): Promise<void> {
    await this.request(`/credentials?${new URLSearchParams({ server })}`, signal, { method: 'DELETE' }, 'data-sources');
  }

  async testSource(entity: string, signal: AbortSignal): Promise<SkippedColumn[]> {
    const body = await this.sendSource('/test', { entity }, signal);
    const skipped = record(body) && body.connected === true ? decodeSkippedColumns(body.skipped_columns) : null;
    if (!skipped) { throw new Error(connectionCopy(this.config.locale).invalidSchema); }
    return skipped;
  }

  async loadSources(entities: string[], base: Pick<ConnectionState, 'base_version' | 'base_checksum'>, key: string,
    signal: AbortSignal): Promise<ImportResult & { skipped: Record<string, SkippedColumn[]> }> {
    const body = await this.sendSource('/load', { entities, base_version: base.base_version, base_checksum: base.base_checksum }, signal, key);
    return { ...importResult(body, this.config.projectId, this.config.locale),
      skipped: decodeSkippedByTable(record(body) ? body.skipped_columns : null) };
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

  async uploadCsv(file: Blob, signal: AbortSignal): Promise<string> {
    const body = await this.request('/uploads', signal, { method: 'POST', body: file, headers: { 'Content-Type': 'text/csv' } });
    if (!record(body) || typeof body.upload_key !== 'string' || !body.upload_key) {
      throw new Error(connectionCopy(this.config.locale).invalidSchema);
    }
    return body.upload_key;
  }

  async deleteCsvUpload(key: string): Promise<void> {
    const token = await this.config.getAccessToken();
    if (!token.trim()) { return; }
    await (this.config.fetchImpl ?? fetch)(
      `${this.config.apiBaseUrl.replace(/\/$/, '')}/api/projects/${encodeURIComponent(this.config.projectId)}/tabular-sources/uploads?${new URLSearchParams({ key })}`,
      { method: 'DELETE', keepalive: true, cache: 'no-store', credentials: 'omit', redirect: 'error', headers: { Authorization: `Bearer ${token}` } },
    ).catch(() => null);
  }

  async preview(fileOrKey: Blob | string, signal: AbortSignal): Promise<CsvPreview> {
    const body = typeof fileOrKey === 'string'
      ? await this.request(`/preview?${new URLSearchParams({ upload_key: fileOrKey })}`, signal, { method: 'POST' })
      : await this.request('/preview', signal, { method: 'POST', body: fileOrKey, headers: { 'Content-Type': 'text/csv' } });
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

  async create(sourceId: string, fileOrKey: Blob | string, schema: CsvColumn[], base: Pick<ConnectionState, 'base_version' | 'base_checksum'>,
    idempotencyKey: string, signal: AbortSignal): Promise<ImportResult> {
    const params: Record<string, string> = { source_id: sourceId, schema: JSON.stringify(schema), base_version: String(base.base_version), base_checksum: base.base_checksum };
    if (typeof fileOrKey === 'string') { params.upload_key = fileOrKey; }
    const query = new URLSearchParams(params);
    const init: RequestInit = typeof fileOrKey === 'string'
      ? { method: 'POST', headers: { 'Idempotency-Key': idempotencyKey } }
      : { method: 'POST', body: fileOrKey, headers: { 'Content-Type': 'text/csv', 'Idempotency-Key': idempotencyKey } };
    return importResult(await this.request(`/create?${query}`, signal, init), this.config.projectId, this.config.locale);
  }

  async bind(entity: string, fileOrKey: Blob | string, base: ConnectionState, key: string, signal: AbortSignal): Promise<ImportResult> {
    const params: Record<string, string> = { source_id: entity, base_version: String(base.base_version), base_checksum: base.base_checksum };
    if (typeof fileOrKey === 'string') { params.upload_key = fileOrKey; }
    const query = new URLSearchParams(params);
    const init: RequestInit = typeof fileOrKey === 'string'
      ? { method: 'POST', headers: { 'Idempotency-Key': key } }
      : { method: 'POST', body: fileOrKey, headers: { 'Content-Type': 'text/csv', 'Idempotency-Key': key } };
    const body = await this.request(`/bind?${query}`, signal, init);
    return importResult(body, this.config.projectId, this.config.locale);
  }

  async reimport(sourceId: string, fileOrKey: Blob | string, base: Pick<ConnectionState, 'base_version' | 'base_checksum'>,
    idempotencyKey: string, signal: AbortSignal): Promise<ImportResult> {
    const params: Record<string, string> = { base_version: String(base.base_version), base_checksum: base.base_checksum };
    if (typeof fileOrKey === 'string') { params.upload_key = fileOrKey; }
    const query = new URLSearchParams(params);
    const init: RequestInit = typeof fileOrKey === 'string'
      ? { method: 'POST', headers: { 'Idempotency-Key': idempotencyKey } }
      : { method: 'POST', body: fileOrKey, headers: { 'Content-Type': 'text/csv', 'Idempotency-Key': idempotencyKey } };
    const body = await this.request(`/${encodeURIComponent(sourceId)}/reimport?${query}`, signal, init);
    return importResult(body, this.config.projectId, this.config.locale);
  }
}
