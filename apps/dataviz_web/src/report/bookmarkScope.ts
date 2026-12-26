import type { RenderPlan } from '../runtime/types';

const REPORT_BOOKMARK_STORAGE_PREFIX = 'dataviz.report.bookmarks.v1';

export function bookmarkPersistenceEnabled(authenticated: boolean, requested?: boolean): boolean {
  return !authenticated && (requested ?? true);
}

function fnv1aHex(input: string): string {
  let hash = 0x811c9dc5;
  for (let i = 0; i < input.length; i += 1) {
    hash ^= input.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193);
  }
  return (hash >>> 0).toString(16).padStart(8, '0');
}

function sanitizeSegment(raw: string): string {
  const cleaned = raw.trim().replaceAll(/[^a-zA-Z0-9._-]+/g, '_');
  return cleaned || 'default';
}

function stripEndpointQueryAndAuth(endpoint?: string): string {
  if (!endpoint) {return '';}
  try {
    const parsed = new URL(endpoint, 'http://localhost');
    return parsed.pathname.replace(/\/+$/, '');
  } catch {
    return endpoint.split('?')[0]?.split('#')[0] ?? '';
  }
}

export function defaultBookmarkStorage(): Storage | null {
  if (typeof window === 'undefined') {return null;}
  return window.localStorage ?? null;
}

export function hasScopedBookmarks(scopeKey: string): boolean {
  try {
    return Boolean(scopeKey && defaultBookmarkStorage()?.getItem(scopeKey));
  } catch {
    return false;
  }
}

interface BookmarkScopeInput {
  readonly plan: RenderPlan;
  readonly versionId?: string;
  readonly endpoint?: string;
  readonly projectId?: string;
}

export function deriveBookmarkScopeKey(input: BookmarkScopeInput): string {
  const metadata = input.plan.metadata ?? {};
  const source = (metadata.source && typeof metadata.source === 'object')
    ? metadata.source as Record<string, unknown>
    : {};
  const interactionIr = (metadata.interaction_ir && typeof metadata.interaction_ir === 'object')
    ? metadata.interaction_ir as Record<string, unknown>
    : {};

  const docId = String(
    input.projectId
    || interactionIr.doc_id
    || source.artifact_name
    || metadata.source_name
    || 'report',
  );
  const versionSegment = String(
    input.versionId
    || metadata.authoring_version
    || stripEndpointQueryAndAuth(input.endpoint)
    || 'v0',
  );
  const visualSignature = input.plan.visuals
    .map((visual) => `${visual.page || 'Overview'}::${visual.name}::${visual.kind}`)
    .join('|');
  const planFingerprint = fnv1aHex(`${input.plan.schema_version}::${docId}::${visualSignature}`);

  return `${REPORT_BOOKMARK_STORAGE_PREFIX}:${sanitizeSegment(docId)}:${sanitizeSegment(versionSegment)}:${planFingerprint}`;
}
