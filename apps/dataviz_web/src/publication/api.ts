import { validateCanonicalInteractionIR, validateCanonicalPresentationIR, validateCanonicalSemanticModel } from '../authoring/types';
import * as Effect from 'effect/Effect';
import { requestJsonEffect } from '../runtime/http';
import { decodeCandidate, nullableVersion, positive, record, sha, text } from './candidate';

export interface SourceEvidence {
  datasource: string; dataset_name: string; manifest_sha256: string;
  logical_content_sha256: string; total_rows: number; schema_sha256: string;
}
export interface DataEvidence {
  evidence_version: 1; status: 'managed' | 'legacy_unbound' | 'absent'; immutable: boolean;
  dataset_binding_sha256: string | null; sources: SourceEvidence[];
}
function list(value: unknown): unknown[] {
  if (!Array.isArray(value)) { throw new Error('Invalid publication list'); }
  return value;
}
function unique(names: string[]) {
  if (new Set(names).size !== names.length) { throw new Error('Duplicate publication source'); }
}
function source(value: unknown): SourceEvidence {
  const row = record(value);
  if (typeof row.total_rows !== 'number' || !Number.isSafeInteger(row.total_rows) || row.total_rows < 0) { throw new Error('Invalid row count'); }
  return { datasource: text(row.datasource), dataset_name: text(row.dataset_name), logical_content_sha256: sha(row.logical_content_sha256), manifest_sha256: sha(row.manifest_sha256), schema_sha256: sha(row.schema_sha256), total_rows: row.total_rows };
}
function data(value: unknown): DataEvidence {
  const row = record(value);
  if (row.evidence_version !== 1 || !['managed', 'legacy_unbound', 'absent'].includes(String(row.status))) { throw new Error('Unsupported data evidence'); }
  const sources = list(row.sources).map(source);
  unique(sources.map((item) => item.datasource));
  if (row.status === 'managed') {
    if (row.immutable !== true) { throw new Error('Invalid immutable binding'); }
    return { dataset_binding_sha256: sha(row.dataset_binding_sha256), evidence_version: 1, immutable: true, sources, status: 'managed' };
  }
  if (row.immutable !== false || row.dataset_binding_sha256 !== null || sources.length || (row.status !== 'legacy_unbound' && row.status !== 'absent')) { throw new Error('Invalid unverified binding'); }
  return { dataset_binding_sha256: null, evidence_version: 1, immutable: false, sources, status: row.status };
}
function snapshot(value: unknown) {
  const row = record(value);
  const ir = record(row.ir);
  const presentation = validateCanonicalPresentationIR(ir.presentation);
  const interaction = validateCanonicalInteractionIR(ir.interaction);
  if (presentation.doc_id !== interaction.doc_id) { throw new Error('Mismatched review document'); }
  return { data: data(row.data), ir: { interaction, presentation, semantic: validateCanonicalSemanticModel(ir.semantic) }, version: positive(row.version) };
}
const fields = ['dataset_name', 'manifest_sha256', 'logical_content_sha256', 'total_rows', 'schema_sha256'] as const;
function changedField(value: unknown): typeof fields[number] {
  for (const field of fields) { if (field === value) { return field; } }
  throw new Error('Unsupported source change');
}
function sourceChange(value: unknown): { change: 'added' | 'removed' | 'modified' | 'unchanged'; changed_fields: typeof fields[number][]; datasource: string } {
  const row = record(value);
  const change = row.change;
  if (change !== 'added' && change !== 'removed' && change !== 'modified' && change !== 'unchanged') { throw new Error('Unsupported source change'); }
  const changed_fields = list(row.changed_fields).map(changedField);
  unique(changed_fields);
  if ((change === 'modified') !== (changed_fields.length > 0)) { throw new Error('Inconsistent source change'); }
  return { change, changed_fields, datasource: text(row.datasource) };
}

