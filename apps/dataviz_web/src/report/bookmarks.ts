import type { ActiveDrill, ActiveSelection, FilterCondition } from '../interactions/types';
import { INTERACTION_IR_SCHEMA_VERSION } from '../interactions/types';
import type {
  AuthoredBookmarkSpec,
  RemoteBookmarkRecord,
  RemoteBookmarkStatePayload,
  RenderPlan,
  Scalar,
} from '../runtime/types';
import { sanitizeAnalysisState } from '../visuals/advanced/analysisState';
import type {
  BookmarkSnapshot,
  MapViewState,
  ParameterStateMap,
} from '../visuals/advanced/types';

export const REPORT_BOOKMARK_STORAGE_PREFIX = 'dataviz.report.bookmarks.v1';
export const AUTHORED_BOOKMARK_ID_PREFIX = 'authored:';

const PROTOTYPE_KEYS = new Set(['__proto__', 'constructor', 'prototype']);
const VALID_MAP_MODES = new Set(['polygons', 'points', 'heatmap']);

export function bookmarkPersistenceEnabled(authenticated: boolean, requested?: boolean): boolean {
  return !authenticated && (requested ?? true);
}

const FORBIDDEN_STORAGE_KEY_PATTERN = /(token|secret|password|passwd|pwd|api[_-]?key|authorization|bearer|credential|dsn)/i;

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

function defaultBookmarkStorage(): Storage | null {
  if (typeof window === 'undefined') {return null;}
  return window.localStorage ?? null;
}

