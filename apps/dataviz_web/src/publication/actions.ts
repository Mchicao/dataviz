import type { RemotePublicationCandidate } from '../authoring/types';
import { decodeReview, publicationJson, ReviewError } from './api';
import type { PublicationReview, ReviewFetch } from './api';
import { nullableVersion, record, text } from './candidate';

export interface PublicationPrincipal {
  readonly id: string;
  readonly tenantId: string;
  readonly organizationId: string;
}
export interface PublicationScope {
  readonly tenant_id: string;
  readonly organization_id: string;
}
export type GovernedPublicationReview = PublicationReview & { readonly scope: PublicationScope };
export type PublicationApproval = Pick<RemotePublicationCandidate, 'project_id' | 'target_version' | 'kind' | 'target_checksum' | 'diff_sha256'> & PublicationScope & {
  readonly id: string;
  readonly candidate_id: string;
  readonly approved_by: string;
  readonly approved_at: string;
};
export type PublicationRecord = PublicationApproval & {
  readonly approval_id: string;
  readonly previous_version: number | null;
  readonly published_by: string;
  readonly published_at: string;
};

function date(value: unknown): string {
  const result = text(value);
  if (!Number.isFinite(Date.parse(result))) { throw new ReviewError('invalid'); }
  return result;
}
function assertScope(value: { readonly tenant_id?: unknown; readonly organization_id?: unknown }, principal: PublicationPrincipal): PublicationScope {
  if (!principal.id.trim() || !principal.tenantId.trim() || !principal.organizationId.trim()
    || value.tenant_id !== principal.tenantId || value.organization_id !== principal.organizationId) { throw new ReviewError('invalid'); }
  return { tenant_id: principal.tenantId, organization_id: principal.organizationId };
}
function approval(value: unknown, review: GovernedPublicationReview, principal: PublicationPrincipal): PublicationApproval {
  const row = record(value);
  const candidate = review.candidate;
  const scope = assertScope(row, principal);
  for (const field of ['project_id', 'target_version', 'kind', 'target_checksum', 'diff_sha256'] as const) {
    if (row[field] !== candidate[field]) { throw new ReviewError('invalid'); }
  }
  if (row.candidate_id !== candidate.id || row.approved_by === candidate.requested_by) { throw new ReviewError('invalid'); }
  return {
    ...scope, id: text(row.id), candidate_id: candidate.id, project_id: candidate.project_id,
    target_version: candidate.target_version, kind: candidate.kind, target_checksum: candidate.target_checksum,
    diff_sha256: candidate.diff_sha256, approved_by: text(row.approved_by), approved_at: date(row.approved_at),
  };
}

export async function readGovernedReview(fetch: ReviewFetch, project: string, id: string, principal: PublicationPrincipal, signal: AbortSignal): Promise<GovernedPublicationReview> {
  const body = await publicationJson(fetch, id, signal);
  try {
    const review = decodeReview(body, project, id);
    const scope = assertScope(record(record(body).candidate), principal);
    return { ...review, scope };
  } catch { throw new ReviewError('invalid'); }
}

export function samePublicationReview(a: GovernedPublicationReview, b: GovernedPublicationReview): boolean {
  return a.scope.tenant_id === b.scope.tenant_id && a.scope.organization_id === b.scope.organization_id
    && a.published_version === b.published_version
    && (['id', 'project_id', 'kind', 'target_version', 'expected_published_version', 'target_checksum', 'diff_sha256', 'requested_by', 'requested_at'] as const)
      .every((field) => a.candidate[field] === b.candidate[field]);
}

export async function approvePublication(fetch: ReviewFetch, review: GovernedPublicationReview, principal: PublicationPrincipal, signal: AbortSignal): Promise<PublicationApproval> {
  assertScope(review.scope, principal);
  if (principal.id === review.candidate.requested_by) { throw new ReviewError('denied'); }
  const body = await publicationJson(fetch, review.candidate.id, signal, 'approve');
  try {
    return approval(body, review, principal);
  } catch { throw new ReviewError('invalid'); }
}

export async function activatePublication(fetch: ReviewFetch, review: GovernedPublicationReview, principal: PublicationPrincipal, approvalId: string, signal: AbortSignal, knownApproval?: PublicationApproval): Promise<PublicationRecord> {
  assertScope(review.scope, principal);
  if (!approvalId.trim() || approvalId.length > 200) { throw new ReviewError('invalid'); }
  if (knownApproval && knownApproval.id !== approvalId) { throw new ReviewError('invalid'); }
  const body = await publicationJson(fetch, review.candidate.id, signal, 'activate', approvalId);
  try {
    const result = approval(body, review, principal);
    const row = record(body);
    const previous_version = nullableVersion(row.previous_version);
    if (row.approval_id !== approvalId || row.published_by !== principal.id
      || previous_version !== review.candidate.expected_published_version) { throw new ReviewError('invalid'); }
    if (knownApproval && (result.approved_by !== knownApproval.approved_by || result.approved_at !== knownApproval.approved_at)) { throw new ReviewError('invalid'); }
    return { ...result, approval_id: approvalId, previous_version, published_by: principal.id, published_at: date(row.published_at) };
  } catch { throw new ReviewError('invalid'); }
}