export function decodeReview(value: unknown, project: string, candidateId: string) {
  const row = record(value);
  const candidate = decodeCandidate(row.candidate, project);
  if (candidate.id !== candidateId) { throw new Error('Mismatched publication candidate'); }
  const payload = record(row.diff);
  if (payload.review_version !== 2) { throw new Error('Unsupported publication review'); }
  const base = payload.base === null ? null : snapshot(payload.base);
  const target = snapshot(payload.target);
  const diff_sha256 = sha(row.diff_sha256);
  if (diff_sha256 !== candidate.diff_sha256 || target.version !== candidate.target_version
    || (base?.version ?? null) !== candidate.expected_published_version) { throw new Error('Inconsistent publication review'); }
  const changes = record(payload.data_changes);
  const comparison = changes.comparison;
  if (comparison !== 'initial' && comparison !== 'verified' && comparison !== 'unverifiable') { throw new Error('Unsupported data comparison'); }
  const sources = list(changes.sources).map(sourceChange);
  unique(sources.map((item) => item.datasource));
  const verifiable = target.data.immutable && (!base || base.data.immutable);
  if (comparison !== (verifiable ? base ? 'verified' : 'initial' : 'unverifiable')
    || (!verifiable && sources.length)) { throw new Error('Inconsistent data comparison'); }
  if (verifiable) {
    const before = new Map(base?.data.sources.map((item) => [item.datasource, item]));
    const after = new Map(target.data.sources.map((item) => [item.datasource, item]));
    const names = new Set([...before.keys(), ...after.keys()]);
    if (sources.length !== names.size || sources.some((item) => !names.has(item.datasource))) { throw new Error('Incomplete data comparison'); }
    for (const item of sources) {
      const a = before.get(item.datasource);
      const b = after.get(item.datasource);
      const changed = a && b ? fields.filter((field) => a[field] !== b[field]) : [];
      const expected = a ? b ? changed.length ? 'modified' : 'unchanged' : 'removed' : 'added';
      if (item.change !== expected || changed.length !== item.changed_fields.length || changed.some((field) => !item.changed_fields.includes(field))) { throw new Error('Inconsistent source evidence'); }
    }
  }
  return { candidate, diff: { base, data_changes: { comparison, sources }, target }, diff_sha256, published_version: nullableVersion(row.published_version) };
}
export type PublicationReview = ReturnType<typeof decodeReview>;
export type ReviewFetch = (path: string, init?: RequestInit) => Promise<Response>;
export class ReviewError extends Error {
  readonly reason: 'denied' | 'not_found' | 'stale' | 'invalid' | 'unavailable' | 'approval_rejected';
  constructor(reason: ReviewError['reason']) { super(reason); this.name = 'ReviewError'; this.reason = reason; }
}
export async function readReview(fetch: ReviewFetch, project: string, id: string, signal: AbortSignal): Promise<PublicationReview> {
  const body = await publicationJson(fetch, id, signal);
  try { return decodeReview(body, project, id); }
  catch { throw new ReviewError('invalid'); }
}

export interface PublicationRequest {
  readonly candidate_id: string; readonly target_version: number; readonly kind: 'publish' | 'rollback';
  readonly requested_by: string; readonly requested_at: string; readonly approved: boolean; readonly approval_id: string | null;
}
function publicationRequest(value: unknown): PublicationRequest {
  const row = record(value);
  const requested_at = text(row.requested_at);
  if ((row.kind !== 'publish' && row.kind !== 'rollback') || typeof row.approved !== 'boolean' || !Number.isFinite(Date.parse(requested_at))) { throw new Error('Invalid publication request'); }
  return { approval_id: typeof row.approval_id === 'string' && row.approval_id ? row.approval_id : null, approved: row.approved, candidate_id: text(row.candidate_id), kind: row.kind, requested_at, requested_by: text(row.requested_by), target_version: positive(row.target_version) };
}
export async function readPublicationRequests(fetch: ReviewFetch, project: string, signal: AbortSignal): Promise<PublicationRequest[] | null> {
  const result = await Effect.runPromise(requestJsonEffect({
    endpoint: `/api/projects/${encodeURIComponent(project)}/publication-requests`, method: 'GET', signal,
    fetchImpl: (path, init) => fetch(path, { ...init, cache: 'no-store', redirect: 'error' }),
  }).pipe(Effect.match({ onFailure: (error) => ({ error, ok: false as const }), onSuccess: (body) => ({ body, ok: true as const }) })));
  if (!result.ok) {
    const { status } = result.error;
    if (status === 404 || status === 405) { return null; }
    throw new ReviewError(status === 401 || status === 403 ? 'denied' : 'unavailable');
  }
  try { return list(record(result.body).items).map(publicationRequest); }
  catch { throw new ReviewError('invalid'); }
}

export async function publicationJson(fetch: ReviewFetch, id: string, signal: AbortSignal, action?: 'approve' | 'activate', approvalId?: string): Promise<unknown> {
  if (!id.trim() || id.length > 256 || id === '.' || id === '..') { throw new ReviewError('invalid'); }
  if (signal.aborted) { throw new ReviewError('unavailable'); }
  const result = await Effect.runPromise(requestJsonEffect({
    endpoint: `/api/publication-candidates/${encodeURIComponent(id)}${action ? `/${action}` : ''}`,
    method: action ? 'POST' : 'GET', signal,
    ...(action === 'activate' ? { body: JSON.stringify({ approval_id: approvalId }), headers: { 'Content-Type': 'application/json' } } : {}),
    fetchImpl: (path, init) => fetch(path, { ...init, cache: 'no-store', redirect: 'error' }),
  }).pipe(Effect.match({ onFailure: (error) => ({ error, ok: false as const }), onSuccess: (body) => ({ body, ok: true as const }) })));
  if (!result.ok) {
    const { status, kind } = result.error;
    if (action === 'activate' && (status === 404 || status === 412)) {throw new ReviewError('approval_rejected');}
    throw new ReviewError(status === 401 || status === 403 ? 'denied' : status === 404 ? 'not_found' : status === 409 ? 'stale' : kind === 'response' ? 'invalid' : 'unavailable');
  }
  if (signal.aborted) { throw new ReviewError('unavailable'); }
  return result.body;
}
