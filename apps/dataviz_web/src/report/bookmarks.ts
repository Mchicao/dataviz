import type { ActiveDrill, ActiveSelection, FilterCondition } from '../interactions/types';
import { INTERACTION_IR_SCHEMA_VERSION } from '../interactions/types';
import type {
  AuthoredBookmarkSpec,
  RemoteBookmarkRecord,
  RemoteBookmarkStatePayload,
  RenderPlan,
  Scalar,
} from '../runtime/types';
import { defaultBookmarkStorage } from './bookmarkScope';
import { withLocalStorageLock } from '../localStorageLock';
import { sanitizeAnalysisState } from '../visuals/advanced/analysisState';
import type {
  BookmarkSnapshot,
  MapViewState,
  ParameterStateMap,
} from '../visuals/advanced/types';

export const AUTHORED_BOOKMARK_ID_PREFIX = 'authored:';

const PROTOTYPE_KEYS = new Set(['__proto__', 'constructor', 'prototype']);
const VALID_MAP_MODES = new Set(['polygons', 'points', 'heatmap']);

const FORBIDDEN_STORAGE_KEY_PATTERN = /(token|secret|password|passwd|pwd|api[_-]?key|authorization|bearer|credential|dsn)/i;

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

export function isValidActiveSelection(value: unknown): value is ActiveSelection {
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

function sanitizeBookmarkSnapshot(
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
    if ((isValidActiveSelection(sel) && sel.selected_values.length > 0) || isSafeScalar(sel)) {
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
  if (snapshot.valuesWithheld) {result.valuesWithheld = true;}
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
    ...(remote.values_withheld ? { valuesWithheld: true } : {}),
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
  readonly revision?: number;
  readonly deletedIds?: Record<string, string>;
}

export type LoadScopedBookmarksResult =
  | {
    readonly status: 'empty';
    readonly bookmarks: [];
    readonly revision: 0;
    readonly deletedIds: Record<string, string>;
  }
  | {
    readonly status: 'ok';
    readonly bookmarks: BookmarkSnapshot[];
    readonly revision: number;
    readonly deletedIds: Record<string, string>;
  }
  | {
    readonly status: 'error';
    readonly kind: 'storage' | 'corrupt';
    readonly message: string;
    readonly backupSaved: boolean;
    readonly backupError?: string;
  };

export type SaveScopedBookmarksResult =
  | {
    readonly ok: true;
    readonly bookmarks: BookmarkSnapshot[];
    readonly revision: number;
  }
  | {
    readonly ok: false;
    readonly kind: 'storage' | 'corrupt';
    readonly message: string;
  };

export interface SaveScopedBookmarksOptions {
  readonly force?: boolean;
  readonly previousBookmarks?: readonly BookmarkSnapshot[];
}

type BookmarkStorageReader = Pick<Storage, 'getItem'> & Partial<Pick<Storage, 'setItem'>>;
type BookmarkStorageWriter = Pick<Storage, 'setItem'> & Partial<Pick<Storage, 'getItem'>>;

const MAX_TOMBSTONES = 200;
const lastKnownByStorage = new WeakMap<object, Map<string, BookmarkSnapshot[]>>();

function getLastKnownBookmarks(storage: object, scopeKey: string): BookmarkSnapshot[] | undefined {
  return lastKnownByStorage.get(storage)?.get(scopeKey);
}

function setLastKnownBookmarks(storage: object, scopeKey: string, bookmarks: BookmarkSnapshot[]): void {
  let perScope = lastKnownByStorage.get(storage);
  if (!perScope) {
    perScope = new Map();
    lastKnownByStorage.set(storage, perScope);
  }
  perScope.set(scopeKey, bookmarks.map((item) => structuredClone(item)));
}

function sanitizeDeletedIds(raw: unknown): Record<string, string> {
  const safe: Record<string, string> = {};
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {return safe;}
  for (const [id, timestamp] of Object.entries(raw as Record<string, unknown>)) {
    if (isSafeKey(id) && typeof timestamp === 'string' && timestamp.length > 0) {
      safe[id] = timestamp;
    }
  }
  return safe;
}

function pruneDeletedIds(deletedIds: Record<string, string>): Record<string, string> {
  const entries = Object.entries(deletedIds);
  if (entries.length <= MAX_TOMBSTONES) {return deletedIds;}
  entries.sort((a, b) => b[1].localeCompare(a[1]));
  return Object.fromEntries(entries.slice(0, MAX_TOMBSTONES));
}

function tryBackupCorruptBookmarks(
  storage: BookmarkStorageReader,
  scopeKey: string,
  raw: string,
): { readonly backupSaved: boolean; readonly backupError?: string } {
  if (typeof storage.setItem !== 'function') {
    return { backupSaved: false };
  }
  try {
    storage.setItem(`${scopeKey}.corrupt`, raw);
    return { backupSaved: true };
  } catch (error: unknown) {
    return {
      backupError: error instanceof Error ? error.message : String(error),
      backupSaved: false,
    };
  }
}

function parseEnvelopeBookmarks(
  scopeKey: string,
  raw: string,
  storage: BookmarkStorageReader,
): LoadScopedBookmarksResult {
  try {
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
      const backup = tryBackupCorruptBookmarks(storage, scopeKey, raw);
      return {
        ...backup,
        kind: 'corrupt',
        message: 'Stored bookmarks envelope is not an object.',
        status: 'error',
      };
    }
    const envelope = parsed as Partial<StoredBookmarkEnvelope>;
    if (
      envelope.schemaVersion !== INTERACTION_IR_SCHEMA_VERSION
      || envelope.scopeKey !== scopeKey
      || !Array.isArray(envelope.bookmarks)
    ) {
      const backup = tryBackupCorruptBookmarks(storage, scopeKey, raw);
      return {
        ...backup,
        kind: 'corrupt',
        message: 'Stored bookmarks envelope has an invalid schema or scope.',
        status: 'error',
      };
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
    const revision = typeof envelope.revision === 'number' && Number.isInteger(envelope.revision) && envelope.revision >= 0
      ? envelope.revision
      : 0;
    const deletedIds = sanitizeDeletedIds(envelope.deletedIds);
    return { bookmarks: valid, deletedIds, revision, status: 'ok' };
  } catch (error: unknown) {
    const backup = tryBackupCorruptBookmarks(storage, scopeKey, raw);
    return {
      ...backup,
      kind: 'corrupt',
      message: error instanceof Error ? error.message : String(error),
      status: 'error',
    };
  }
}

export function loadScopedBookmarksResult(
  scopeKey: string,
  storage: BookmarkStorageReader | null | undefined = defaultBookmarkStorage(),
): LoadScopedBookmarksResult {
  if (!storage || !scopeKey) {
    return { bookmarks: [], deletedIds: {}, revision: 0, status: 'empty' };
  }
  let raw: string | null = null;
  try {
    raw = storage.getItem(scopeKey);
  } catch (error: unknown) {
    return {
      backupSaved: false,
      kind: 'storage',
      message: error instanceof Error ? error.message : String(error),
      status: 'error',
    };
  }
  if (!raw) {
    setLastKnownBookmarks(storage, scopeKey, []);
    return { bookmarks: [], deletedIds: {}, revision: 0, status: 'empty' };
  }
  const result = parseEnvelopeBookmarks(scopeKey, raw, storage);
  if (result.status === 'ok') {
    setLastKnownBookmarks(storage, scopeKey, result.bookmarks);
  }
  return result;
}

export function loadScopedBookmarks(
  scopeKey: string,
  storage: BookmarkStorageReader | null | undefined = defaultBookmarkStorage(),
): BookmarkSnapshot[] {
  const result = loadScopedBookmarksResult(scopeKey, storage);
  return result.status === 'ok' ? result.bookmarks : [];
}

function sanitizeLocalBookmarkList(
  scopeKey: string,
  bookmarks: readonly BookmarkSnapshot[],
): BookmarkSnapshot[] {
  return bookmarks
    .filter((bm) => !bm.authored && !bm.id.startsWith(AUTHORED_BOOKMARK_ID_PREFIX) && !bm.remote)
    .map((bm) => sanitizeBookmarkSnapshot(bm, scopeKey));
}

function mergeBookmarkLists(
  current: readonly BookmarkSnapshot[],
  currentDeletedIds: Readonly<Record<string, string>>,
  next: readonly BookmarkSnapshot[],
  previous?: readonly BookmarkSnapshot[],
): { readonly bookmarks: BookmarkSnapshot[]; readonly deletedIds: Record<string, string> } {
  const deletedIds: Record<string, string> = { ...currentDeletedIds };
  const merged = new Map<string, BookmarkSnapshot>();
  for (const bm of current) {
    merged.set(bm.id, bm);
  }

  if (previous === undefined) {
    for (const bm of next) {
      delete deletedIds[bm.id];
      merged.set(bm.id, bm);
    }
  } else {
    const prevById = new Map<string, string>();
    for (const bm of previous) {
      prevById.set(bm.id, JSON.stringify(bm));
    }
    const nextById = new Map<string, BookmarkSnapshot>();
    for (const bm of next) {
      nextById.set(bm.id, bm);
    }
    const now = new Date().toISOString();
    for (const prevId of prevById.keys()) {
      if (!nextById.has(prevId)) {
        merged.delete(prevId);
        deletedIds[prevId] = now;
      }
    }
    for (const bm of next) {
      const prevSerialized = prevById.get(bm.id);
      if (prevSerialized === undefined || prevSerialized !== JSON.stringify(bm)) {
        delete deletedIds[bm.id];
        merged.set(bm.id, bm);
      }
    }
  }

  return {
    bookmarks: [...merged.values()],
    deletedIds: pruneDeletedIds(deletedIds),
  };
}

export function saveScopedBookmarksResult(
  scopeKey: string,
  bookmarks: readonly BookmarkSnapshot[],
  storage: BookmarkStorageWriter | null | undefined = defaultBookmarkStorage(),
  options: SaveScopedBookmarksOptions = {},
): SaveScopedBookmarksResult {
  if (!storage || !scopeKey) {
    return { bookmarks: [], ok: true, revision: 0 };
  }
  const sanitizedNext = sanitizeLocalBookmarkList(scopeKey, bookmarks);
  const previous = options.previousBookmarks === undefined
    ? getLastKnownBookmarks(storage, scopeKey)
    : sanitizeLocalBookmarkList(scopeKey, options.previousBookmarks);

  let mergedBookmarks = sanitizedNext;
  let mergedDeletedIds: Record<string, string> = {};
  let nextRevision = 1;

  if (!options.force && typeof storage.getItem === 'function') {
    let currentRaw: string | null;
    try {
      currentRaw = storage.getItem(scopeKey);
    } catch (error: unknown) {
      return {
        kind: 'storage',
        message: error instanceof Error ? error.message : String(error),
        ok: false,
      };
    }
    if (currentRaw) {
      const current = parseEnvelopeBookmarks(scopeKey, currentRaw, storage as BookmarkStorageReader);
      if (current.status === 'error') {
        return { kind: current.kind, message: current.message, ok: false };
      }
      const merged = mergeBookmarkLists(current.bookmarks, current.deletedIds, sanitizedNext, previous);
      mergedBookmarks = merged.bookmarks;
      mergedDeletedIds = merged.deletedIds;
      nextRevision = current.revision + 1;
    }
  }

  const envelope: StoredBookmarkEnvelope = {
    bookmarks: mergedBookmarks,
    ...(Object.keys(mergedDeletedIds).length > 0 ? { deletedIds: mergedDeletedIds } : {}),
    revision: nextRevision,
    schemaVersion: INTERACTION_IR_SCHEMA_VERSION,
    scopeKey,
  };

  try {
    storage.setItem(scopeKey, JSON.stringify(envelope));
  } catch (error: unknown) {
    return {
      kind: 'storage',
      message: error instanceof Error ? error.message : String(error),
      ok: false,
    };
  }

  setLastKnownBookmarks(storage, scopeKey, mergedBookmarks);
  return { bookmarks: mergedBookmarks, ok: true, revision: nextRevision };
}

export interface SaveScopedBookmarksLockedOptions {
  readonly force?: boolean;
  readonly isStale?: () => boolean;
  readonly onComplete?: (result: SaveScopedBookmarksResult) => void;
  readonly previousBookmarks?: readonly BookmarkSnapshot[] | (() => readonly BookmarkSnapshot[] | undefined);
  readonly storage?: BookmarkStorageWriter | null;
}

export function saveScopedBookmarksLocked(
  scopeKey: string,
  bookmarks: readonly BookmarkSnapshot[],
  options: SaveScopedBookmarksLockedOptions = {},
): void {
  const storage = options.storage === undefined ? defaultBookmarkStorage() : options.storage;
  withLocalStorageLock(
    `dataviz.local.bookmarks:${scopeKey}`,
    () => {
      if (options.isStale?.()) {return null;}
      const previousBookmarks = typeof options.previousBookmarks === 'function'
        ? options.previousBookmarks()
        : options.previousBookmarks;
      return saveScopedBookmarksResult(scopeKey, bookmarks, storage, {
        force: options.force,
        previousBookmarks,
      });
    },
    (result) => {
      if (!result || options.isStale?.()) {return;}
      options.onComplete?.(result);
    },
    (error: unknown) => {
      if (options.isStale?.()) {return;}
      options.onComplete?.({
        kind: 'storage',
        message: error instanceof Error ? error.message : String(error),
        ok: false,
      });
    },
  );
}

export function saveScopedBookmarks(
  scopeKey: string,
  bookmarks: readonly BookmarkSnapshot[],
  storage: BookmarkStorageWriter | null | undefined = defaultBookmarkStorage(),
  options: SaveScopedBookmarksOptions = {},
): void {
  const result = saveScopedBookmarksResult(scopeKey, bookmarks, storage, options);
  if (!result.ok) {
    throw new Error(result.message);
  }
}