export interface BookmarkScopeInput {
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

function isSafeScalar(value: unknown): value is Scalar {
  return (
    value === null
    || typeof value === 'string'
    || (typeof value === 'number' && Number.isFinite(value))
    || typeof value === 'boolean'
  );
}

function isSafeKey(key: string): boolean {
  return Boolean(key) && !PROTOTYPE_KEYS.has(key) && !FORBIDDEN_STORAGE_KEY_PATTERN.test(key);
}

function sanitizeParameterStates(parameters: ParameterStateMap): ParameterStateMap {
  const safe: ParameterStateMap = {};
  for (const [key, value] of Object.entries(parameters)) {
    if (!isSafeKey(key)) {continue;}
    if (isSafeScalar(value)) {
      safe[key] = value;
    } else if (Array.isArray(value)) {
      safe[key] = value.filter(isSafeScalar);
    }
  }
  return safe;
}

function isValidFilterCondition(value: unknown): value is FilterCondition {
  if (!value || typeof value !== 'object') {return false;}
  const record = value as Record<string, unknown>;
  return (
    typeof record.filter_id === 'string'
    && record.filter_id.length > 0
    && typeof record.target_field === 'string'
    && record.target_field.length > 0
    && typeof record.operator === 'string'
    && !FORBIDDEN_STORAGE_KEY_PATTERN.test(record.target_field)
  );
}

function isValidActiveSelection(value: unknown): value is ActiveSelection {
  if (!value || typeof value !== 'object') {return false;}
  const record = value as Record<string, unknown>;
  return (
    typeof record.selection_id === 'string'
    && typeof record.source_visual_id === 'string'
    && typeof record.target_field === 'string'
    && Array.isArray(record.selected_values)
  );
}

function isValidActiveDrill(value: unknown): value is ActiveDrill {
  if (!value || typeof value !== 'object') {return false;}
  const record = value as Record<string, unknown>;
  return (
    typeof record.drill_id === 'string'
    && typeof record.target_visual_id === 'string'
    && Array.isArray(record.hierarchy_levels)
    && typeof record.current_level_index === 'number'
  );
}

function sanitizeLegacyPath(rawPath: unknown): { alias: string; value?: Scalar }[] | undefined {
  if (!Array.isArray(rawPath) || rawPath.length > 128) {return undefined;}
  const out: { alias: string; value?: Scalar }[] = [];
  for (const step of rawPath) {
    if (!step || typeof step !== 'object') {return undefined;}
    const rec = step as Record<string, unknown>;
    if (typeof rec.alias !== 'string' || !isSafeKey(rec.alias)) {return undefined;}
    if (rec.value !== undefined && !isSafeScalar(rec.value)) {return undefined;}
    const entry: { alias: string; value?: Scalar } = { alias: rec.alias };
    if (rec.value !== undefined) {entry.value = rec.value;}
    out.push(entry);
  }
  return out;
}

export function sanitizeAnalysisMap(
  rawAnalysis: unknown,
): NonNullable<BookmarkSnapshot['analysis']> {
  const analysis: NonNullable<BookmarkSnapshot['analysis']> = {};
  if (!rawAnalysis || typeof rawAnalysis !== 'object') {return analysis;}
  for (const [key, rawState] of Object.entries(rawAnalysis as Record<string, unknown>)) {
    if (!isSafeKey(key)) {continue;}
    const clean = sanitizeAnalysisState(rawState);
    if (clean) {
      const legacyPath = rawState && typeof rawState === 'object'
        ? sanitizeLegacyPath((rawState as Record<string, unknown>).path)
        : undefined;
      if (legacyPath) {clean.path = legacyPath;}
      analysis[key] = clean;
    }
  }
  return analysis;
}

function sanitizeMapViews(rawMapViews: unknown): Record<string, MapViewState> {
  const safe: Record<string, MapViewState> = {};
  if (!rawMapViews || typeof rawMapViews !== 'object') {return safe;}
  for (const [key, rawView] of Object.entries(rawMapViews as Record<string, unknown>)) {
    if (!rawView || typeof rawView !== 'object' || !isSafeKey(key)) {continue;}
    const view = rawView as Record<string, unknown>;
    const mode = view.mode;
    const zoom = view.zoom;
    const centerLon = view.centerLon ?? view.center_lon;
    const centerLat = view.centerLat ?? view.center_lat;
    const clustering = view.clustering ?? false;
    if (
      typeof mode === 'string'
      && VALID_MAP_MODES.has(mode)
      && typeof zoom === 'number'
      && Number.isFinite(zoom)
      && zoom >= 1
      && zoom <= 16
      && typeof centerLon === 'number'
      && Number.isFinite(centerLon)
      && centerLon >= -180
      && centerLon <= 180
      && typeof centerLat === 'number'
      && Number.isFinite(centerLat)
      && centerLat >= -90
      && centerLat <= 90
      && typeof clustering === 'boolean'
    ) {
      safe[key] = {
        centerLat,
        centerLon,
        clustering,
        mode: mode as MapViewState['mode'],
        zoom,
      };
    }
  }
  return safe;
}

export function sanitizeBookmarkSnapshot(
  snapshot: BookmarkSnapshot,
  scopeKey?: string,
): BookmarkSnapshot {
  const safeFilters: Record<string, FilterCondition> = {};
  for (const [key, filter] of Object.entries(snapshot.activeFilters ?? {})) {
    if (isSafeKey(key) && isValidFilterCondition(filter)) {
      safeFilters[key] = structuredClone(filter);
    }
  }

  const safeSelections: Record<string, unknown> = {};
  for (const [key, sel] of Object.entries(snapshot.activeSelections ?? {})) {
    if (!isSafeKey(key)) {continue;}
    if (isValidActiveSelection(sel) || isSafeScalar(sel)) {
      safeSelections[key] = structuredClone(sel);
    }
  }

  const safeDrills: Record<string, ActiveDrill> = {};
  for (const [key, drill] of Object.entries(snapshot.activeDrills ?? {})) {
    if (isSafeKey(key) && isValidActiveDrill(drill)) {
      safeDrills[key] = structuredClone(drill);
    }
  }

  const safeFilterValues: Record<string, string> = {};
  for (const [key, val] of Object.entries(snapshot.slicerValues ?? {})) {
    if (isSafeKey(key) && typeof val === 'string') {
      safeFilterValues[key] = val;
    }
  }

  const safeNavSelections: Record<string, string> = {};
  for (const [key, val] of Object.entries(snapshot.navigatorSelections ?? {})) {
    if (isSafeKey(key) && typeof val === 'string') {
      safeNavSelections[key] = val;
    }
  }

  const safeNavMarks: Record<string, { fieldRef: string; value: string | number }> = {};
  for (const [key, mark] of Object.entries(snapshot.navigatorMarkSelections ?? {})) {
    if (
      isSafeKey(key)
      && mark
      && typeof mark === 'object'
      && typeof mark.fieldRef === 'string'
      && (typeof mark.value === 'string' || typeof mark.value === 'number')
    ) {
      safeNavMarks[key] = { fieldRef: mark.fieldRef, value: mark.value };
    }
  }

  const mapViews = sanitizeMapViews(snapshot.mapViews);

  const result: BookmarkSnapshot = {
    activeDrills: safeDrills,
    activeFilters: safeFilters,
    activeSelections: safeSelections,
    analysis: sanitizeAnalysisMap(snapshot.analysis),
    createdAt: snapshot.createdAt,
    id: snapshot.id,
    name: snapshot.name.trim(),
    navigatorMarkSelections: safeNavMarks,
    navigatorSelections: safeNavSelections,
    parameterStates: sanitizeParameterStates(snapshot.parameterStates ?? {}),
    schemaVersion: INTERACTION_IR_SCHEMA_VERSION,
    slicerValues: safeFilterValues,
    targetPageId: snapshot.targetPageId,
  };
  if (snapshot.authored) {result.authored = true;}
  if (snapshot.description) {result.description = snapshot.description;}
  if (snapshot.isOwner !== undefined) {result.isOwner = snapshot.isOwner;}
  if (Object.keys(mapViews).length > 0) {result.mapViews = mapViews;}
  if (snapshot.ownerPrincipalId) {result.ownerPrincipalId = snapshot.ownerPrincipalId;}
  if (snapshot.remote) {result.remote = true;}
  const resolvedScopeKey = scopeKey ?? snapshot.scopeKey;
  if (resolvedScopeKey) {result.scopeKey = resolvedScopeKey;}
  if (snapshot.sharedWith) {result.sharedWith = [...snapshot.sharedWith];}
  if (snapshot.updatedAt) {result.updatedAt = snapshot.updatedAt;}
  if (snapshot.visibility) {result.visibility = snapshot.visibility;}
  return result;
}

export function authoredBookmarksFromPlan(
  plan: RenderPlan,
  scopeKey?: string,
): BookmarkSnapshot[] {
  const rawList = plan.bookmarks ?? [];
  const seen = new Set<string>();
  const result: BookmarkSnapshot[] = [];
  for (const raw of rawList) {
    if (!raw || typeof raw.id !== 'string' || !raw.id.trim() || typeof raw.name !== 'string' || !raw.name.trim()) {
      continue;
    }
    const distinctId = raw.id.startsWith(AUTHORED_BOOKMARK_ID_PREFIX)
      ? raw.id
      : `${AUTHORED_BOOKMARK_ID_PREFIX}${raw.id}`;
    if (seen.has(distinctId)) {continue;}
    seen.add(distinctId);
    const spec = raw as AuthoredBookmarkSpec;
    result.push(sanitizeBookmarkSnapshot({
      activeDrills: (spec.active_drills ?? {}) as Record<string, ActiveDrill>,
      activeFilters: (spec.active_filters ?? {}) as Record<string, FilterCondition>,
      activeSelections: (spec.active_selections ?? {}) as Record<string, unknown>,
      analysis: sanitizeAnalysisMap(spec.analysis),
      authored: true,
      createdAt: '',
      description: spec.description,
      id: distinctId,
      isOwner: false,
      mapViews: sanitizeMapViews(spec.map_views),
      name: spec.name,
      navigatorMarkSelections: spec.navigator_mark_selections ?? {},
      navigatorSelections: spec.navigator_selections ?? {},
      parameterStates: (spec.parameter_states ?? {}) as ParameterStateMap,
      slicerValues: spec.slicer_values ?? {},
      targetPageId: spec.target_page_id,
    }, scopeKey));
  }
  return result;
}

export function bookmarkFromRemote(
  remote: RemoteBookmarkRecord,
  scopeKey?: string,
): BookmarkSnapshot {
  const state = remote.state;
  return sanitizeBookmarkSnapshot({
    activeDrills: (state.active_drills ?? {}) as Record<string, ActiveDrill>,
    activeFilters: (state.active_filters ?? {}) as Record<string, FilterCondition>,
    activeSelections: (state.active_selections ?? {}) as Record<string, unknown>,
    analysis: sanitizeAnalysisMap(state.analysis),
    createdAt: remote.created_at,
    ...(remote.description ? { description: remote.description } : {}),
    id: remote.id,
    isOwner: remote.is_owner,
    mapViews: sanitizeMapViews(state.map_views),
    name: remote.name,
    navigatorMarkSelections: (state.navigator_mark_selections ?? {}) as Record<string, { fieldRef: string; value: string | number }>,
    navigatorSelections: (state.navigator_selections ?? {}) as Record<string, string>,
    ownerPrincipalId: remote.owner_principal_id,
    parameterStates: (state.parameter_states ?? {}) as ParameterStateMap,
    remote: true,
    sharedWith: [...remote.shared_with],
    slicerValues: (state.slicer_values ?? {}) as Record<string, string>,
    targetPageId: typeof state.target_page_id === 'string' && state.target_page_id ? state.target_page_id : 'Overview',
    updatedAt: remote.updated_at,
    visibility: remote.visibility,
  }, scopeKey);
}

export function bookmarkStateToRemotePayload(snapshot: BookmarkSnapshot): RemoteBookmarkStatePayload {
  const clean = sanitizeBookmarkSnapshot(snapshot);
  return {
    active_drills: clean.activeDrills ?? {},
    active_filters: clean.activeFilters,
    active_selections: clean.activeSelections,
    analysis: clean.analysis ?? {},
    map_views: clean.mapViews ?? {},
    navigator_mark_selections: clean.navigatorMarkSelections ?? {},
    navigator_selections: clean.navigatorSelections ?? {},
    parameter_states: clean.parameterStates,
    schema_version: clean.schemaVersion ?? INTERACTION_IR_SCHEMA_VERSION,
    slicer_values: clean.slicerValues ?? {},
    target_page_id: clean.targetPageId,
  };
}

interface StoredBookmarkEnvelope {
  readonly schemaVersion: string;
  readonly scopeKey: string;
  readonly bookmarks: BookmarkSnapshot[];
}

export function loadScopedBookmarks(
  scopeKey: string,
  storage: Pick<Storage, 'getItem'> | null | undefined = defaultBookmarkStorage(),
): BookmarkSnapshot[] {
  if (!storage || !scopeKey) {return [];}
  let raw: string | null = null;
  try {
    raw = storage.getItem(scopeKey);
  } catch {
    return [];
  }
  if (!raw) {return [];}
  try {
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== 'object') {return [];}
    const envelope = parsed as Partial<StoredBookmarkEnvelope>;
    if (
      envelope.schemaVersion !== INTERACTION_IR_SCHEMA_VERSION
      || envelope.scopeKey !== scopeKey
      || !Array.isArray(envelope.bookmarks)
    ) {
      return [];
    }
    const valid: BookmarkSnapshot[] = [];
    for (const item of envelope.bookmarks) {
      if (
        item
        && typeof item === 'object'
        && typeof item.id === 'string'
        && !item.id.startsWith(AUTHORED_BOOKMARK_ID_PREFIX)
        && !item.authored
        && typeof item.name === 'string'
        && item.name.trim().length > 0
        && typeof item.targetPageId === 'string'
        && (!item.scopeKey || item.scopeKey === scopeKey)
      ) {
        valid.push(sanitizeBookmarkSnapshot(item as BookmarkSnapshot, scopeKey));
      }
    }
    return valid;
  } catch {
    return [];
  }
}

export function saveScopedBookmarks(
  scopeKey: string,
  bookmarks: readonly BookmarkSnapshot[],
  storage: Pick<Storage, 'setItem'> | null | undefined = defaultBookmarkStorage(),
): void {
  if (!storage || !scopeKey) {return;}
  const sanitized = bookmarks
    .filter((bm) => !bm.authored && !bm.id.startsWith(AUTHORED_BOOKMARK_ID_PREFIX) && !bm.remote)
    .map((bm) => sanitizeBookmarkSnapshot(bm, scopeKey));
  const envelope: StoredBookmarkEnvelope = {
    bookmarks: sanitized,
    scopeKey,
    schemaVersion: INTERACTION_IR_SCHEMA_VERSION,
  };
  try {
    storage.setItem(scopeKey, JSON.stringify(envelope));
  } catch {}
}
