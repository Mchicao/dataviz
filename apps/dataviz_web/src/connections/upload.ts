import { UploadError, uploadError } from './uploadError';

export const MAX_UPLOAD_BYTES = 1024 * 1024 * 1024;
export const UPLOAD_EXTENSIONS = ['.twb', '.twbx', '.pbix', '.pbit', '.zip'] as const;

const STATUSES = ['PENDING', 'RUNNING', 'COMPLETED', 'FAILED', 'CANCELLED'] as const;
const REQUEST_TIMEOUT_MS = 30_000;
const STATUS_CODES: Record<number, string> = {
  401: 'OIDC_TOKEN_INVALID', 403: 'ACCESS_DENIED', 404: 'RESOURCE_NOT_FOUND', 408: 'REQUEST_TIMEOUT', 413: 'REQUEST_BODY_TOO_LARGE', 415: 'UPLOAD_TYPE_UNSUPPORTED', 429: 'QUOTA_EXCEEDED',
};

export interface UploadedSource { source_key: string; source_name: string; source_kind: 'tableau' | 'power_bi' }
export interface MigrationJob { id: string; status: typeof STATUSES[number]; code: string; message: string; ahead: number }

const record = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);
const filled = (value: unknown): value is string => typeof value === 'string' && value.length > 0;

export function uploadExtension(name: string): string {
  const dot = name.lastIndexOf('.');
  if (dot <= 0) { return ''; }
  const extension = name.slice(dot).toLowerCase();
  return UPLOAD_EXTENSIONS.some((known) => known === extension) ? extension : '';
}

export function fileProblem(file: File, maxBytes = MAX_UPLOAD_BYTES): string {
  if (!uploadExtension(file.name)) { return 'UPLOAD_TYPE_UNSUPPORTED'; }
  if (file.size === 0) { return 'UPLOAD_EMPTY'; }
  return file.size > maxBytes ? 'REQUEST_BODY_TOO_LARGE' : '';
}

function decodeJob(value: unknown): MigrationJob {
  const status = record(value) ? STATUSES.find((item) => item === value.status) : undefined;
  if (!record(value) || !filled(value.id) || !status) { throw new UploadError('INVALID_RESPONSE'); }
  return { id: value.id, status, code: filled(value.error_code) ? value.error_code : '', message: filled(value.error_message) ? value.error_message : '',
    ahead: Number.isSafeInteger(value.jobs_ahead) ? Math.max(Number(value.jobs_ahead), 0) : 0 };
}

async function send(fetchImpl: typeof fetch, url: string, signal: AbortSignal, init?: RequestInit): Promise<unknown> {
  const response = await fetchImpl(url, { ...init, signal });
  const body: unknown = await response.json().catch(() => null);
  if (!response.ok) {
    const code = record(body) ? [body.error, body.code].find(filled) : undefined;
    throw new UploadError(code ?? STATUS_CODES[response.status] ?? `HTTP_${response.status}`, response.status,
      record(body) && filled(body.message) ? body.message : '');
  }
  return body;
}

const quickSignal = (signal: AbortSignal) => AbortSignal.any([signal, AbortSignal.timeout(REQUEST_TIMEOUT_MS)]);

async function sendFile(fetchImpl: typeof fetch, url: string, file: File, signal: AbortSignal, init?: RequestInit): Promise<UploadedSource> {
  try { await file.slice(0, 1).arrayBuffer(); }
  catch { throw new UploadError('FILE_UNREADABLE'); }
  signal.throwIfAborted();
  const body = await send(fetchImpl, url, signal, { ...init, method: 'POST', body: file, headers: { 'Content-Type': 'application/octet-stream', ...init?.headers } });
  if (!record(body) || !filled(body.source_key) || !filled(body.source_name)
    || (body.source_kind !== 'tableau' && body.source_kind !== 'power_bi')) { throw new UploadError('INVALID_RESPONSE'); }
  return { source_key: body.source_key, source_name: body.source_name, source_kind: body.source_kind };
}

export interface UploadLink { source_name: string; expires_at: string; max_bytes: number }
export interface UploadLinkClient {
  open: (signal: AbortSignal) => Promise<UploadLink>;
  upload: (file: File, signal: AbortSignal) => Promise<UploadedSource>;
}

