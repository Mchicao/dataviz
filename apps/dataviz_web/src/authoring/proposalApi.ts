import * as Effect from 'effect/Effect';
import { positive, record, sha, text } from '../publication/candidate';
import type { ReviewFetch } from '../publication/api';
import { requestJsonEffect } from '../runtime/http';
import { jsonEqual } from './jsonEqual';
import { CANONICAL_CONTRACT, validateCanonicalInteractionIR, validateCanonicalPresentationIR, validateCanonicalSemanticModel } from './types';
import type { RemoteDurableVersion } from './types';

export class ProposalError extends Error {
  readonly reason: 'denied' | 'unsupported' | 'conflict' | 'invalid' | 'unavailable';
  constructor(reason: ProposalError['reason']) {
    super(reason);
    this.name = 'ProposalError';
    this.reason = reason;
  }
}

function identifier(value: unknown) {
  const id = text(value);
  if (id !== id.trim() || id === '.' || id === '..' || /[\u0000-\u001F\u007F/\\]/.test(id)) { throw new ProposalError('invalid'); }
  return id;
}

function timestamp(value: unknown) {
  const date = text(value);
  if (!/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|[+-]\d\d:\d\d)$/.test(date) || !Number.isFinite(Date.parse(date))) { throw new ProposalError('invalid'); }
  return date;
}

function member<const T extends string>(value: unknown, allowed: readonly T[]): T {
  for (const item of allowed) { if (item === value) { return item; } }
  throw new ProposalError('invalid');
}

const { semantic, interaction, presentation } = CANONICAL_CONTRACT.operations;
const targets = [...semantic.targets, ...interaction.targets, ...presentation.targets] as const;
function change(value: unknown) {
  const row = record(value);
  const kind = member(row.kind, semantic.kinds);
  const target = member(row.target, targets);
  if (target === 'rls_intent' || (row.title !== null && typeof row.title !== 'string')) { throw new ProposalError('invalid'); }
  return { kind, target, name: text(row.name), title: row.title };
}

function proposal(value: unknown) {
  const row = record(value);
  const proposal_id = identifier(row.proposal_id);
  const status = member(row.status, ['pending', 'approved', 'rejected']);
  const origin = member(row.origin, ['external_agent', 'native_agent']);
  const decided_at = row.decided_at === null ? null : timestamp(row.decided_at);
  const draft_version_id = row.draft_version_id === null ? null : identifier(row.draft_version_id);
  const change_count = row.change_count === 0 ? 0 : positive(row.change_count);
  if (typeof row.message !== 'string' || typeof row.current !== 'boolean' || typeof row.destructive !== 'boolean'
    || typeof row.high_cost !== 'boolean' || (status === 'pending') !== (decided_at === null)
    || (status === 'approved') !== (draft_version_id !== null)
    || !Array.isArray(row.changes) || row.changes.length !== Math.min(change_count, 50)) { throw new ProposalError('invalid'); }
  const changes = row.changes.map(change);
  const removes = changes.some((op) => op.kind === 'remove');
  if ((removes || changes.length === change_count) && removes !== row.destructive) { throw new ProposalError('invalid'); }
  return {
    proposal_id, proposal_sha256: sha(row.proposal_sha256), status, origin, author: text(row.author), message: row.message,
    base_version: positive(row.base_version), base_checksum: sha(row.base_checksum), current: row.current,
    destructive: row.destructive, high_cost: row.high_cost, changes, change_count, created_at: timestamp(row.created_at),
    decided_at, draft_version_id,
  };
}
export type ListedProposal = ReturnType<typeof proposal>;

