import React, { Suspense, lazy, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';

import {
  INTERACTION_IR_SCHEMA_VERSION,
  InteractionEngine,
  derivePageDrills,
  drillPathsFromMetadata,
  hierarchyFilterValue,
  hierarchyLevelsForVisual,
  hierarchyNavigationContractsFromMetadata,
  pageNavWindow,
  visualAtHierarchyLevel,
} from './interactions';
import type {
  DrillSpec,
  InteractionIR,
  InteractionState,
  NavigationAction,
  PageInteractionSpec,
  TooltipKind,
  TooltipSpec,
} from './interactions';
import {
  authoredBookmarksFromPlan,
  bookmarkFromRemote,
  bookmarkPersistenceEnabled,
  bookmarkStateToRemotePayload,
  deriveBookmarkScopeKey,
  loadScopedBookmarks,
  saveScopedBookmarks,
  triggerNativeReportPrint,
} from './report';
import './report/report.css';
import { CredentialWarningBanner } from './security/CredentialWarningBanner';
import { isVersionRuntimeEndpoint, runtimeEndpointFor } from './runtime/endpoints';
import { fetchRuntime, loadQueryClient, loadRuntimeClient, requestAnalysis, RuntimeLoadError } from './runtime/deferred';
import type { RuntimeFetch, RuntimePayload } from './runtime/client';
import { queryBody } from './runtime/queryBody';
import type { RefreshVisualsResult } from './runtime/query';
import type { LoadWindow } from './visuals/base/types';
import type {
  InterpretedVisual,
  RenderPlan,
  Scalar,
  VisualSpec,
} from './runtime/types';
import { displayTitle, renderPlan } from './visuals/base';
import { slicerOptionId } from './visuals/base/SlicerVisual';
import {
  ReportActionButton,
  drillthroughFieldsByPage,
  reportActionsFromPlan,
} from './report/ReportActionButton';
import type { DrillthroughSelection, ReportAction } from './report/ReportActionButton';
import type { RequestAnalysis } from './visuals/advanced/analysisClient';
import { HierarchyNavigatorVisual } from './visuals/advanced/HierarchyNavigatorVisual';
import type { HierarchyNavigatorSelection } from './visuals/advanced/HierarchyNavigatorVisual';
import { MapViewStateContext } from './visuals/advanced/mapViewState';
import type { BookmarkSnapshot, BookmarkVisibility, MapViewState, ParameterStateMap } from './visuals/advanced/types';

export type { RuntimePayload };
export { queryEndpointForRuntime, resultsFromDataset } from './runtime/queryBody';

const loadBookmarkManager = () => lazy(() => import('./visuals/advanced/BookmarkManager'));
const AnalysisVisual = lazy(() => import('./visuals/advanced/AnalysisVisual'));
const PageTooltipOverlay = lazy(() => import('./visuals/advanced/PageTooltip').then((module) => ({ default: module.PageTooltipOverlay })));

class BookmarkPanelBoundary extends React.Component<
  { readonly children: React.ReactNode; readonly onRetry: () => void },
  { readonly error: string | null }
> {
  state = { error: null as string | null };

  static getDerivedStateFromError(error: unknown) {
    return { error: error instanceof Error ? error.message : String(error) };
  }

  render() {
    if (this.state.error) {
      return (
        <div role="alert" className="dv-filter-error">
          No se pudo cargar el gestor de marcadores: {this.state.error}{' '}
          <button
            type="button"
            className="dv-report-action-btn"
            onClick={this.props.onRetry}
          >
            Reintentar
          </button>
        </div>
      );
    }
    return this.props.children;
  }
}

const PAGE_BUTTON_MIN_WIDTH = 128;
const DEFAULT_NAV_VIEWPORT_WIDTH = 1024;
const POWER_BI_UNAVAILABLE_LABELS = new Map([
  ['actionButton', 'Botones de acción'], ['qnaVisual', 'Preguntas y respuestas'],
  ['keyDriversVisual', 'Influenciadores clave'], ['decompositionTreeVisual', 'Árbol de descomposición'],
]);

export interface AppProps {
  locale?: 'en' | 'es';
  initialPayload?: RuntimePayload | null;
  versionId?: string;
  endpoint?: string;
  baseUrl?: string;
  authToken?: string;
  fetchImpl?: RuntimeFetch;
  persistBookmarks?: boolean;
  remoteBookmarks?: boolean;
  navViewportWidth?: number;
}

interface GeometryBounds {
  left: number;
  top: number;
  width: number;
  height: number;
}

interface PageVisual<T> {
  spec: VisualSpec;
  element: T;
}

function visualRect(spec: VisualSpec): GeometryBounds | null {
  const geometry = spec.geometry ?? {};
  const left = Number(geometry.x);
  const top = Number(geometry.y);
  const width = Number(geometry.width);
  const height = Number(geometry.height);
  if (![left, top, width, height].every(Number.isFinite) || width <= 0 || height <= 0) {return null;}
  return { height, left, top, width };
}

function stableValue(value: unknown): unknown {
  if (Array.isArray(value)) {return value.map(stableValue);}
  if (value && typeof value === 'object') {
    return Object.fromEntries(
      Object.entries(value as Record<string, unknown>)
        .sort(([left], [right]) => left.localeCompare(right))
        .map(([key, nested]) => [key, stableValue(nested)]),
    );
  }
  return value;
}

function visualContentSignature(spec: VisualSpec): string {
  return JSON.stringify(stableValue({
    data_roles: spec.data_roles ?? {},
    kind: spec.kind,
    query: spec.query ?? null,
    title: spec.title ?? '',
  }));
}

export function deduplicateCompactReplicas<T>(visuals: PageVisual<T>[]): PageVisual<T>[] {
  const byName = new Map(visuals.map((visual) => [visual.spec.name, visual]));
  return visuals.filter((candidate) => {
    const replicaMatch = candidate.spec.name.match(/^(.*)::\d+$/);
    if (!replicaMatch) {return true;}
    const primary = byName.get(replicaMatch[1]);
    if (!primary || visualContentSignature(primary.spec) !== visualContentSignature(candidate.spec)) {
      return true;
    }
    const primaryRect = visualRect(primary.spec);
    const candidateRect = visualRect(candidate.spec);
    if (!primaryRect || !candidateRect) {return true;}
    return primaryRect.width * primaryRect.height < candidateRect.width * candidateRect.height * 4;
  });
}

export function geometryBounds(visuals: { spec: VisualSpec }[]): GeometryBounds | null {
  const rects = visuals.map(({ spec }) => visualRect(spec));
  if (rects.length === 0 || rects.some((rect) => rect === null)) {return null;}
  const valid = rects as GeometryBounds[];
  const left = Math.min(...valid.map((rect) => rect.left));
  const top = Math.min(...valid.map((rect) => rect.top));
  const right = Math.max(...valid.map((rect) => rect.left + rect.width));
  const bottom = Math.max(...valid.map((rect) => rect.top + rect.height));
  if (right <= left || bottom <= top) {return null;}
  return { height: bottom - top, left, top, width: right - left };
}

function canvasSize(visuals: { spec: VisualSpec }[]): React.CSSProperties {
  const bounds = geometryBounds(visuals);
  if (bounds) {
    return {
      aspectRatio: `${bounds.width} / ${bounds.height}`,
      display: 'block',
      position: 'relative',
      width: '100%',
    };
  }
  return {
    display: 'grid',
    gap: '16px',
    gridAutoRows: 'minmax(180px, auto)',
    gridTemplateColumns: 'repeat(12, minmax(0, 1fr))',
    width: '100%',
  };
}

function layoutRole(spec: VisualSpec): 'hero' | 'support' | 'compact' {
  const geometry = spec.geometry ?? {};
  const width = Number(geometry.width ?? 320);
  const height = Number(geometry.height ?? 180);
  if (width >= 600 && height >= 240) {return 'hero';}
  if (width >= 250 && height >= 180) {return 'support';}
  return 'compact';
}

function geometryStyle(
  visual: VisualSpec,
  visuals: { spec: VisualSpec }[],
): React.CSSProperties {
  const bounds = geometryBounds(visuals);
  const rect = visualRect(visual);
  if (bounds && rect) {
    const compactZone = rect.height < 72 || rect.width < 180;
    return {
      order: Math.round(rect.top - bounds.top),
      borderRadius: compactZone ? 4 : 8,
      height: `${(rect.height / bounds.height) * 100}%`,
      left: `${((rect.left - bounds.left) / bounds.width) * 100}%`,
      padding: compactZone ? 4 : 8,
      position: 'absolute',
      top: `${((rect.top - bounds.top) / bounds.height) * 100}%`,
      width: `${(rect.width / bounds.width) * 100}%`,
      zIndex: visual.kind === 'slicer' || visual.kind === 'text_box' ? 2 : 1,
    };
  }
  const role = layoutRole(visual);
  const supportIndex = visuals
    .filter(({ spec }) => layoutRole(spec) === 'support')
    .findIndex(({ spec }) => spec.name === visual.name);
  if (role === 'hero') {
    return { gridColumn: '5 / -1', gridRow: '1 / span 2', minHeight: 392 };
  }
  if (role === 'support') {
    return { gridColumn: '1 / 5', gridRow: `${supportIndex + 1}`, minHeight: 188 };
  }
  return { gridColumn: 'span 4', minHeight: 156 };
}

function parseTooltipKind(raw: unknown): TooltipKind {
  return raw === 'report_page' || raw === 'custom_fields' ? raw : 'default';
}

function parseMetadataTooltips(
  metadata: Record<string, unknown> | undefined,
  visualPages: ReadonlyMap<string, string>,
): Map<string, TooltipSpec[]> {
  const byPage = new Map<string, TooltipSpec[]>();
  if (!metadata) {return byPage;}

  const addRaw = (rawTt: unknown, fallbackPage?: string) => {
    if (!rawTt || typeof rawTt !== 'object') {return;}
    const tt = rawTt as Record<string, unknown>;
    if (typeof tt.source_visual_id !== 'string') {return;}
    const pageId = typeof tt.page_id === 'string'
      ? tt.page_id
      : (fallbackPage || visualPages.get(tt.source_visual_id) || 'Overview');
    const target_page_id = typeof tt.target_page_id === 'string' ? tt.target_page_id : null;
    const list = byPage.get(pageId) ?? [];
    if (!list.some((existing) => existing.source_visual_id === tt.source_visual_id && existing.target_page_id === target_page_id)) {
      list.push({
        fields: Array.isArray(tt.fields) ? tt.fields.filter((f): f is string => typeof f === 'string') : [],
        kind: parseTooltipKind(tt.kind ?? (fallbackPage ? undefined : (target_page_id ? 'report_page' : 'default'))),
        source_visual_id: tt.source_visual_id,
        target_page_id,
        tooltip_id: typeof tt.tooltip_id === 'string' ? tt.tooltip_id : `tt_${tt.source_visual_id}`,
      });
      byPage.set(pageId, list);
    }
  };

  const rawIr = metadata.interaction_ir;
  if (rawIr && typeof rawIr === 'object' && Array.isArray((rawIr as Record<string, unknown>).pages)) {
    for (const rawPage of (rawIr as { pages: unknown[] }).pages) {
      if (rawPage && typeof rawPage === 'object') {
        const pageRec = rawPage as Record<string, unknown>;
        if (typeof pageRec.page_id === 'string' && pageRec.page_id && Array.isArray(pageRec.tooltips)) {
          for (const rawTt of pageRec.tooltips) {addRaw(rawTt, pageRec.page_id);}
        }
      }
    }
  }

  if (Array.isArray(metadata.tooltips)) {
    for (const rawTt of metadata.tooltips) {addRaw(rawTt);}
  }

  return byPage;
}

function parseMetadataDrillThroughTargets(metadata: Record<string, unknown> | undefined): Map<string, string> {
  const targets = new Map<string, string>();
  const rawIr = metadata?.interaction_ir;
  if (rawIr && typeof rawIr === 'object' && Array.isArray((rawIr as Record<string, unknown>).pages)) {
    for (const rawPage of (rawIr as { pages: unknown[] }).pages) {
      const drills = (rawPage as Record<string, unknown> | null)?.drills;
      if (!Array.isArray(drills)) {continue;}
      for (const rawDrill of drills) {
        const d = rawDrill as Record<string, unknown> | null;
        if (d && typeof d.target_visual_id === 'string' && typeof d.drill_through_page_id === 'string' && d.drill_through_page_id) {
          targets.set(d.target_visual_id, d.drill_through_page_id);
        }
      }
    }
  }
  return targets;
}

function physicalField(plan: RenderPlan, spec: VisualSpec | undefined, fieldName: string) {
  const select = spec?.query?.select;
  const binding: unknown = plan.metadata?.origin === 'power_bi' && Array.isArray(select)
    ? select.find((item) => item?.alias === fieldName)?.expression : undefined;
  return binding && typeof binding === 'object' && 'kind' in binding && binding.kind === 'field_ref'
    && 'entity' in binding && typeof binding.entity === 'string' && binding.entity
    && 'name' in binding && typeof binding.name === 'string' && binding.name
    ? { target_entity: binding.entity, target_field: binding.name } : undefined;
}

export function interactionIRFromPlan(plan: RenderPlan): InteractionIR {
  const pageIds = [...new Set(plan.visuals.map((visual) => visual.page || 'Overview'))];
  const pageIdSet = new Set(pageIds);
  const visualPages = new Map(plan.visuals.map((visual) => [visual.name, visual.page || 'Overview']));
  const visualsByPage = new Map<string, VisualSpec[]>();
  const declaredDrillPaths = drillPathsFromMetadata(plan.metadata);
  const tooltipsByPage = parseMetadataTooltips(plan.metadata, visualPages);
  const drillThroughByVisual = parseMetadataDrillThroughTargets(plan.metadata);

  for (const visual of plan.visuals) {
    const page = visual.page || 'Overview';
    const pageVisuals = visualsByPage.get(page) ?? [];
    pageVisuals.push(visual);
    visualsByPage.set(page, pageVisuals);
  }
  return {
    doc_id: String(plan.metadata?.source_name ?? ''),
    pages: pageIds.map((page_id): PageInteractionSpec => {
      const crossFilters: NonNullable<PageInteractionSpec['cross_filters']> = [];
      const navigations: NavigationAction[] = [];

      for (const interaction of plan.interactions ?? []) {
        if (visualPages.get(interaction.source) !== page_id) {continue;}
        if (interaction.kind === 'filter' || interaction.kind === 'highlight') {
          crossFilters.push({
            behavior: interaction.kind,
            rule_id: `${page_id}:render-plan:${crossFilters.length}`,
            source_visual_id: interaction.source,
            target_visual_ids: [interaction.target],
          });
        } else if (interaction.kind === 'page_navigation' && interaction.target) {
          const targetPage = pageIdSet.has(interaction.target)
            ? interaction.target
            : (visualPages.get(interaction.target) ?? interaction.target);
          navigations.push({
            action_id: interaction.name || `${page_id}:page-nav:${interaction.source}:${targetPage}`,
            kind: 'page_nav',
            target_page_id: targetPage,
            trigger_source_id: interaction.source,
          });
        }
      }

      const pageVisualList = visualsByPage.get(page_id) ?? [];
      const derivedDrills = derivePageDrills(page_id, pageVisualList, declaredDrillPaths);
      const drillByVisual = new Map<string, DrillSpec>(
        derivedDrills.map((d) => [
          d.target_visual_id,
          drillThroughByVisual.has(d.target_visual_id)
            ? { ...d, drill_through_page_id: drillThroughByVisual.get(d.target_visual_id) ?? null }
            : d,
        ]),
      );
      for (const visual of pageVisualList) {
        const dtTarget = drillThroughByVisual.get(visual.name);
        if (dtTarget && !drillByVisual.has(visual.name)) {
          drillByVisual.set(visual.name, {
            allow_drill_down: false,
            allow_drill_up: false,
            current_level_index: 0,
            drill_id: `${page_id}:drill-through:${visual.name}`,
            drill_through_page_id: dtTarget,
            hierarchy_levels: [],
            target_visual_id: visual.name,
          });
        }
      }
      const drills = [...drillByVisual.values()];
      const tooltips = tooltipsByPage.get(page_id) ?? [];

      return {
        page_id,
        cross_filters: crossFilters,
        ...(drills.length > 0 ? { drills } : {}),
        ...(tooltips.length > 0 ? { tooltips } : {}),
        ...(navigations.length > 0 ? { navigations } : {}),
      };
    }),
    schema_version: INTERACTION_IR_SCHEMA_VERSION,
  };
}

function summarizeVisualContext(
  spec: VisualSpec,
  results: Record<string, unknown> | undefined,
  fields?: readonly string[],
): Record<string, unknown> | undefined {
  if (!results) {return undefined;}
  const context: Record<string, unknown> = {};
  const allowedFields = fields && fields.length > 0 ? new Set(fields) : null;
  for (const [key, rawVal] of Object.entries(results)) {
    const cleanKey = key.replace(/^(field|measure|entity):/, '');
    if (allowedFields && !allowedFields.has(cleanKey) && !allowedFields.has(key)) {continue;}
    const val = Array.isArray(rawVal) ? rawVal[0] : rawVal;
    if (typeof val === 'string' || typeof val === 'number' || typeof val === 'boolean') {
      context[cleanKey] = val;
    }
  }
  if (Object.keys(context).length === 0 && spec.title) {
    context.Visual = spec.title;
  }
  return Object.keys(context).length > 0 ? context : undefined;
}

function applyParameterUpdatesToPayload(
  current: RuntimePayload | null,
  updates: Record<string, unknown>,
): RuntimePayload | null {
  if (!current) {return current;}
  const changedResults = { ...current.results.visuals };
  for (const visual of current.plan.visuals) {
    const target = visual.data_roles?.value?.startsWith('parameter:') && visual.kind === 'slicer'
      ? visual.data_roles.value : visual.data_roles?.filter_target;
    if (!target?.startsWith('parameter:')) {continue;}
    const parameter = target.slice('parameter:'.length);
    if (parameter in updates) {
      changedResults[visual.name] = {
        ...changedResults[visual.name],
        [target]: updates[parameter] as Scalar | Scalar[],
      };
    }
  }
  return { ...current, results: { ...current.results, visuals: changedResults } };
}

function activeInteractionTargets(plan: RenderPlan, state: InteractionState | undefined): Set<string> {
  const targets = new Set<string>();
  for (const filter of Object.values(state?.activeFilters ?? {})) {
    const visualNames = filter.scope !== 'workbook' && filter.target_visual_ids?.length
      ? filter.target_visual_ids
      : plan.visuals.filter((visual) => filter.scope === 'workbook' || (visual.page || 'Overview') === state?.currentPageId)
        .map((visual) => visual.name);
    for (const name of visualNames) {targets.add(name);}
  }
  for (const rule of plan.interactions ?? []) {
    if (rule.kind === 'filter' && state?.activeSelections[rule.source]?.selected_values.length) {
      targets.add(rule.target);
    }
  }
  return targets;
}

type RuntimeDataState = 'loading' | 'ready' | 'refreshing' | 'error';

const DATA_STATE_ES: Record<RuntimeDataState, string> = {
  error: 'con error',
  loading: 'cargando',
  ready: 'listos',
  refreshing: 'actualizando',
};

export const App: React.FC<AppProps> = ({
  locale = 'es',
  initialPayload = null,
  versionId,
  endpoint,
  authToken,
  fetchImpl,
  baseUrl,
  persistBookmarks,
  remoteBookmarks = false,
  navViewportWidth,
}) => {
  const [payload, setPayload] = useState<RuntimePayload | null>(initialPayload);
  const [dataState, setDataState] = useState<RuntimeDataState>(initialPayload ? 'ready' : 'loading');
  const [error, setError] = useState('');
  const [activePage, setActivePage] = useState('');
  const [pageLoads, setPageLoads] = useState<ReadonlyMap<string, string | null>>(() => new Map());
  const [runtimeReload, setRuntimeReload] = useState(0);
  const discardedInitialPayload = useRef<RuntimePayload | null>(null);
  const pageSession = useRef<{ controller: AbortController; pendingPages: Set<string> } | null>(null);
  const [filterError, setFilterError] = useState('');
  const [filterValues, setFilterValues] = useState<Record<string, string>>({});
  const [interactionRevision, setInteractionRevision] = useState(0);
  const [parameterValues, setParameterValues] = useState<Record<string, unknown>>({});
  const currentParameters = useRef<Record<string, unknown>>({});
  const [navigatorSelections, setNavigatorSelections] = useState<Record<string, string>>({});
  const [navigatorMarkSelections, setNavigatorMarkSelections] = useState<Record<string, { fieldRef: string; value: string | number }>>({});
  const [measuredNavWidth, setMeasuredNavWidth] = useState<number | null>(null);
  const [bookmarksOpen, setBookmarksOpen] = useState(false);
  const [bookmarkDraftName, setBookmarkDraftName] = useState('');
  const [bookmarkRetryKey, setBookmarkRetryKey] = useState(0);
  const LazyBookmarkManager = useMemo(loadBookmarkManager, [bookmarkRetryKey]);
  const [savedBookmarks, setSavedBookmarks] = useState<BookmarkSnapshot[]>([]);
  const [remoteBookmarksLoading, setRemoteBookmarksLoading] = useState(false);
  const [remoteBookmarksError, setRemoteBookmarksError] = useState('');
  const [remoteBookmarksReload, setRemoteBookmarksReload] = useState(0);
  const [mapViews, setMapViews] = useState<Record<string, MapViewState>>({});
  const [analysis, setAnalysis] = useState<NonNullable<BookmarkSnapshot['analysis']>>({});
  const [activeBookmarkId, setActiveBookmarkId] = useState<string | null>(null);
  const [drillthroughSelection, setDrillthroughSelection] = useState<DrillthroughSelection | null>(null);
  const pendingRefresh = useRef<{ controller: AbortController; targets: Set<string> } | null>(null);
  const interactionResultTargets = useRef(new Set<string>());
  const failedVisuals = useRef(new Map<string, string>());
  const [windows] = useState(() => new WeakMap<object, boolean>());
  const navRef = useRef<HTMLElement | null>(null);
  const runtimeEndpoint = endpoint ?? (versionId ? runtimeEndpointFor(versionId, baseUrl) : undefined);
  const pageByVisual = useMemo(() => new Map(
    payload?.plan.visuals.map((visual) => [visual.name, visual.page || 'Overview']),
  ), [payload?.plan]);
  const pageNames = useMemo(() => [...new Set(pageByVisual.values())], [pageByVisual]);
  const selectedPage = pageNames.includes(activePage) ? activePage : pageNames[0] ?? '';
  const navigators = useMemo(() => hierarchyNavigationContractsFromMetadata(payload?.plan.metadata), [payload?.plan]);
  const useRemoteBookmarks = Boolean(
    remoteBookmarks && runtimeEndpoint && isVersionRuntimeEndpoint(runtimeEndpoint),
  );
  const storeBookmarks = !useRemoteBookmarks
    && !remoteBookmarks
    && bookmarkPersistenceEnabled(Boolean(authToken || fetchImpl), persistBookmarks);
  const planInteractionIr = useMemo(
    () => payload ? interactionIRFromPlan(payload.plan) : null,
    [payload?.plan],
  );
  const reportActions = useMemo(
    () => payload ? reportActionsFromPlan(payload.plan) : new Map<string, ReportAction>(),
    [payload?.plan],
  );
  const drillthroughFields = useMemo(
    () => payload ? drillthroughFieldsByPage(payload.plan, reportActions) : new Map<string, Set<string>>(),
    [payload?.plan, reportActions],
  );
  const interactionEngine = useMemo(
    () => planInteractionIr ? new InteractionEngine(planInteractionIr) : null,
    [planInteractionIr, runtimeEndpoint, versionId, payload?.materialization_token, baseUrl, authToken, fetchImpl],
  );
  const projectVisual = useCallback((visual: VisualSpec): VisualSpec => {
    const drill = interactionEngine?.drillForVisual(visual.name, visual.page || 'Overview');
    return drill ? visualAtHierarchyLevel(visual, drill.hierarchy_levels, drill.current_level_index) : visual;
  }, [interactionEngine]);
  const bookmarkScopeKey = useMemo(
    () => payload ? deriveBookmarkScopeKey({ endpoint: runtimeEndpoint, plan: payload.plan, versionId }) : '',
    [payload?.plan, runtimeEndpoint, versionId],
  );
  const authoredBookmarks = useMemo(
    () => payload ? authoredBookmarksFromPlan(payload.plan, bookmarkScopeKey) : [],
    [payload?.plan, bookmarkScopeKey],
  );
  const parameterStateMap = useMemo((): ParameterStateMap => {
    const out: ParameterStateMap = {};
    for (const [k, v] of Object.entries(parameterValues)) {
      if (v === null || typeof v === 'string' || typeof v === 'number' || typeof v === 'boolean') {
        out[k] = v;
      } else if (Array.isArray(v)) {
        out[k] = v.filter((item): item is string | number => typeof item === 'string' || typeof item === 'number');
      }
    }
    return out;
  }, [parameterValues]);

  useEffect(() => {
    if (navViewportWidth !== undefined || typeof ResizeObserver === 'undefined') {return;}
    const node = navRef.current;
    if (!node) {return;}
    const observer = new ResizeObserver((entries) => {
      const width = entries[0]?.contentRect.width ?? 0;
      if (width > 0) {setMeasuredNavWidth(width);}
    });
    observer.observe(node);
    return () => observer.disconnect();
  }, [navViewportWidth, payload?.plan]);

  useLayoutEffect(() => {
    setAnalysis({});
    setMapViews({});
    setRemoteBookmarksError('');
    if (!bookmarkScopeKey) {
      setSavedBookmarks([]);
      setActiveBookmarkId(null);
      setBookmarkDraftName('');
      return;
    }
    if (useRemoteBookmarks) {
      setSavedBookmarks([]);
      setActiveBookmarkId(null);
      setBookmarkDraftName('');
      return;
    }
    setSavedBookmarks(storeBookmarks ? loadScopedBookmarks(bookmarkScopeKey) : []);
    setActiveBookmarkId(null);
    setBookmarkDraftName('');
  }, [bookmarkScopeKey, storeBookmarks, useRemoteBookmarks, interactionEngine]);

  useEffect(() => {
    if (!useRemoteBookmarks || !runtimeEndpoint || !payload) {
      setRemoteBookmarksLoading(false);
      return;
    }
    const controller = new AbortController();
    setRemoteBookmarksLoading(true);
    setRemoteBookmarksError('');
    void loadRuntimeClient().then((client) => client.listRemoteBookmarks({
      authToken,
      baseUrl,
      fetchImpl,
      runtimeEndpoint,
      signal: controller.signal,
    }).catch((error: unknown) => {
      throw new Error(client.describeRuntimeError(error));
    }))
      .then((items) => {
        if (controller.signal.aborted) {return;}
        setSavedBookmarks(items.map((item) => bookmarkFromRemote(item, bookmarkScopeKey)));
        setRemoteBookmarksError('');
        setRemoteBookmarksLoading(false);
      })
      .catch((error_: unknown) => {
        if (controller.signal.aborted) {return;}
        setSavedBookmarks([]);
        setRemoteBookmarksError(error_ instanceof Error && error_.message || 'No se pudieron cargar los marcadores.');
        setRemoteBookmarksLoading(false);
      });
    return () => controller.abort();
  }, [authToken, baseUrl, bookmarkScopeKey, fetchImpl, payload?.plan, remoteBookmarksReload, runtimeEndpoint, useRemoteBookmarks]);

  const restartRuntime = useCallback(() => {
    pageSession.current?.controller.abort();
    pendingRefresh.current?.controller.abort();
    pendingRefresh.current = null;
    discardedInitialPayload.current = initialPayload;
    setPayload(null);
    setDataState('loading');
    setRuntimeReload((current) => current + 1);
  }, [initialPayload]);

  const requestVisuals = useCallback(async (specs: VisualSpec[], signal: AbortSignal) => {
    if (!runtimeEndpoint || !interactionEngine || !payload) {throw new Error('Runtime unavailable');}
    const more = new Map<string, boolean>();
    const { refreshVisuals } = await loadQueryClient();
    signal.throwIfAborted();
    const result = await refreshVisuals({
      authToken, fetchImpl, runtimeEndpoint, signal,
      materializationToken: payload.materialization_token,
      trustedApiBaseUrl: baseUrl,
      onWindow: (name, hasMore) => more.set(name, hasMore),
      predicatesFor: (name) => interactionEngine.generateAllowlistedQueries(name, pageByVisual.get(name))
        .filter((predicate) => predicate.source !== 'drill'),
      visuals: specs.map((visual) => {
        const defaults = visual.query?.parameters;
        const parameters = { ...(defaults && typeof defaults === 'object' ? defaults : {}), ...currentParameters.current };
        return { ...visual, query: { ...visual.query, parameters } };
      }),
    });
    for (const [name, data] of result.updates) {
      const hasMore = more.get(name);
      if (hasMore !== undefined) {windows.set(data, hasMore);}
    }
    return result;
  }, [authToken, baseUrl, fetchImpl, interactionEngine, pageByVisual, payload, runtimeEndpoint, windows]);

  const analyze = useMemo<RequestAnalysis | undefined>(() => runtimeEndpoint ? (request, signal) => requestAnalysis({
    authToken, baseUrl, fetchImpl, materializationToken: payload?.materialization_token, runtimeEndpoint,
  }, request, signal) : undefined, [authToken, baseUrl, fetchImpl, payload?.materialization_token, runtimeEndpoint]);

  const analysisSpec = useCallback((visual: VisualSpec): VisualSpec => {
    if (!visual.query || !interactionEngine) {return visual;}
    const defaults = visual.query.parameters;
    const parameters = { ...(defaults && typeof defaults === 'object' ? defaults : {}), ...currentParameters.current };
    try {
      const predicates = interactionEngine.generateAllowlistedQueries(visual.name, pageByVisual.get(visual.name))
        .filter((predicate) => predicate.source !== 'drill');
      return { ...visual, query: JSON.parse(queryBody({ ...visual, query: { ...visual.query, parameters } }, predicates)) as VisualSpec['query'] };
    } catch {
      return { ...visual, query: null };
    }
  }, [interactionEngine, pageByVisual]);

  const requestDetails = useCallback((specs: VisualSpec[], signal: AbortSignal) =>
    requestVisuals(specs, signal).then((result) => {
      if (result.failures.length) {
        throw Object.assign(new Error('Invalid detail query'), { status: result.failures[0].status });
      }
      return result;
    }).catch((error: unknown) => {
      if (!signal.aborted && error instanceof Error && 'status' in error) {
        if (error.status === 412) {restartRuntime();}
        if (error.status === 401 || error.status === 403) {
          pageSession.current?.controller.abort();
          pendingRefresh.current?.controller.abort();
          setPayload(null);
          setError('Se requiere autenticación o el alcance es insuficiente.');
          setDataState('error');
        }
      }
      throw error;
    }), [requestVisuals, restartRuntime]);

  const loadWindow = useCallback<LoadWindow>((spec, offset, signal) =>
    requestDetails([{ ...spec, query: { ...spec.query, offset } }], signal).then((result) => {
      const data = result.updates[0]?.[1];
      if (!data || !windows.has(data)) {throw new Error('Invalid query window');}
      return { data, hasMore: windows.get(data) === true };
    }), [requestDetails, windows]);

  const refreshVisuals = useCallback(async (
    candidates: VisualSpec[],
  ) => {
    if (!payload || !runtimeEndpoint || !interactionEngine || candidates.length === 0) {return;}
    const previous = pendingRefresh.current;
    const targets = new Set(previous?.targets);
    candidates.forEach((visual) => targets.add(visual.name));
    const parameterizedCandidates = payload.plan.visuals
      .filter((visual) => targets.has(visual.name) && visual.query)
      .map(projectVisual);
    previous?.controller.abort();
    const controller = new AbortController();
    const run = { controller, targets };
    pendingRefresh.current = run;
    setDataState('refreshing');
    let updates: RefreshVisualsResult['updates'] = [];
    let failureStatus: number | undefined;
    try {
      const result = await requestVisuals(parameterizedCandidates, controller.signal);
      if (controller.signal.aborted || run !== pendingRefresh.current) {return;}
      updates = result.updates;
    } catch (error: unknown) {
      if (controller.signal.aborted || run !== pendingRefresh.current) {return;}
      failureStatus = error instanceof Error && 'status' in error && typeof error.status === 'number' ? error.status : undefined;
      if (failureStatus === 412 && payload.materialization_token) {
        restartRuntime();
        return;
      }
      if (failureStatus === 401 || failureStatus === 403) {
        controller.abort();
        pendingRefresh.current = null;
        pageSession.current?.controller.abort();
        setPayload(null);
        setError('Se requiere autenticación o el alcance es insuficiente.');
        setDataState('error');
        return;
      }
    }
    pendingRefresh.current = null;
    const changes = new Map(updates);
    const tooltip = interactionEngine.getState().activeTooltip;
    if (tooltip && targets.has(tooltip.source_visual_id)) {
      interactionEngine.hideTooltip();
      setInteractionRevision((rev) => rev + 1);
    }
    for (const { name, title } of parameterizedCandidates) {
      interactionResultTargets.current.add(name);
      if (changes.has(name)) {failedVisuals.current.delete(name);}
      else {
        failedVisuals.current.set(name, failureStatus ? `${title || name} (${failureStatus})` : title || name);
        changes.set(name, {});
      }
    }
    setPayload((current) => current && current.plan === payload.plan && current.materialization_token === payload.materialization_token ? {
      ...current,
      results: {
        ...current.results,
        visuals: { ...current.results.visuals, ...Object.fromEntries(changes) },
      },
    } : current);
    setFilterError([...failedVisuals.current.values()].join(', '));
    setDataState(failedVisuals.current.size ? 'error' : 'ready');
  }, [interactionEngine, payload, projectVisual, requestVisuals, restartRuntime, runtimeEndpoint]);

  const handleFilterChange = useCallback(async (sourceVisual: InterpretedVisual, optionId: string, value: Scalar) => {
    if (!payload || !interactionEngine) {return;}
    const targetRole = sourceVisual.roles.filter_target ?? sourceVisual.roles.value;
    if (!targetRole?.ref.startsWith('field:')) {return;}
    const fieldName = targetRole.ref.slice('field:'.length);
    const sourceSpec = payload.plan.visuals.find((visual) => visual.name === sourceVisual.name);
    const sourceDatasource = String(sourceSpec?.query?.from_datasource ?? '');
    if (!sourceDatasource) {return;}

    const field = physicalField(payload.plan, sourceSpec, fieldName);
    const rules = (payload.plan.interactions ?? []).filter((rule) => rule.source === sourceVisual.name && (rule.kind === 'filter' || rule.kind === 'highlight'));
    const explicitTargets = new Set(rules.filter((rule) => rule.kind === 'filter').map((rule) => rule.target));
    const sourcePage = sourceSpec?.page || 'Overview';
    const candidates = payload.plan.visuals.filter((visual) => (
      visual.query
      && (String(visual.query.from_datasource ?? '') === sourceDatasource || (field && explicitTargets.has(visual.name)))
      && visual.name !== sourceVisual.name
      && (rules.length === 0 ? (visual.page || 'Overview') === sourcePage : explicitTargets.has(visual.name))
    ));
    const setRole = sourceVisual.roles.value;
    if (setRole?.ref.startsWith('parameter:') && value !== null) {
      const name = setRole.ref.slice('parameter:'.length);
      const previous = currentParameters.current[name] ?? setRole.data;
      const members = new Set(Array.isArray(previous) ? previous : []);
      if (members.has(value)) {members.delete(value);} else {members.add(value);}
      const updates = { [name]: [...members] };
      currentParameters.current = { ...currentParameters.current, ...updates };
      setParameterValues(currentParameters.current);
      setActiveBookmarkId(null);
      setPayload((current) => applyParameterUpdatesToPayload(current, updates));
      await refreshVisuals(candidates);
      return;
    }
    if (optionId && value !== null && candidates.length > 0) {
      interactionEngine.applyFilter({
        filter_id: sourceVisual.name,
        is_interactive_slicer: true,
        name: sourceVisual.title,
        operator: 'equals',
        scope: 'page',
        ...(field ?? { target_field: fieldName }),
        target_visual_ids: candidates.map((visual) => visual.name),
        values: [value],
      });
    } else {
      interactionEngine.removeFilter(sourceVisual.name);
    }
    setActiveBookmarkId(null);
    setFilterValues((current) => ({ ...current, [sourceVisual.name]: optionId }));
    await refreshVisuals(candidates);
  }, [interactionEngine, payload, refreshVisuals]);

  const handleDataSelect = useCallback(async (
    sourceVisual: InterpretedVisual,
    fieldRef: string,
    value: string | number,
    rowIndex?: number,
  ) => {
    if (!payload || !interactionEngine || !fieldRef.startsWith('field:')) {return;}
    const fieldName = fieldRef.slice('field:'.length);
    const sourceSpec = payload.plan.visuals.find((visual) => visual.name === sourceVisual.name);
    if (!sourceSpec) {return;}
    const sourcePage = sourceSpec.page || 'Overview';
    if (drillthroughFields.get(sourcePage)?.has(fieldName)) {
      setDrillthroughSelection((current) => (
        current?.pageId === sourcePage && current.field === fieldName && current.value === value
          ? null
          : { field: fieldName, pageId: sourcePage, target: physicalField(payload.plan, sourceSpec, fieldName), value }
      ));
    }
    const listenerNavigator = hierarchyNavigationContractsFromMetadata(payload.plan.metadata).find(
      (navigator) => navigator.sourceSelection.listen && sourceSpec.name === navigator.sourceVisualId,
    );
    if (listenerNavigator) {
      const sourceResults = payload.results.visuals[sourceSpec.name] ?? {};
      const selectedColumn = sourceResults[fieldRef];
      const inferredIndex = rowIndex ?? (Array.isArray(selectedColumn)
        ? selectedColumn.findIndex((item) => String(item) === String(value))
        : 0);
      const ids = sourceResults[`field:${listenerNavigator.data.idField}`];
      const labels = sourceResults[`field:${listenerNavigator.data.labelField}`];
      const id = Array.isArray(ids) ? ids[inferredIndex] : ids;
      const label = Array.isArray(labels) ? labels[inferredIndex] : labels;
      if (id !== null && id !== undefined) {
        const humanLabel = label === null || label === undefined ? String(id) : String(label);
        handleNavigatorSelect(listenerNavigator, { id: String(id), label: humanLabel, path: [humanLabel] });
        return;
      }
    }
    const sourceDatasource = String(sourceSpec.query?.from_datasource ?? '');
    if (!sourceDatasource) {return;}
    const explicitTargets = new Set(
      (payload.plan.interactions ?? [])
        .filter((rule) => rule.kind === 'filter' && rule.source === sourceVisual.name)
        .map((rule) => rule.target),
    );
    if (explicitTargets.size === 0) {return;}
    const candidates = payload.plan.visuals.filter((visual) => (
      visual.query
      && String(visual.query.from_datasource ?? '') === sourceDatasource
      && explicitTargets.has(visual.name)
    ));
    interactionEngine.select(sourceVisual.name, fieldName, [value]);
    setActiveBookmarkId(null);
    setInteractionRevision((rev) => rev + 1);
    await refreshVisuals(candidates);
  }, [drillthroughFields, interactionEngine, payload, refreshVisuals]);

  useLayoutEffect(() => {
    setActivePage('');
    setFilterValues({});
    currentParameters.current = {};
    setParameterValues({});
    setNavigatorSelections({});
    setNavigatorMarkSelections({});
    setDrillthroughSelection(null);
    setBookmarksOpen(false);
    setBookmarkDraftName('');
    setActiveBookmarkId(null);
    interactionResultTargets.current.clear();
  }, [interactionEngine]);

  useLayoutEffect(() => {
    const controller = new AbortController();
    pageSession.current = { controller, pendingPages: new Set() };
    failedVisuals.current.clear();
    setFilterError('');
    setPageLoads(new Map());
    const dispose = () => {
      controller.abort();
      pendingRefresh.current?.controller.abort();
      pendingRefresh.current = null;
      pageSession.current = null;
    };
    if (initialPayload && initialPayload !== discardedInitialPayload.current) {
      setPayload(initialPayload);
      setError('');
      setDataState('ready');
      return dispose;
    }
    setPayload(null);
    if (!runtimeEndpoint) {
      setError('version id is required');
      setDataState('error');
      return dispose;
    }

    setError('');
    setDataState('loading');
    void fetchRuntime({
      authToken,
      baseUrl,
      fetchImpl,
      endpoint: runtimeEndpoint,
      page: isVersionRuntimeEndpoint(runtimeEndpoint) ? 'first' : undefined,
      signal: controller.signal,
    })
      .then((data) => {
        if (controller.signal.aborted) {return;}
        setPayload(data);
        setError('');
        setDataState('ready');
      })
      .catch((error: unknown) => {
        if (controller.signal.aborted || (error instanceof RuntimeLoadError && error.code === 'aborted')) {return;}
        setError(error instanceof Error && error.message || 'DataVIZ runtime unavailable');
        setDataState('error');
      });

    return dispose;
  }, [baseUrl, runtimeEndpoint, initialPayload, versionId, authToken, fetchImpl, runtimeReload]);

  const materializationToken = payload?.materialization_token;
  const loadPage = useCallback((pageId: string) => {
    const session = pageSession.current;
    if (!runtimeEndpoint || !session || session.controller.signal.aborted || session.pendingPages.has(pageId)) {return;}
    const { controller, pendingPages } = session;
    pendingPages.add(pageId);
    setPageLoads((current) => {
      if (!current.has(pageId)) {return current;}
      const next = new Map(current);
      next.delete(pageId);
      return next;
    });
    void fetchRuntime({
      authToken, baseUrl, fetchImpl, endpoint: runtimeEndpoint, page: { id: pageId, materializationToken }, signal: controller.signal,
    }).then((data) => {
      if (controller.signal.aborted) {return;}
      setPayload((current) => {
        if (!current || controller.signal.aborted) {return current;}
        const visuals = { ...data.results.visuals, ...current.results.visuals };
        const forecastModels = data.results.forecast_models;
        return {
          ...current,
          results: {
            ...current.results,
            visuals,
            ...(forecastModels && { forecast_models: { ...current.results.forecast_models, ...forecastModels } }),
          },
        };
      });
      setPageLoads((current) => new Map(current).set(pageId, null));
    }).catch((error: unknown) => {
      if (controller.signal.aborted || (error instanceof RuntimeLoadError && error.code === 'aborted')) {return;}
      if (error instanceof RuntimeLoadError && error.code === 'materialization_changed') {
        restartRuntime();
        return;
      }
      if (error instanceof RuntimeLoadError && error.code === 'auth') {
        controller.abort();
        pendingRefresh.current?.controller.abort();
        pendingRefresh.current = null;
        setPayload(null);
        setError(error.message);
        setDataState('error');
        return;
      }
      setPageLoads((current) => new Map(current).set(pageId, error instanceof Error ? error.message : String(error)));
    }).finally(() => pendingPages.delete(pageId));
  }, [authToken, baseUrl, fetchImpl, materializationToken, restartRuntime, runtimeEndpoint]);

  const projectedPlan = useMemo(() => payload && ({
    ...payload.plan,
    visuals: payload.plan.visuals.map(projectVisual),
  }), [payload?.plan, projectVisual, activePage, interactionRevision]);
  const interactionState = useMemo(() => interactionEngine?.getState(), [
    interactionEngine, activePage, filterValues, interactionRevision, parameterValues,
  ]);
  const activeTooltip = interactionState?.activeTooltip ?? null;
  const tooltipPage = activeTooltip?.kind === 'report_page' && activeTooltip.target_page_id
    && pageNames.includes(activeTooltip.target_page_id) ? activeTooltip.target_page_id : undefined;
  const selectedNavigators = useMemo(() => navigators.filter((navigator) => navigator.pageId === selectedPage),
    [navigators, selectedPage]);
  const canvasPages = useMemo(() => new Set([selectedPage, ...selectedNavigators.flatMap((navigator) => {
    const sourcePage = pageByVisual.get(navigator.sourceVisualId);
    return sourcePage ? [sourcePage] : [];
  })]), [pageByVisual, selectedNavigators, selectedPage]);
  const initialPage = payload?.page_id;
  const canvasReady = !initialPage || [...canvasPages].every((page) => page === initialPage || pageLoads.get(page) === null);
  const tooltipReady = !initialPage || tooltipPage === initialPage || (tooltipPage !== undefined && pageLoads.get(tooltipPage) === null);
  const requiredPages = useMemo(() => tooltipPage ? [...canvasPages, tooltipPage] : [...canvasPages], [canvasPages, tooltipPage]);
  useEffect(() => {
    if (!initialPage) {return;}
    for (const page of requiredPages) {
      if (page && page !== initialPage && !pageLoads.has(page)) {loadPage(page);}
    }
  }, [initialPage, loadPage, pageLoads, requiredPages]);
  const { rendered, renderError } = useMemo(() => {
    if (!payload || !projectedPlan) {return { rendered: [], renderError: '' };}
    try {
      const dataSelectionSources = new Set(
        (payload.plan.interactions ?? [])
          .filter((rule) => rule.kind === 'filter' || rule.kind === 'highlight')
          .map((rule) => rule.source),
      );
      for (const visual of payload.plan.visuals) {
        const fields = drillthroughFields.get(visual.page || 'Overview');
        if (fields && Object.values(visual.data_roles ?? {}).some((ref) => ref.startsWith('field:') && fields.has(ref.slice('field:'.length)))) {
          dataSelectionSources.add(visual.name);
        }
      }
      for (const navigator of hierarchyNavigationContractsFromMetadata(payload.plan.metadata)) {
        if (!navigator.sourceSelection.listen) {continue;}
        const source = payload.plan.visuals.find((visual) => visual.name === navigator.sourceVisualId);
        if (source) {dataSelectionSources.add(source.name);}
      }
      return {
        renderError: '',
        rendered: renderPlan(
          projectedPlan,
          payload.results,
          (visual, optionId, value) => {
            void handleFilterChange(visual, optionId, value);
          },
          filterValues,
          (visual, fieldRef, value, rowIndex) => {
            void handleDataSelect(visual, fieldRef, value, rowIndex);
          },
          (visual) => dataSelectionSources.has(visual.name),
          (visual) => navigatorMarkSelections[visual.name],
          runtimeEndpoint && dataState !== 'refreshing' ? loadWindow : undefined,
          windows,
        ),
      };
    } catch (error: unknown) {
      return { rendered: [], renderError: String(error instanceof Error ? error.message : error) };
    }
  }, [dataState, drillthroughFields, filterValues, handleDataSelect, handleFilterChange, loadWindow, navigatorMarkSelections, payload, projectedPlan, runtimeEndpoint, windows]);

  const mapViewContextValue = useMemo(() => ({
    onChange: (visualName: string, next: MapViewState) => {
      setActiveBookmarkId(null);
      setMapViews((current) => ({ ...current, [visualName]: next }));
    },
    views: mapViews,
  }), [mapViews]);

  const activeError = error || renderError;
  if (activeError) {return <main role="alert" className="dv-runtime-error">Runtime de DataVIZ no disponible: {activeError}</main>;}
  if (dataState === 'loading' || !payload) {return <main aria-busy="true" className="dv-runtime-loading">Cargando DataVIZ…</main>;}

  if (!payload.plan.visuals || payload.plan.visuals.length === 0) {
    return (
      <main className="dv-runtime-empty">
        <p>Sin visuales.</p>
      </main>
    );
  }

  const pages = new Map<string, PageVisual<React.ReactElement>[]>();
  const embeddedAppData: React.ReactElement[] = [];
  const unavailable = new Set<string>();
  const pageTitles = payload.plan.metadata?.page_titles;
  const pageTitle = (id: string) => {
    const title = pageTitles && typeof pageTitles === 'object' && Object.hasOwn(pageTitles, id)
      ? Reflect.get(pageTitles, id) : undefined;
    return typeof title === 'string' && title.trim() ? title : id;
  };
  payload.plan.visuals.forEach((spec, index) => {
    if (spec.geometry?.visibility === 'hidden') {return;}
    const page = spec.page || 'Overview';
    const items = pages.get(page) ?? [];
    if (payload.plan.metadata?.origin === 'power_bi' && spec.kind === 'custom_visual'
      && !spec.custom_spec && spec.query && spec.title?.startsWith('PowerApps_')) {
      if (page === selectedPage) {embeddedAppData.push(rendered[index]);}
      pages.set(page, items);
      return;
    }
    if (payload.plan.metadata?.origin === 'power_bi' && !spec.query && !spec.custom_spec && !reportActions.has(spec.name)) {
      if (spec.kind === 'text_box' && spec.title === 'textbox') {return;}
      if (spec.kind === 'custom_visual') {
        const title = spec.title ?? '';
        if (page === selectedPage && !['shape', 'basicShape', 'visualGroup'].includes(title)) {
          unavailable.add(POWER_BI_UNAVAILABLE_LABELS.get(title) ?? (title || 'Visual personalizado'));
        }
        return;
      }
    }
    items.push({ element: rendered[index], spec });
    pages.set(page, items);
  });
  const reportContext = String(
    (payload.plan.metadata?.source as Record<string, unknown> | undefined)?.artifact_name
    || 'DataVIZ report',
  );
  const activeFilterLabels = Object.values(interactionState?.activeFilters ?? {})
    .map((filter) => `${filter.target_field} ${filter.operator} ${filter.values ?? []}`);
  for (const selection of Object.values(interactionState?.activeSelections ?? {})) {
    if (selection.selected_values.length) {activeFilterLabels.push(`${selection.target_field} = ${selection.selected_values}`);}
  }
  for (const visual of payload.plan.visuals) {
    const role = visual.data_roles?.value;
    if (visual.kind !== 'slicer' || visual.page !== selectedPage || !role?.startsWith('parameter:')) {continue;}
    const name = role.slice('parameter:'.length);
    const members = parameterValues[name];
    if (Array.isArray(members) && members.length) {activeFilterLabels.push(`${name}: ${members.length}`);}
  }
  const activeFilterCount = activeFilterLabels.length;
  const selectedPageVisuals = pages.get(selectedPage) ?? [];
  const selectedVisuals = deduplicateCompactReplicas(selectedPageVisuals);
  const navigatorVisuals: PageVisual<React.ReactElement>[] = selectedNavigators.flatMap((navigator) => {
    const sourceSpec = payload.plan.visuals.find((visual) => visual.name === navigator.sourceVisualId);
    if (!sourceSpec) {return [];}
    const sourceResults = payload.results.visuals[sourceSpec.name] ?? {};
    const spec: VisualSpec = {
      geometry: navigator.geometry,
      kind: 'hierarchy_navigator',
      name: `${navigator.pageId}::hierarchy-navigator::${navigator.navigationId}`,
    };
    return [{
      element: (
        <HierarchyNavigatorVisual
          navigator={navigator}
          onSelect={(selection) => handleNavigatorSelect(navigator, selection)}
          results={sourceResults}
          selectedId={navigatorSelections[navigator.navigationId]}
          sourceRoles={sourceSpec.data_roles ?? {}}
        />
      ),
      spec,
    }];
  });
  const layoutVisuals = [...selectedVisuals, ...navigatorVisuals];
  const usesGeometryLayout = geometryBounds(layoutVisuals) !== null;
  const hasActiveFilters = activeFilterCount > 0 || Object.keys(navigatorSelections).length > 0 || Object.keys(parameterValues).length > 0;

  const selectedPageFilterCapable = (
    selectedVisuals.some(({ spec }) => spec.kind === 'slicer'
      && Object.values(spec.data_roles ?? {}).some((ref) => String(ref).startsWith('field:')))
    || (payload.plan.interactions ?? []).some((rule) => (
      rule.kind === 'filter' && pageByVisual.get(rule.source) === selectedPage
    ))
  );
  const showClearFilters = hasActiveFilters || selectedPageFilterCapable;
  const declaredDrillPaths = drillPathsFromMetadata(payload.plan.metadata);

  const selectedDrills = selectedVisuals
    .map((visual) => ({ levels: hierarchyLevelsForVisual(visual.spec, declaredDrillPaths), visual }))
    .filter((entry) => entry.levels.length >= 2);

  const currentPageIr = planInteractionIr?.pages?.find((p) => p.page_id === selectedPage);
  const detailTargetsByVisual = new Map<string, string>();
  for (const nav of currentPageIr?.navigations ?? []) {
    if (nav.kind === 'page_nav' && nav.target_page_id && pageNames.includes(nav.target_page_id)) {
      detailTargetsByVisual.set(nav.trigger_source_id, nav.target_page_id);
    }
  }
  for (const drill of currentPageIr?.drills ?? []) {
    if (drill.drill_through_page_id && pageNames.includes(drill.drill_through_page_id)) {
      detailTargetsByVisual.set(drill.target_visual_id, drill.drill_through_page_id);
    }
  }
  const tooltipSpecsByVisual = new Map<string, TooltipSpec>();
  for (const tt of currentPageIr?.tooltips ?? []) {
    tooltipSpecsByVisual.set(tt.source_visual_id, tt);
  }

  const availableNavWidth = navViewportWidth ?? measuredNavWidth ?? DEFAULT_NAV_VIEWPORT_WIDTH;
  const navVisibleCount = Math.max(1, Math.floor(availableNavWidth / PAGE_BUTTON_MIN_WIDTH));
  const navWindow = pageNavWindow(pageNames, selectedPage, navVisibleCount);

  const navigateToPage = (page: string) => {
    interactionEngine?.navigate({
      action_id: `page-nav:${page}`,
      kind: 'page_nav',
      target_page_id: page,
      trigger_source_id: 'page-nav',
    });
    setActivePage(page);
  };

  const handleBackNavigation = () => {
    if (!interactionEngine) {return;}
    const nextState = interactionEngine.navigate({
      action_id: 'nav-back',
      kind: 'back',
      trigger_source_id: 'toolbar-back',
    });
    setActivePage(nextState.currentPageId);
    setInteractionRevision((rev) => rev + 1);
  };

  const handleReportAction = (sourceVisualName: string, action: ReportAction) => {
    if (!interactionEngine) {return;}
    const actionId = `${sourceVisualName}::action`;
    let nextState: ReturnType<InteractionEngine['getState']>;
    if (action.kind === 'back') {
      nextState = interactionEngine.navigate({ action_id: actionId, kind: 'back', trigger_source_id: sourceVisualName });
    } else if (action.kind === 'drillthrough') {
      const selection = drillthroughSelection;
      if (!selection || selection.pageId !== selectedPage || !action.fields.includes(selection.field)) {return;}
      interactionEngine.navigate({
        action_id: actionId, kind: 'page_nav', target_page_id: action.targetPageId, trigger_source_id: sourceVisualName,
      });
      const targetVisuals = (pages.get(action.targetPageId) ?? []).map(({ spec }) => spec).filter((spec) => spec.query);
      nextState = interactionEngine.applyFilter({
        filter_id: `drillthrough:${action.targetPageId}`,
        operator: 'in',
        scope: 'page',
        ...(selection.target ?? { target_field: selection.field }),
        target_visual_ids: targetVisuals.map((spec) => spec.name),
        values: [selection.value],
      });
      if (targetVisuals.length > 0 && runtimeEndpoint) {void refreshVisuals(targetVisuals);}
    } else if (action.targetPageId) {
      nextState = interactionEngine.navigate(action.kind === 'page'
        ? { action_id: actionId, kind: 'page_nav', target_page_id: action.targetPageId, trigger_source_id: sourceVisualName }
        : { action_id: actionId, kind: 'bookmark', parameters: { page_id: action.targetPageId }, trigger_source_id: sourceVisualName });
    } else {
      return;
    }
    setActivePage(nextState.currentPageId);
    setInteractionRevision((rev) => rev + 1);
  };

  const handleDetailNavigation = (sourceVisualName: string, targetPage: string) => {
    if (!interactionEngine) {return;}
    const hasDrillThroughSpec = Boolean(interactionState?.activeDrills[sourceVisualName]?.drill_through_page_id);
    const nextState = hasDrillThroughSpec
      ? interactionEngine.drillThrough(sourceVisualName, targetPage)
      : interactionEngine.navigate({
        action_id: `detail-nav:${sourceVisualName}:${targetPage}`,
        kind: 'page_nav',
        target_page_id: targetPage,
        trigger_source_id: sourceVisualName,
      });
    setActivePage(nextState.currentPageId);
    setInteractionRevision((rev) => rev + 1);
    const targetVisuals = (pages.get(targetPage) ?? [])
      .map(({ spec }) => spec)
      .filter((spec) => spec.query);
    if (targetVisuals.length > 0 && runtimeEndpoint) {
      void refreshVisuals(targetVisuals);
    }
  };

  const handleToggleTooltipPreview = (spec: VisualSpec, ttSpec: TooltipSpec) => {
    if (!interactionEngine) {return;}
    const currentTooltip = interactionEngine.getState().activeTooltip;
    if (currentTooltip?.source_visual_id === spec.name) {
      interactionEngine.hideTooltip();
      setInteractionRevision((rev) => rev + 1);
      return;
    }
    const dataContext = summarizeVisualContext(spec, payload.results.visuals[spec.name], ttSpec.fields);
    interactionEngine.showTooltip(spec.name, dataContext);
    setInteractionRevision((rev) => rev + 1);
  };

  const replacePageSlicers = (page: string, values: Record<string, string>) => {
    setFilterValues((current) => Object.fromEntries([
      ...Object.entries(current).filter(([name]) => pageByVisual.get(name) !== page),
      ...Object.entries(values).filter(([name]) => pageByVisual.get(name) === page),
    ]));
  };

  const clearFilters = () => {
    const parameters = currentParameters.current;
    const hasParameterUpdates = Object.keys(parameters).length > 0;
    const affected = activeInteractionTargets(payload.plan, interactionState);
    const candidates = payload.plan.visuals.filter((spec) => spec.query && (
      affected.has(spec.name)
      || (hasParameterUpdates && (pageByVisual.get(spec.name) === selectedPage || interactionResultTargets.current.has(spec.name)))
    ));
    interactionEngine?.navigate({
      action_id: `clear-filters:${selectedPage}`,
      kind: 'clear_filters',
      trigger_source_id: 'clear-filters',
    });
    setActiveBookmarkId(null);
    replacePageSlicers(selectedPage, {});
    const clearedParameters = Object.fromEntries(payload.plan.visuals.flatMap((visual) => (
      Object.entries(visual.query?.parameters ?? {})
    )));
    const indicatorUpdates = Object.fromEntries(Object.keys(parameters).map((key) => [key, clearedParameters[key] ?? null]));
    currentParameters.current = {};
    setParameterValues({});
    setNavigatorSelections({});
    setNavigatorMarkSelections({});
    setDrillthroughSelection(null);
    setPayload((current) => applyParameterUpdatesToPayload(current, indicatorUpdates));
    setInteractionRevision((value) => value + 1);
    void refreshVisuals(candidates);
  };

  function handleNavigatorSelect(
    navigator: ReturnType<typeof hierarchyNavigationContractsFromMetadata>[number],
    selection: HierarchyNavigatorSelection,
  ) {
    if (!payload) {return;}
    const updates: Record<string, unknown> = {};
    if (navigator.mode === 'recursive') {
      if (navigator.selectionParameters.id) {updates[navigator.selectionParameters.id] = selection.id;}
      if (navigator.selectionParameters.label) {updates[navigator.selectionParameters.label] = selection.label;}
    } else {
      navigator.selectionParameters.path.forEach((parameter, index) => {
        if (parameter) {updates[parameter] = selection.path[index] ?? 'Null';}
      });
      if (navigator.selectionParameters.depth) {updates[navigator.selectionParameters.depth] = selection.path.length;}
      if (navigator.selectionParameters.id) {updates[navigator.selectionParameters.id] = selection.id;}
      if (navigator.selectionParameters.label) {updates[navigator.selectionParameters.label] = selection.label;}
    }
    const nextParameters = { ...currentParameters.current, ...updates };
    currentParameters.current = nextParameters;
    setParameterValues(nextParameters);
    setActiveBookmarkId(null);
    setNavigatorSelections((current) => ({ ...current, [navigator.navigationId]: selection.id }));
    const sourceSpec = payload.plan.visuals.find((visual) => visual.name === navigator.sourceVisualId);
    const sourceDatasource = String(sourceSpec?.query?.from_datasource ?? '');
    const candidates = payload.plan.visuals.filter((visual) => (
      visual.query
      && visual.page === navigator.pageId
      && (!sourceDatasource || String(visual.query.from_datasource ?? '') === sourceDatasource)
    ));
    if (navigator.sourceSelection.emitField && sourceSpec) {
      setNavigatorMarkSelections((current) => ({
        ...current,
        [sourceSpec.name]: {
          fieldRef: `field:${navigator.sourceSelection.emitField}`,
          value: selection.id,
        },
      }));
    }
    if (navigator.filter && interactionEngine && sourceSpec) {
      const filterValue = hierarchyFilterValue(
        navigator,
        selection,
        payload.results.visuals[sourceSpec.name] ?? {},
      );
      if (filterValue !== undefined && filterValue !== null) {
        interactionEngine.applyFilter({
          filter_id: `hierarchy-navigator:${navigator.navigationId}`,
          is_interactive_slicer: true,
          name: 'Hierarchy Navigator',
          operator: 'equals',
          scope: 'page',
          target_field: navigator.filter.targetField,
          target_visual_ids: candidates.map((visual) => visual.name),
          values: [filterValue],
        });
      }
    }
    setPayload((current) => applyParameterUpdatesToPayload(current, updates));
    void refreshVisuals(candidates);
  }

  const handleDrill = (visualName: string, direction: 'down' | 'up') => {
    if (!interactionEngine) {return;}
    if (direction === 'down') {interactionEngine.drillDown(visualName);}
    else {interactionEngine.drillUp(visualName);}
    setActiveBookmarkId(null);
    setInteractionRevision((rev) => rev + 1);
    const sourceVisual = payload.plan.visuals.find((visual) => visual.name === visualName);
    if (sourceVisual?.query) {void refreshVisuals([sourceVisual]);}
  };

  const handleApplyBookmark = (snapshot: BookmarkSnapshot) => {
    if (!interactionEngine) {return;}
    if (snapshot.scopeKey && bookmarkScopeKey && snapshot.scopeKey !== bookmarkScopeKey) {
      return;
    }
    const targetPage = pageNames.includes(snapshot.targetPageId) ? snapshot.targetPageId : selectedPage;
    const restoredState = interactionEngine.restoreSnapshot({
      activeDrills: snapshot.activeDrills,
      activeFilters: snapshot.activeFilters,
      activeSelections: snapshot.activeSelections,
      targetPageId: targetPage,
    });

    setActiveBookmarkId(snapshot.id);
    setAnalysis(snapshot.analysis ?? {});
    setMapViews(snapshot.mapViews ? structuredClone(snapshot.mapViews) : {});
    setDrillthroughSelection(null);
    setActivePage(restoredState.currentPageId);

    const restoredSlicers: Record<string, string> = snapshot.slicerValues
      ? { ...snapshot.slicerValues }
      : {};
    for (const [filterId, filter] of Object.entries(restoredState.activeFilters)) {
      const value = filter.values?.[0];
      if (filter.is_interactive_slicer && (typeof value === 'string' || typeof value === 'number' || typeof value === 'boolean')) {
        restoredSlicers[filterId] = slicerOptionId(value);
      }
    }
    replacePageSlicers(targetPage, restoredSlicers);

    const nextParameters: Record<string, unknown> = { ...snapshot.parameterStates };
    currentParameters.current = nextParameters;
    setParameterValues(nextParameters);
    setNavigatorSelections(snapshot.navigatorSelections ? { ...snapshot.navigatorSelections } : {});
    setNavigatorMarkSelections(
      snapshot.navigatorMarkSelections ? structuredClone(snapshot.navigatorMarkSelections) : {},
    );
    setInteractionRevision((rev) => rev + 1);
    setPayload((current) => applyParameterUpdatesToPayload(current, nextParameters));

    const restoredTargets = activeInteractionTargets(payload.plan, restoredState);
    const pageCandidates = payload.plan.visuals.filter((spec) => spec.query && (
      interactionResultTargets.current.has(spec.name) || pendingRefresh.current?.targets.has(spec.name) || restoredTargets.has(spec.name)
      || (spec.kind !== 'slicer' && (spec.page || 'Overview') === targetPage)
    ));

    void refreshVisuals(pageCandidates);
  };

  const handleBookmarkListChange = (nextBookmarks: BookmarkSnapshot[]) => {
    setSavedBookmarks(nextBookmarks);
    if (bookmarkScopeKey && storeBookmarks && !useRemoteBookmarks) {
      saveScopedBookmarks(bookmarkScopeKey, nextBookmarks);
    }
  };

  const handleCreateRemoteBookmark = async (draft: BookmarkSnapshot): Promise<BookmarkSnapshot> => {
    if (!runtimeEndpoint) {throw new Error('Runtime endpoint unavailable');}
    const { createRemoteBookmark } = await loadRuntimeClient();
    const created = await createRemoteBookmark(
      { authToken, baseUrl, fetchImpl, runtimeEndpoint },
      {
        ...(draft.description ? { description: draft.description } : {}),
        name: draft.name,
        state: bookmarkStateToRemotePayload(draft),
        visibility: 'private',
      },
    );
    const mapped = bookmarkFromRemote(created, bookmarkScopeKey);
    setSavedBookmarks((current) => [mapped, ...current.filter((item) => item.id !== mapped.id)]);
    return mapped;
  };

  const handleDeleteRemoteBookmark = async (bookmarkId: string): Promise<void> => {
    if (!runtimeEndpoint) {throw new Error('Runtime endpoint unavailable');}
    const { deleteRemoteBookmark } = await loadRuntimeClient();
    await deleteRemoteBookmark({ authToken, baseUrl, fetchImpl, runtimeEndpoint }, bookmarkId);
    setSavedBookmarks((current) => current.filter((item) => item.id !== bookmarkId));
    setActiveBookmarkId((current) => (current === bookmarkId ? null : current));
  };

  const handleShareRemoteBookmark = async (
    bookmarkId: string,
    visibility: BookmarkVisibility,
    sharedWith: readonly string[],
  ): Promise<BookmarkSnapshot> => {
    if (!runtimeEndpoint) {throw new Error('Runtime endpoint unavailable');}
    const { shareRemoteBookmark } = await loadRuntimeClient();
    const updated = await shareRemoteBookmark(
      { authToken, baseUrl, fetchImpl, runtimeEndpoint },
      bookmarkId,
      { shared_with: sharedWith, visibility },
    );
    const mapped = bookmarkFromRemote(updated, bookmarkScopeKey);
    setSavedBookmarks((current) => current.map((item) => (item.id === mapped.id ? mapped : item)));
    return mapped;
  };

  let activeTooltipPlan: RenderPlan | undefined;
  if (tooltipPage && tooltipReady) {
    const targetVisuals = (projectedPlan ?? payload.plan).visuals.filter(
      (v) => (v.page || 'Overview') === tooltipPage,
    );
    if (targetVisuals.length > 0) {
      activeTooltipPlan = {
        ...payload.plan,
        visuals: targetVisuals,
      };
    }
  }

  const navigationHistory = interactionState?.navigationHistory ?? [selectedPage];
  const canNavigateBack = navigationHistory.length > 1;
  const previousPageName = canNavigateBack ? navigationHistory[navigationHistory.length - 2] : '';
  const canvasState = canvasReady ? dataState : [...canvasPages].some((page) => pageLoads.get(page)) ? 'error' : 'loading';

  return (
    <main className="dv-runtime">
      {payload.credential_scan && <CredentialWarningBanner report={payload.credential_scan} />}
      <p className="dv-report-status" role="status">
        <strong>{reportContext}</strong> | Datos {DATA_STATE_ES[canvasState]} | {pageTitle(selectedPage)} | Filtros {activeFilterCount}
        {activeFilterLabels.map((label) => <span key={label}>{label}</span>)}
      </p>
      {filterError && <p className="dv-filter-error" role="alert">Filtro no aplicado: {filterError}</p>}
      {[...new Set(requiredPages)].map((page) => {
        const failure = pageLoads.get(page);
        return failure && (
          <div className="dv-filter-error" key={page} role="alert">
            {page}: {failure} <button onClick={() => loadPage(page)} type="button">Reintentar</button>
          </div>
        );
      })}
      <div className="dv-report-toolbar" role="toolbar" aria-label="Acciones del reporte">
        {showClearFilters && (
          <button
            className="dv-clear-filters"
            disabled={!hasActiveFilters}
            onClick={clearFilters}
            title={hasActiveFilters ? undefined : 'Sin filtros activos en esta página'}
            type="button"
          >
            Limpiar filtros
          </button>
        )}
        {canNavigateBack && (
          <button
            aria-label={`Volver a la página anterior (${pageTitle(previousPageName)})`}
            className="dv-report-action-btn"
            onClick={handleBackNavigation}
            type="button"
          >
            Volver a {pageTitle(previousPageName)}
          </button>
        )}
        <button
          aria-expanded={bookmarksOpen}
          aria-label={locale === 'en' ? 'Personal bookmarks' : 'Marcadores personales'}
          className="dv-report-action-btn"
          onClick={() => setBookmarksOpen((open) => !open)}
          type="button"
        >
          {locale === 'en' ? 'Bookmarks' : 'Marcadores'} ({savedBookmarks.length + authoredBookmarks.length})
        </button>
        <button
          aria-label={locale === 'en' ? 'Print or save as PDF' : 'Imprimir o guardar como PDF del navegador'}
          className="dv-report-action-btn"
          disabled={!canvasReady}
          onClick={() => {
            triggerNativeReportPrint({
              pageTitle: selectedPage,
              reportTitle: reportContext,
            });
          }}
          type="button"
        >
          {locale === 'en' ? 'Print view (PDF)' : 'Imprimir vista (PDF)'}
        </button>
      </div>
      {bookmarksOpen && interactionState && (
        <div
          className="dv-report-bookmarks-panel"
          onKeyDown={(e) => {
            if (e.key === 'Escape') {
              setBookmarksOpen(false);
            }
          }}
        >
          <BookmarkPanelBoundary key={bookmarkRetryKey} onRetry={() => setBookmarkRetryKey((k) => k + 1)}>
            <Suspense
              fallback={
                <p role="status" aria-busy="true">
                  Cargando marcadores…
                </p>
              }
            >
              <LazyBookmarkManager
                activeBookmarkId={activeBookmarkId}
                authoredBookmarks={authoredBookmarks}
                currentAppState={{
                  activeDrills: interactionState.activeDrills,
                  activeFilters: interactionState.activeFilters,
                  activeSelections: interactionState.activeSelections,
                  analysis,
                  currentPageId: selectedPage,
                  mapViews,
                  navigatorMarkSelections,
                  navigatorSelections,
                  parameterStates: parameterStateMap,
                  slicerValues: filterValues,
                }}
                draftName={bookmarkDraftName}
                error={remoteBookmarksError}
                initialBookmarks={savedBookmarks}
                loading={remoteBookmarksLoading}
                onApplyBookmark={handleApplyBookmark}
                onBookmarkListChange={handleBookmarkListChange}
                onCaptured={setActiveBookmarkId}
                onCreateBookmark={useRemoteBookmarks ? handleCreateRemoteBookmark : undefined}
                onDeleteBookmark={useRemoteBookmarks ? handleDeleteRemoteBookmark : undefined}
                onDraftNameChange={setBookmarkDraftName}
                onRetryLoad={useRemoteBookmarks ? () => setRemoteBookmarksReload((n) => n + 1) : undefined}
                onShareBookmark={useRemoteBookmarks ? handleShareRemoteBookmark : undefined}
                remoteMode={useRemoteBookmarks}
                scopeKey={bookmarkScopeKey}
              />
            </Suspense>
          </BookmarkPanelBoundary>
        </div>
      )}
      {pageNames.length > 1 && (
        <nav
          aria-label="Páginas del reporte"
          className="dv-page-nav"
          ref={navRef}
        >
          {navWindow.hasOverflow && (
            <button
              aria-label="Ir a la página anterior"
              disabled={!navWindow.canPrev}
              title={navWindow.canPrev ? undefined : 'Ya estás en la primera página'}
              onClick={() => {
                const target = pageNames[pageNames.indexOf(selectedPage) - 1];
                if (target) {navigateToPage(target);}
              }}
              type="button"
            >
              &lsaquo;
            </button>
          )}
          {navWindow.visible.map((page) => (
            <button
              aria-current={page === selectedPage ? 'page' : undefined}
              key={page}
              onClick={() => navigateToPage(page)}
              type="button"
            >
              {pageTitle(page)}
            </button>
          ))}
          {navWindow.hasOverflow && (
            <>
              <button
                aria-label="Ir a la página siguiente"
                disabled={!navWindow.canNext}
                title={navWindow.canNext ? undefined : 'Ya estás en la última página'}
                onClick={() => {
                  const target = pageNames[pageNames.indexOf(selectedPage) + 1];
                  if (target) {navigateToPage(target);}
                }}
                type="button"
              >
                &rsaquo;
              </button>
              <span aria-live="polite" className="dv-page-nav-status">
                Página {navWindow.position} de {navWindow.total}
              </span>
            </>
          )}
        </nav>
      )}
      {canvasReady && selectedDrills.length > 0 && (
        <div aria-label="Navegación de jerarquía" className="dv-drill-bar" role="group">
          {selectedDrills.map(({ visual, levels }) => {
            const levelIndex = Math.min(interactionState?.activeDrills[visual.spec.name]?.current_level_index ?? 0, levels.length - 1);
            const drillTitle = displayTitle(visual.spec.title || visual.spec.name, visual.spec.name);
            const canDown = levelIndex < levels.length - 1;
            const canUp = levelIndex > 0;
            return (
              <div
                className="dv-drill-control"
                key={visual.spec.name}
              >
                <span className="dv-drill-title">{drillTitle}</span>
                <button
                  aria-label={`Subir nivel ${drillTitle}`}
                  disabled={!canUp}
                  onClick={() => handleDrill(visual.spec.name, 'up')}
                  title={canUp ? undefined : 'Ya estás en el nivel superior'}
                  type="button"
                >
                  Subir nivel
                </button>
                <span aria-live="polite" className="dv-drill-level">
                  Nivel actual: {levels[levelIndex]}
                </span>
                <button
                  aria-label={`Bajar nivel ${drillTitle}`}
                  disabled={!canDown}
                  onClick={() => handleDrill(visual.spec.name, 'down')}
                  title={canDown ? undefined : 'Ya estás en el nivel más profundo'}
                  type="button"
                >
                  Bajar nivel
                </button>
              </div>
            );
          })}
        </div>
      )}
      <section aria-busy={canvasState === 'loading'} className="dv-page" data-page={selectedPage}>
        <h1>{pageTitle(selectedPage)}</h1>
        {unavailable.size > 0 && <p className="dv-unavailable" role="note">No disponible en esta vista: {[...unavailable].join(', ')}.</p>}
        {canvasReady && <MapViewStateContext.Provider value={mapViewContextValue}><div className="dv-canvas-viewport">
          <div
            className={`dv-canvas ${usesGeometryLayout ? 'dv-canvas--geometry' : 'dv-canvas--grid'}`}
            style={canvasSize(layoutVisuals)}
          >
            {selectedVisuals.map(({ spec, element }) => {
              const reportAction = reportActions.get(spec.name);
              const detailTarget = reportAction ? undefined : detailTargetsByVisual.get(spec.name);
              const ttSpec = tooltipSpecsByVisual.get(spec.name);
              const visualTitle = displayTitle(spec.title ?? '', spec.name);
              const isTooltipOpen = activeTooltip?.source_visual_id === spec.name;
              return (
                <article
                  className={`dv-visual dv-visual--${layoutRole(spec)}`}
                  data-visual-kind={spec.kind}
                  key={spec.name}
                  style={geometryStyle(spec, layoutVisuals)}
                >
                  {(detailTarget || ttSpec) && (
                    <div className="dv-visual-context-actions">
                      {detailTarget && (
                        <button
                          aria-label={`Ir a detalle ${detailTarget} desde ${visualTitle}`}
                          className="dv-visual-context-btn"
                          onClick={() => handleDetailNavigation(spec.name, detailTarget)}
                          type="button"
                        >
                          Ir a detalle: {detailTarget}
                        </button>
                      )}
                      {ttSpec && (
                        <button
                          aria-expanded={isTooltipOpen}
                          aria-label={`Vista previa de detalle para ${visualTitle}`}
                          className="dv-visual-context-btn"
                          onClick={() => handleToggleTooltipPreview(spec, ttSpec)}
                          type="button"
                        >
                          {ttSpec.target_page_id ? `Vista previa: ${ttSpec.target_page_id}` : 'Detalle emergente'}
                        </button>
                      )}
                    </div>
                  )}
                  {reportAction ? (
                    <ReportActionButton
                      action={reportAction}
                      disabledReason={reportAction.kind === 'drillthrough' && !(
                        drillthroughSelection?.pageId === selectedPage
                        && reportAction.fields.includes(drillthroughSelection.field)
                      ) ? `Selecciona un valor de ${reportAction.fields.join(' o ')} para habilitar` : undefined}
                      label={spec.title && spec.title !== 'actionButton' ? spec.title : undefined}
                      onActivate={() => handleReportAction(spec.name, reportAction)}
                    />
                  ) : ['decomposition_tree', 'key_influencers', 'qna'].includes(spec.kind) ? (
                    <React.Suspense fallback={<p role="status">Cargando análisis…</p>}>
                      <AnalysisVisual spec={analysisSpec(spec)} plan={payload.plan} data={payload.results.visuals[spec.name]}
                        state={analysis[spec.name]} analyze={dataState === 'ready' ? analyze : undefined}
                        onChange={(state) => {
                          setActiveBookmarkId(null);
                          setAnalysis((current) => ({ ...current, [spec.name]: state }));
                        }} />
                    </React.Suspense>
                  ) : element}
                </article>
              );
            })}
            {navigatorVisuals.map(({ spec, element }) => (
              <article
                className="dv-visual dv-visual--hierarchy-navigator"
                data-visual-kind={spec.kind}
                key={spec.name}
                style={geometryStyle(spec, layoutVisuals)}
              >
                {element}
              </article>
            ))}
          </div>
        </div></MapViewStateContext.Provider>}
        {canvasReady && embeddedAppData.map((element) => (
          <details className="dv-embedded-data" key={element.key}>
            <summary>Ver datos de Power Apps</summary>
            <div>{element}</div>
          </details>
        ))}
      </section>
      {activeTooltip && (
        <Suspense fallback={null}>
        <PageTooltipOverlay
          onClose={() => {
            interactionEngine?.hideTooltip();
            setInteractionRevision((rev) => rev + 1);
          }}
          state={{
            tooltipId: activeTooltip.tooltip_id,
            dataContext: activeTooltip.dataPoint,
            isVisible: true,
            position: { x: 100, y: 120 },
            sourceVisualId: activeTooltip.source_visual_id,
            targetPageId: activeTooltip.target_page_id ?? selectedPage,
          }}
          targetPlan={activeTooltipPlan}
          targetResults={payload.results}
        />
        </Suspense>
      )}
    </main>
  );
};

export default App;