export function createUploadLinkApi(fetchImpl: typeof fetch, apiBaseUrl: string, token: string): UploadLinkClient {
  const url = `${apiBaseUrl.replace(/\/$/, '')}/api/upload-links/file`;
  const init: RequestInit = {
    cache: 'no-store',
    credentials: 'omit',
    redirect: 'error',
    referrerPolicy: 'no-referrer',
    headers: { 'X-Upload-Link': token },
  };
  return {
    async open(signal: AbortSignal): Promise<UploadLink> {
      const body = await send(fetchImpl, url, quickSignal(signal), init);
      const maxBytes = record(body) ? (body.max_bytes === undefined ? MAX_UPLOAD_BYTES : body.max_bytes) : null;
      if (!record(body) || !filled(body.source_name) || !uploadExtension(body.source_name)
        || !filled(body.expires_at) || Number.isNaN(Date.parse(body.expires_at))
        || !Number.isSafeInteger(maxBytes) || Number(maxBytes) <= 0) { throw new UploadError('INVALID_RESPONSE'); }
      return { source_name: body.source_name, expires_at: body.expires_at, max_bytes: Number(maxBytes) };
    },
    upload(file: File, signal: AbortSignal): Promise<UploadedSource> {
      return sendFile(fetchImpl, url, file, signal, init);
    },
  };
}

export class UploadApi {
  private readonly fetchImpl: typeof fetch;
  private readonly base: string;
  private readonly project: string;

  constructor(fetchImpl: typeof fetch, apiBaseUrl: string, projectId: string) {
    this.fetchImpl = fetchImpl;
    this.base = `${apiBaseUrl.replace(/\/$/, '')}/api`;
    this.project = `/projects/${encodeURIComponent(projectId)}`;
  }

  private quick(path: string, signal: AbortSignal, init?: RequestInit): Promise<unknown> {
    return send(this.fetchImpl, `${this.base}${path}`, quickSignal(signal), init);
  }

  upload(file: File, signal: AbortSignal): Promise<UploadedSource> {
    return sendFile(this.fetchImpl, `${this.base}${this.project}/uploads?${new URLSearchParams({ name: file.name })}`, file, signal);
  }

  async deleteUpload(key: string): Promise<void> {
    await this.fetchImpl(`${this.base}${this.project}/uploads?${new URLSearchParams({ key })}`, {
      method: 'DELETE',
      keepalive: true,
    }).catch(() => null);
  }

  async hasContent(signal: AbortSignal): Promise<boolean> {
    const body = await this.quick(`${this.project}/authoring/versions?limit=1`, signal);
    if (!record(body) || !record(body.anchor) || !filled(body.anchor.id)
      || !Number.isSafeInteger(body.anchor.version_number) || Number(body.anchor.version_number) < 1) {
      throw new UploadError('INVALID_RESPONSE');
    }
    return Number(body.anchor.version_number) > 1;
  }

  async currentVersion(signal: AbortSignal): Promise<string> {
    const body = await this.quick(`${this.project}/authoring/versions?limit=1`, signal);
    if (!record(body) || !record(body.anchor) || !filled(body.anchor.id)) { throw new UploadError('INVALID_RESPONSE'); }
    return body.anchor.id;
  }

  async start(source: UploadedSource, versionId: string, key: string, signal: AbortSignal): Promise<MigrationJob> {
    return decodeJob(await this.quick(`${this.project}/versions/${encodeURIComponent(versionId)}/jobs`, signal,
      { method: 'POST', body: JSON.stringify(source), headers: { 'Content-Type': 'application/json', 'Idempotency-Key': key } }));
  }

  async job(id: string, signal: AbortSignal): Promise<MigrationJob> {
    return decodeJob(await this.quick(`/jobs/${encodeURIComponent(id)}`, signal));
  }

  async cancel(id: string, signal: AbortSignal): Promise<MigrationJob> {
    try { return decodeJob(await this.quick(`/jobs/${encodeURIComponent(id)}/cancel`, signal, { method: 'POST' })); }
    catch (error) {
      if (uploadError(error).status !== 409) { throw error; }
      return this.job(id, signal);
    }
  }
}

export interface WorkspaceUploadClient {
  upload: (file: File, signal: AbortSignal) => Promise<UploadedSource>;
  deleteUpload: (key: string) => Promise<void>;
}

export function createWorkspaceUploadApi(fetchImpl: typeof fetch, apiBaseUrl: string, workspaceId: string): WorkspaceUploadClient {
  const base = `${apiBaseUrl.replace(/\/$/, '')}/api/workspaces/${encodeURIComponent(workspaceId)}/uploads`;
  return {
    upload(file: File, signal: AbortSignal): Promise<UploadedSource> {
      return sendFile(fetchImpl, `${base}?${new URLSearchParams({ name: file.name })}`, file, signal);
    },
    async deleteUpload(key: string): Promise<void> {
      await fetchImpl(`${base}?${new URLSearchParams({ key })}`, {
        method: 'DELETE',
        keepalive: true,
      }).catch(() => null);
    },
  };
}