async function request<T>(fetch: ReviewFetch, endpoint: string, signal: AbortSignal, decode: (body: unknown) => T, body?: string): Promise<T> {
  const result = await Effect.runPromise(requestJsonEffect({
    endpoint, signal: AbortSignal.any([signal, AbortSignal.timeout(30_000)]), method: body ? 'POST' : 'GET',
    ...(body && { body, headers: { 'Content-Type': 'application/json' } }),
    fetchImpl: (path, init) => fetch(path, { ...init, cache: 'no-store', redirect: 'error' }),
  }).pipe(Effect.match({ onFailure: (error) => ({ error, ok: false as const }), onSuccess: (value) => ({ value, ok: true as const }) })));
  if (!result.ok) {
    const { status, kind } = result.error;
    if (status === 401 || status === 403) { throw new ProposalError('denied'); }
    if ((endpoint.endsWith('/agent/proposals') && status === 404) || status === 405) { throw new ProposalError('unsupported'); }
    if (status === 409 || status === 412 || status === 404) { throw new ProposalError('conflict'); }
    throw new ProposalError(kind === 'response' ? 'invalid' : 'unavailable');
  }
  signal.throwIfAborted();
  try { return decode(result.value); }
  catch (error) { throw error instanceof ProposalError ? error : new ProposalError('invalid'); }
}

function path(project: string) { return `/api/projects/${encodeURIComponent(identifier(project))}/agent/proposals`; }

export async function readAgentProposals(fetch: ReviewFetch, project: string, signal: AbortSignal): Promise<ListedProposal[]> {
  return request(fetch, path(project), signal, (value) => {
    const { items } = record(value);
    if (!Array.isArray(items) || items.length > 50) { throw new ProposalError('invalid'); }
    const rows = items.map(proposal);
    if (new Set(rows.map((item) => item.proposal_id)).size !== rows.length) { throw new ProposalError('invalid'); }
    return rows;
  });
}

function snapshot(value: unknown) {
  const row = record(value);
  const semantic = validateCanonicalSemanticModel(row.semantic);
  const presentation = validateCanonicalPresentationIR(row.presentation);
  const interaction = validateCanonicalInteractionIR(row.interaction);
  if (text(presentation.doc_id) !== interaction.doc_id || !Array.isArray(presentation.pages)) { throw new ProposalError('invalid'); }
  return { semantic, presentation, interaction };
}

export async function readAgentProposal(fetch: ReviewFetch, project: string, listed: ListedProposal, signal: AbortSignal) {
  return request(fetch, `${path(project)}/${encodeURIComponent(identifier(listed.proposal_id))}`, signal, (value) => {
    const row = record(value);
    const item = proposal(row);
    if (item.status !== 'pending' || !jsonEqual(item, { ...listed, current: item.current })) { throw new ProposalError('conflict'); }
    const base = snapshot(row.base);
    const candidate = snapshot(row.candidate);
    if (base.presentation.doc_id !== candidate.presentation.doc_id) { throw new ProposalError('invalid'); }
    return { ...item, project, base, candidate };
  });
}
export type ProposalDetail = Awaited<ReturnType<typeof readAgentProposal>>;
export type ProposalDecision = { action: 'reject' } | { action: 'approve'; destructive: boolean; highCost: boolean };

export async function decideAgentProposal(fetch: ReviewFetch, item: ProposalDetail, decision: ProposalDecision,
  signal: AbortSignal): Promise<RemoteDurableVersion | null> {
  const { project } = item;
  if (item.status !== 'pending' || (decision.action === 'approve' && (!item.current
    || decision.destructive !== item.destructive || decision.highCost !== item.high_cost))) {
    throw new ProposalError('invalid');
  }
  const endpoint = `${path(project)}/${encodeURIComponent(identifier(item.proposal_id))}/${decision.action}`;
  const body = JSON.stringify({
    proposal_sha256: sha(item.proposal_sha256), base_checksum: sha(item.base_checksum),
    ...(decision.action === 'approve' && { confirm_destructive: decision.destructive, confirm_high_cost: decision.highCost }),
  });
  return request(fetch, endpoint, signal, (value) => {
    const row = record(value);
    if (decision.action === 'reject') {
      if (row.proposal_id !== item.proposal_id || row.status !== 'rejected') { throw new ProposalError('invalid'); }
      return null;
    }
    if (row.project_id !== project || row.id !== `agent-${item.proposal_id}` || row.is_active !== true
      || row.version_number !== item.base_version + 1) { throw new ProposalError('invalid'); }
    return { id: row.id, project_id: project, is_active: row.is_active, version_number: positive(row.version_number),
      checksum: sha(row.checksum), created_at: timestamp(row.created_at) };
  }, body);
}
