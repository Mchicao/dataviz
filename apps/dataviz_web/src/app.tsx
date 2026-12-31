import React, { Suspense, lazy, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';

import { swapSheets } from './sheetSwap';
import { INTERACTION_IR_SCHEMA_VERSION } from './interactions/types';
import { InteractionEngine } from './interactions/engine';
import {
  derivePageDrills,
  drillPathsFromMetadata,
  hierarchyLevelsForVisual,
  navigationContracts,
  pageNavWindow,
  visualAtHierarchyLevel,
} from './interactions/navigation';
import type {
  ActiveSelection,
  DrillSpec,
  InteractionIR,
  InteractionState,
  NavigationAction,
  PageInteractionSpec,
  TooltipKind,
  TooltipSpec,
} from './interactions/types';
import type * as BookmarkSession from './report/bookmarkSession';
import type * as MarkRules from './interactions/markRules';
import type * as NavigatorRules from './visuals/advanced/HierarchyNavigatorVisual';
import type { BookmarkScopeInput } from './report/bookmarkScope';
import './report/report.css';
import { readingOrder, visualFocus } from './report/visualOrder';
import { coversSlicerTop } from './visuals/base/slicerCaption';
import type { NavigatorChoice } from './report/ReportNavigator';
import type { ToggledVisuals } from './report/toggledFocus';
import { missingPage, missingVisual, visualCaption } from './report/bookmarkLabels';
import { keepFocusInside } from './keepFocus';
import { ViewerSkeleton, VisualKindSkeleton } from './skeleton/ViewerSkeleton';
import { usePanelFocus } from './usePanelFocus';
import { isVersionRuntimeEndpoint, runtimeEndpointFor } from './runtime/endpoints';
import { completeTotals, fetchRuntime, loadQueryClient, loadRuntimeClient, requestAnalysis, RuntimeLoadError } from './runtime/deferred';
import type { NavigationContract } from './interactions/navigation';
import type { RuntimeFetch, RuntimePayload } from './runtime/client';
import { hasInteractionsOff, interactionPages, slicerDefaults } from './interactions/slicerDefaults';
import { hasMarkRules, isMarkRule, otherMarkFields } from './interactions/markActions';
import type { BookmarkManagerProps } from './visuals/advanced/BookmarkManager';
import type { MarkAction, MarkEffect, MarkSelection, SelectedMark } from './interactions/markActions';
import type { RefreshVisualsResult } from './runtime/query';
import type { FilterChoice, LoadTotals, LoadWindow, SelectedFieldValue } from './visuals/base/types';
import { ImageClientContext } from './visuals/base/imageClient';
import type {
  InterpretedVisual,
  ParameterValue,
  QueryResults,
  RenderPlan,
  VisualSpec,
} from './runtime/types';
import { shownPageIds } from './runtime/types';
import type Renderer from './report/renderer';
import { defaultRenderer, loadReportRenderer } from './report/rendererSource';
import { displayTitle, importedVisualTitle, undrawnDecoration } from './visuals/base/title';
import { shownRows } from './visuals/base/data';
import { activeFilterLabel, slicerShown } from './interactions/filterLabels';
import { applyParameterUpdatesToPayload } from './interactions/parameterPayload';
import { activeInteractionTargets, changedTargets, parameterTargets, readsSource } from './interactions/planTargets';
import { pageLabel, tr, uiLang } from './uiText';
import { pagePicture, pictureSurface } from './visuals/base/pagePicture';
import type { PictureState } from './visuals/base/pagePicture';
import { ZoomableViewport } from './runtime/ZoomableViewport';
import {
  DARK_SURFACE_TOKENS,
  backdrops,
  importedText,
  isAlphaHex,
  isDarkSurface,
  isOpaqueHex,
  isVisualBackground,
  surfaceAccent,
} from './visuals/base/surfaceContrast';
import type { DrillthroughSelection, ReportAction } from './report/ReportActionButton';
import type { RequestAnalysis } from './visuals/advanced/analysisClient';
import type { NavigatorEffect } from './visuals/advanced/navigatorContract';
import { MapViewStateContext } from './visuals/advanced/mapViewState';
import type { BookmarkSnapshot, BookmarkVisibility, MapViewState } from './visuals/advanced/types';

export type { RuntimePayload };

const loadToggledFocus = () => import('./report/toggledFocus');
let bookmarkCodec: typeof BookmarkSession | undefined;
const loadBookmarks = async () => (bookmarkCodec = await import('./report/bookmarkSession'));
let markRules: typeof MarkRules | undefined;
const loadMarkRules = async () => (markRules = await import('./interactions/markRules'));
const hasStoredBookmarks = () => {
  try {
    return Object.keys(window.localStorage).some((key) => key.startsWith('dataviz.report.bookmarks.'));
  } catch {
    return false;
  }
};
const loadBookmarkManager = () => lazy(async () => {
  const [{ default: Manager }, { deriveBookmarkScopeKey }] = await Promise.all([import('./visuals/advanced/BookmarkManager'), loadBookmarks()]);
  return {
    default: ({ scope, ...props }: BookmarkManagerProps & { scope: BookmarkScopeInput }) => <Manager {...props} scopeKey={deriveBookmarkScopeKey(scope)} />,
  };
});
let navigatorRules: typeof NavigatorRules | undefined;
const loadNavigator = async () => (navigatorRules = await import('./visuals/advanced/HierarchyNavigatorVisual'));
const HierarchyNavigator = lazy(loadNavigator);
const ReportNavigator = lazy(() => import('./report/ReportNavigator'));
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
          {tr('No se pudo cargar el gestor de marcadores:', 'The bookmark manager could not be loaded:')} {this.state.error}{' '}
          <button
            type="button"
            className="dv-report-action-btn"
            onClick={this.props.onRetry}
          >
            {tr('Reintentar', 'Retry')}
          </button>
        </div>
      );
    }
    return this.props.children;
  }
}

const PAGE_BUTTON_MIN_WIDTH = 128;
const DEFAULT_NAV_VIEWPORT_WIDTH = 1024;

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
  shell?: boolean;
  reportName?: string;
}

function reportNameFor(payload: RuntimePayload | null, projectName?: string): string {
  const source = payload?.plan.metadata?.source as Record<string, unknown> | undefined;
  return [projectName, payload?.plan.metadata?.title, source?.artifact_name]
    .map((name) => String(name ?? '').trim())
    .find((name) => name && !/^source(?:\.\w+)?$/.test(name)) ?? tr('Informe', 'Report');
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

function layerOf(visual: VisualSpec, visuals: { spec: VisualSpec }[]): number {
  if (visual.kind === 'slicer') {return visuals.length + 1;}
  const level = Number(visual.geometry?.z_index ?? 0);
  const isText = visual.kind === 'text_box';
  return 1 + visuals.filter(({ spec }) => {
    const other = Number(spec.geometry?.z_index ?? 0);
    return other < level || (other === level && isText && spec.kind !== 'text_box');
  }).length;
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
      zIndex: layerOf(visual, visuals),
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

function pagePictureStyle(page: VisualSpec, visuals: { spec: VisualSpec }[]): React.CSSProperties {
  const { height, left, top, width } = geometryStyle(page, visuals);
  return { height, left, top, width };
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

  for (const { page_id: page, tooltips } of interactionPages(metadata)) {
    if (typeof page === 'string' && page && Array.isArray(tooltips)) {
      for (const rawTt of tooltips) {addRaw(rawTt, page);}
    }
  }

  if (Array.isArray(metadata.tooltips)) {
    for (const rawTt of metadata.tooltips) {addRaw(rawTt);}
  }

  return byPage;
}

function parseMetadataDrillThroughTargets(metadata: Record<string, unknown> | undefined): Map<string, string> {
  const targets = new Map<string, string>();
  for (const { drills } of interactionPages(metadata)) {
    for (const d of (Array.isArray(drills) ? drills : []) as (Record<string, unknown> | null)[]) {
      if (d && typeof d.target_visual_id === 'string' && typeof d.drill_through_page_id === 'string' && d.drill_through_page_id) {
        targets.set(d.target_visual_id, d.drill_through_page_id);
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

function selectionMark(visual: InterpretedVisual, selections: Record<string, ActiveSelection> = {}) {
  const select = visual.query?.select;
  const [first, ...extra] = Object.values(selections).flatMap((selection) => {
    const { selected_values: [value], target_entity: entity, target_field: field } = selection;
    if (selection.source_visual_id !== visual.name || (typeof value !== 'string' && typeof value !== 'number')) {return [];}
    const names = [field, `${entity}.${field}`, Array.isArray(select) && select.find((item) => item?.expression?.kind === 'field_ref'
      && item.expression.name === field && (!entity || item.expression.entity === entity))?.alias];
    const fieldRef = Object.values(visual.roles).find(({ ref }) => names.some((name) => ref === `field:${name}`))?.ref;
    return fieldRef ? [{ fieldRef, value }] : [];
  });
  return first && { ...first, extra };
}

function reportPageIds(plan: RenderPlan): string[] {
  const localPageOrder = plan.metadata?.page_order;
  const declared = plan.metadata?.local_authoring === true && Array.isArray(localPageOrder)
    ? localPageOrder.filter((page): page is string => typeof page === 'string' && Boolean(page))
    : [];
  return [...new Set([...declared, ...plan.visuals.map((visual) => visual.page || 'Overview')])];
}

export function interactionIRFromPlan(plan: RenderPlan): InteractionIR {
  const pageIds = reportPageIds(plan);
  const pageIdSet = new Set(pageIds);
  const visualPages = new Map(plan.visuals.map((visual) => [visual.name, visual.page || 'Overview']));
  const visualsByPage = new Map<string, VisualSpec[]>();
  const declaredDrillPaths = drillPathsFromMetadata(plan.metadata);
  const defaults = slicerDefaults(plan);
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
        } else if (interaction.kind === 'page_navigation' && interaction.target && !isMarkRule(interaction)) {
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
      for (const visual of pageVisualList) {
        if (crossFilters.some((rule) => rule.source_visual_id === visual.name) || !hasInteractionsOff(plan, visual)) {continue;}
        crossFilters.push({ behavior: 'none', rule_id: `${page_id}:off:${visual.name}`, source_visual_id: visual.name });
      }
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
      const filters = defaults.filter((entry) => (visualPages.get(entry.slicer) ?? 'Overview') === page_id).map((entry) => ({
        filter_id: entry.slicer,
        is_interactive_slicer: true,
        operator: entry.operator,
        scope: 'page' as const,
        target_field: entry.field,
        target_visual_ids: [...entry.targets],
        values: [...entry.values],
      }));

      return {
        page_id,
        ...(filters.length > 0 ? { filters } : {}),
        cross_filters: crossFilters,
        ...(drills.length > 0 ? { drills } : {}),
        ...(tooltips.length > 0 ? { tooltips } : {}),
        ...(navigations.length > 0 ? { navigations } : {}),
      };
    }),
    schema_version: INTERACTION_IR_SCHEMA_VERSION,
  };
}

function rowLimitedAfterRefresh(
  current: RuntimePayload,
  changes: ReadonlyMap<string, QueryResults>,
  windows: WeakMap<object, boolean>,
): string[] {
  const kept = (current.results.row_limited ?? []).filter((name) => !changes.has(name));
  for (const [name, data] of changes) {
    const limit = current.plan.visuals.find((visual) => visual.name === name)?.query?.limit;
    if (windows.get(data) && (typeof limit !== 'number' || shownRows(data) < limit)) {kept.push(name);}
  }
  return kept;
}

type RuntimeDataState = 'empty' | 'loading' | 'ready' | 'refreshing' | 'error';

function accessError(): string {
  return tr('Inicia sesión de nuevo o solicita acceso a este informe.', 'Sign in again or ask for access to this report.');
}

function dataStateLabel(state: RuntimeDataState): string {
  switch (state) {
    case 'error': {return tr('Datos con error', 'Data error');}
    case 'loading': {return tr('Datos cargando', 'Data loading');}
    case 'ready': {return tr('Datos listos', 'Data ready');}
    default: {return tr('Datos actualizando', 'Data refreshing');}
  }
}

const ACTION_ICONS = {
  back: 'M10 3 5 8l5 5',
  bookmark: 'M4 2.5h8v11L8 10.5l-4 3z',
  clear: 'M2 3h12L9.5 8.5V13l-3-1.5v-3zM11 11l3.5 3.5M14.5 11 11 14.5',
  print: 'M4.5 6V2h7v4M4.5 12H2V6h12v6h-2.5M4.5 9.5h7V14h-7z',
};

function ActionIcon({ name }: { name: keyof typeof ACTION_ICONS }) {
  return (
    <svg aria-hidden="true" className="dv-action-icon" fill="none" height="16" stroke="currentColor" strokeLinejoin="round" strokeWidth="1.3" viewBox="0 0 16 16" width="16">
      <path d={ACTION_ICONS[name]} />
    </svg>
  );
}

export const App: React.FC<AppProps & { renderer?: typeof Renderer }> = ({
  renderer: initialRenderer = defaultRenderer,
  locale = uiLang(),
  initialPayload = null,
  versionId,
  endpoint,
  authToken,
  fetchImpl,
  baseUrl,
  persistBookmarks,
  remoteBookmarks = false,
  navViewportWidth,
  shell = false,
  reportName,
}) => {
  const [renderer, setRenderer] = useState(initialRenderer);
  const [payload, setPayload] = useState<RuntimePayload | null>(initialPayload);
  const reportContext = reportNameFor(payload, reportName);
  const titledReport = shell && payload ? reportContext.replace(/\.(?:twbx?|pbi[xpt])$/i, '') : '';
  useEffect(() => {
    if (!titledReport) {return;}
    const previous = document.title;
    document.title = `${titledReport} · DataVIZ`;
    return () => {document.title = previous;};
  }, [titledReport]);
  const [dataState, setDataState] = useState<RuntimeDataState>(initialPayload ? 'ready' : 'loading');
  const [error, setError] = useState('');
  const [canRetryLoad, setCanRetryLoad] = useState(false);
  const retryPending = useRef(false);
  const retried = useRef(false);
  const retryRef = useRef<HTMLButtonElement>(null);
  const errorRef = useRef<HTMLElement>(null);
  const loadingRef = useRef<HTMLElement>(null);
  const emptyRef = useRef<HTMLElement>(null);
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
  const parameterDefaults = useRef<Record<string, unknown>>({});
  const [navigatorSelections, setNavigatorSelections] = useState<Record<string, string>>({});
  const [navigatorMarkSelections, setNavigatorMarkSelections] = useState<Record<string, { fieldRef: string; value: string | number }>>({});
  const [markSelections, setMarkSelections] = useState<Record<string, SelectedMark>>({});
  const [markHighlights, setMarkHighlights] = useState<Record<string, MarkSelection>>({});
  const [measuredNavWidth, setMeasuredNavWidth] = useState<number | null>(null);
  const [bookmarksOpen, setBookmarksOpen] = useState(false);
  const bookmarksPanel = usePanelFocus<HTMLDivElement>(bookmarksOpen);
  const bookmarkLabel = locale === 'en' ? 'Personal bookmarks' : 'Marcadores personales';
  const pageRef = useRef<HTMLElement>(null);
  const [toggled, setToggled] = useState<ToggledVisuals | null>(null);
  const concealedNames = useRef<ReadonlySet<string>>(new Set());
  const deferredRefresh = useRef(new Set<string>());
  const [bookmarkDraftName, setBookmarkDraftName] = useState('');
  const [bookmarkRetryKey, setBookmarkRetryKey] = useState(0);
  const LazyBookmarkManager = useMemo(loadBookmarkManager, [bookmarkRetryKey]);
  const [savedBookmarks, setSavedBookmarks] = useState<BookmarkSnapshot[]>([]);
  const [authoredBookmarks, setAuthoredBookmarks] = useState<BookmarkSnapshot[]>([]);
  const [bookmarksLoading, setBookmarksLoading] = useState(false);
  const [bookmarksError, setBookmarksError] = useState('');
  const bookmarkWriteSeq = useRef(0);
  const persistedBookmarksRef = useRef<BookmarkSnapshot[]>([]);
  const bookmarksMountedRef = useRef(true);
  useEffect(() => {
    bookmarksMountedRef.current = true;
    return () => { bookmarksMountedRef.current = false; };
  }, []);
  const [bookmarksReload, setBookmarksReload] = useState(0);
  const [pictureState, setPictureState] = useState<PictureState | null>(null);
  const [mapViews, setMapViews] = useState<Record<string, MapViewState>>({});
  const [analysis, setAnalysis] = useState<NonNullable<BookmarkSnapshot['analysis']>>({});
  const [activeBookmarkId, setActiveBookmarkId] = useState<string | null>(null);
  const [bookmarkNotice, setBookmarkNotice] = useState('');
  const waitingBookmark = useRef<{ engine: InteractionEngine; snapshot: BookmarkSnapshot } | null>(null);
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
  const pageNames = useMemo(() => payload ? reportPageIds(payload.plan) : [], [payload?.plan]);
  const shownPages = useMemo(() => payload ? shownPageIds(payload.plan, pageNames) : [], [payload?.plan]);
  const selectedPage = pageNames.includes(activePage) ? activePage : shownPages[0] ?? '';
  const navigators = useMemo(() => navigationContracts(payload?.plan.metadata), [payload?.plan]);
  const useRemoteBookmarks = Boolean(
    remoteBookmarks && runtimeEndpoint && isVersionRuntimeEndpoint(runtimeEndpoint),
  );
  const storeBookmarks = !useRemoteBookmarks
    && !remoteBookmarks
    && !authToken && !fetchImpl && persistBookmarks !== false;
  const planInteractionIr = useMemo(
    () => payload ? interactionIRFromPlan(payload.plan) : null,
    [payload?.plan],
  );
  const savedSlicers = useMemo(() => payload ? slicerDefaults(payload.plan) : [], [payload?.plan]);
  const reportActions = useMemo(
    () => payload && renderer ? renderer.reportActionsFromPlan(payload.plan) : new Map<string, ReportAction>(),
    [payload?.plan, renderer],
  );
  const navigatorBookmarks = useMemo(() => payload && renderer ? renderer.navigatorBookmarksFromPlan(payload.plan) : null, [payload?.plan, renderer]);
  const toggles = useMemo(() => new Set([
    ...reportActions.values(),
    ...[...navigatorBookmarks?.values() ?? []].flatMap((bookmarks) => bookmarks.map(({ action }) => action)),
  ].flatMap((action) => (
    action.kind === 'bookmark' ? [...action.show, ...action.hide] : []
  ))), [reportActions, navigatorBookmarks]);
  const concealed = useMemo(() => {
    const names = new Set(payload?.plan.visuals.filter((visual) => visual.geometry?.visibility === 'hidden').map((visual) => visual.name));
    for (const { hide, show } of toggled?.steps ?? []) {
      show.forEach((name) => names.delete(name));
      hide.forEach((name) => names.add(name));
    }
    return names;
  }, [payload?.plan, toggled]);
  const drillthroughFields = useMemo(
    () => payload && renderer ? renderer.drillthroughFieldsByPage(payload.plan, reportActions) : new Map<string, Set<string>>(),
    [payload?.plan, reportActions, renderer],
  );
  const interactionEngine = useMemo(
    () => planInteractionIr ? new InteractionEngine(planInteractionIr, shownPages[0]) : null,
    [planInteractionIr, runtimeEndpoint, versionId, payload?.materialization_token, baseUrl, authToken, fetchImpl],
  );
  const projectVisual = useCallback((visual: VisualSpec): VisualSpec => {
    const page = visual.page || 'Overview';
    const sort = interactionEngine?.sortForVisual(visual.name, page);
    const sorted = sort ? { ...visual, query: { ...visual.query, sort_by: sort } } : visual;
    const drill = interactionEngine?.drillForVisual(visual.name, page);
    return drill ? visualAtHierarchyLevel(sorted, drill.hierarchy_levels, drill.current_level_index) : sorted;
  }, [interactionEngine]);
  const bookmarkScope = useMemo(
    () => ({ endpoint: runtimeEndpoint, plan: payload?.plan ?? { schema_version: '', visuals: [] }, versionId }),
    [payload?.plan, runtimeEndpoint, versionId],
  );
  const savedBookmarksRef = useRef(savedBookmarks);
  savedBookmarksRef.current = savedBookmarks;
  const removedActiveBookmark = useRef<string | null>(null);
  const loadRemoteBookmarkActions = useCallback(async () => {
    if (!runtimeEndpoint) {throw new Error('Runtime endpoint unavailable');}
    const [{ deriveBookmarkScopeKey, remoteBookmarkActions }, client] = await Promise.all([loadBookmarks(), loadRuntimeClient()]);
    return remoteBookmarkActions(client, { authToken, baseUrl, fetchImpl, runtimeEndpoint }, deriveBookmarkScopeKey(bookmarkScope), setSavedBookmarks, {
      getSaved: () => savedBookmarksRef.current,
      onCreateReverted: (tempId) => {
        setActiveBookmarkId((current) => (current === tempId ? null : current));
      },
      onIdResolved: (tempId, serverId) => {
        setActiveBookmarkId((current) => (current === tempId ? serverId : current));
      },
      onRemoveReverted: (bookmark) => {
        if (removedActiveBookmark.current === bookmark.id) {
          removedActiveBookmark.current = null;
          setActiveBookmarkId((current) => (current === null ? bookmark.id : current));
        }
      },
      onRemoved: (bookmarkId) => {
        setActiveBookmarkId((current) => {
          if (current === bookmarkId) {
            removedActiveBookmark.current = bookmarkId;
            return null;
          }
          return current;
        });
      },
    });
  }, [authToken, baseUrl, bookmarkScope, fetchImpl, runtimeEndpoint]);
  type RemoteBookmarkController = Awaited<ReturnType<typeof loadRemoteBookmarkActions>>;
  const remoteActionsCache = useRef<{
    actions?: RemoteBookmarkController;
    readonly loader: typeof loadRemoteBookmarkActions;
    readonly promise: Promise<RemoteBookmarkController>;
  } | null>(null);
  const remoteActions = useCallback(() => {
    const cached = remoteActionsCache.current;
    if (cached && cached.loader === loadRemoteBookmarkActions) {return cached.promise;}
    const entry: {
      actions?: RemoteBookmarkController;
      readonly loader: typeof loadRemoteBookmarkActions;
      readonly promise: Promise<RemoteBookmarkController>;
    } = {
      loader: loadRemoteBookmarkActions,
      promise: loadRemoteBookmarkActions().then((actions) => {
        entry.actions = actions;
        return actions;
      }),
    };
    remoteActionsCache.current = entry;
    return entry.promise;
  }, [loadRemoteBookmarkActions]);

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
    setBookmarksError('');
    setAuthoredBookmarks([]);
    setSavedBookmarks([]);
    setActiveBookmarkId(null);
    setBookmarkNotice('');
    setBookmarkDraftName('');
  }, [storeBookmarks, useRemoteBookmarks, interactionEngine]);

  useEffect(() => {
    const plan = payload?.plan;
    const stored = storeBookmarks && hasStoredBookmarks();
    if (!plan || !(stored || plan.bookmarks?.length)) {return;}
    let current = true;
    void loadBookmarks().then((codec) => {
      if (!current) {return;}
      const scopeKey = codec.deriveBookmarkScopeKey(bookmarkScope);
      setAuthoredBookmarks(codec.authoredBookmarksFromPlan(plan, scopeKey));
      if (stored) {
        bookmarkWriteSeq.current += 1;
        const loaded = codec.loadScopedBookmarksResult(scopeKey);
        if (loaded.status === 'error') {
          setBookmarksError(tr('No se pudieron cargar los marcadores guardados.', 'Saved bookmarks could not be loaded.'));
        } else {
          persistedBookmarksRef.current = loaded.bookmarks;
          setSavedBookmarks(loaded.bookmarks);
          setBookmarksError('');
        }
      }
    }).catch(() => {
      if (current) {setBookmarksError(tr('No se pudieron cargar los marcadores.', 'Bookmarks could not be loaded.'));}
    });
    return () => {current = false;};
  }, [bookmarkScope, bookmarksReload, interactionEngine, storeBookmarks]);

  useEffect(() => {
    if (!useRemoteBookmarks || !payload) {
      setBookmarksLoading(false);
      return;
    }
    const controller = new AbortController();
    setBookmarksLoading(true);
    setBookmarksError('');
    void remoteActions().then((actions) => actions.list(controller.signal))
      .then((bookmarks) => ({ bookmarks, failure: '' })).catch((error: unknown) => ({
        bookmarks: [],
        failure: error instanceof Error && error.message || tr('No se pudieron cargar los marcadores.', 'Bookmarks could not be loaded.'),
      }))
      .then(({ bookmarks, failure }) => {
        if (controller.signal.aborted) {return;}
        setSavedBookmarks(bookmarks);
        setBookmarksError(failure);
        setBookmarksLoading(false);
      });
    return () => controller.abort();
  }, [payload?.plan, bookmarksReload, remoteActions, useRemoteBookmarks]);

  const restartRuntime = useCallback(() => {
    pageSession.current?.controller.abort();
    pendingRefresh.current?.controller.abort();
    pendingRefresh.current = null;
    discardedInitialPayload.current = initialPayload;
    setPayload(null);
    setDataState('loading');
    setRuntimeReload((current) => current + 1);
  }, [initialPayload]);

  const retryLoad = useCallback(() => {
    if (retryPending.current || !runtimeEndpoint) {return;}
    retryPending.current = true;
    retried.current = true;
    setError('');
    setCanRetryLoad(false);
    restartRuntime();
  }, [restartRuntime, runtimeEndpoint]);

  const requestVisuals = useCallback(async (specs: VisualSpec[], signal: AbortSignal) => {
    if (!runtimeEndpoint || !interactionEngine || !payload) {throw new Error('Runtime unavailable');}
    const { refreshVisuals, slicedVisual } = await loadQueryClient();
    signal.throwIfAborted();
    const context = { interactionEngine, pageByVisual, payload, savedSlicers, parameters: currentParameters.current };
    const sliced = specs.map((spec) => slicedVisual(spec, context));
    const predicates = new Map(sliced.map((item) => [item.visual.name, item.predicates]));
    return refreshVisuals({
      authToken, fetchImpl, runtimeEndpoint, signal,
      materializationToken: payload.materialization_token,
      trustedApiBaseUrl: baseUrl,
      onWindow: (data, hasMore) => windows.set(data, hasMore),
      predicatesFor: (name) => predicates.get(name) ?? [],
      visuals: sliced.map(({ visual }) => visual),
    });
  }, [authToken, baseUrl, fetchImpl, interactionEngine, payload, runtimeEndpoint, pageByVisual, savedSlicers, windows]);

  const analyze = useMemo<RequestAnalysis | undefined>(() => runtimeEndpoint ? (request, signal) => requestAnalysis({
    authToken, baseUrl, fetchImpl, materializationToken: payload?.materialization_token, runtimeEndpoint,
  }, request, signal) : undefined, [authToken, baseUrl, fetchImpl, payload?.materialization_token, runtimeEndpoint]);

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
          setCanRetryLoad(false);
          setError(accessError());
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

  const loadTotals = useCallback<LoadTotals>((specs, signal) =>
    requestDetails(specs, signal).then((result) => completeTotals(result, windows)), [requestDetails, windows]);

  const refreshVisuals = useCallback(async (
    candidates: VisualSpec[],
  ) => {
    if (!payload || !runtimeEndpoint || !interactionEngine || candidates.length === 0) {return;}
    const previous = pendingRefresh.current;
    const targets = new Set(previous?.targets);
    for (const { name } of candidates) {
      (toggles.has(name) && concealedNames.current.has(name) ? deferredRefresh.current : targets).add(name);
    }
    if (!targets.size) {return;}
    const parameterizedCandidates = payload.plan.visuals
      .filter((visual) => targets.has(visual.name) && visual.query)
      .map(projectVisual);
    previous?.controller.abort();
    const controller = new AbortController();
    const run = { controller, targets };
    pendingRefresh.current = run;
    setDataState('refreshing');
    let updates: RefreshVisualsResult['updates'] = [];
    let failedStatuses = new Map<string, number>();
    let failureStatus: number | undefined;
    try {
      const result = await requestVisuals(parameterizedCandidates, controller.signal);
      if (controller.signal.aborted || run !== pendingRefresh.current) {return;}
      updates = result.updates;
      failedStatuses = new Map(result.failures.flatMap((failure) => failure.visuals.map((visual) => [visual, failure.status])));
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
        setCanRetryLoad(false);
        setError(accessError());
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
    for (const spec of parameterizedCandidates) {
      const { name } = spec;
      interactionResultTargets.current.add(name);
      if (changes.has(name)) {failedVisuals.current.delete(name);}
      else {
        const title = importedVisualTitle(spec, payload.plan.metadata?.origin) || name;
        const status = failureStatus ?? failedStatuses.get(name);
        failedVisuals.current.set(name, status ? `${title} (${status})` : title);
        if (spec.kind !== 'slicer') {changes.set(name, { reason: 'query_execution_unavailable', status: 'data_unavailable' });}
      }
    }
    setPayload((current) => current && current.plan === payload.plan && current.materialization_token === payload.materialization_token ? {
      ...current,
      results: {
        ...current.results,
        visuals: { ...current.results.visuals, ...Object.fromEntries(changes) },
        row_limited: rowLimitedAfterRefresh(current, changes, windows),
      },
    } : current);
    setFilterError([...failedVisuals.current.values()].join(', '));
    setDataState(failedVisuals.current.size ? 'error' : 'ready');
  }, [interactionEngine, payload, projectVisual, requestVisuals, restartRuntime, runtimeEndpoint, toggles]);

  const handleFilterChange = useCallback(async (sourceVisual: InterpretedVisual, optionId: string, value: FilterChoice) => {
    if (!payload || !interactionEngine) {return;}
    const targetRole = sourceVisual.roles.filter_target ?? sourceVisual.roles.value;
    if (!targetRole?.ref.startsWith('field:')) {return;}
    const fieldName = targetRole.ref.slice('field:'.length);
    const sourceSpec = payload.plan.visuals.find((visual) => visual.name === sourceVisual.name);
    const sourceDatasource = String(sourceSpec?.query?.from_datasource ?? '');
    if (!sourceDatasource) {return;}

    const field = physicalField(payload.plan, sourceSpec, fieldName);
    const rules = (payload.plan.interactions ?? []).filter((rule) => rule.source === sourceVisual.name && (rule.kind === 'filter' || rule.kind === 'highlight'));
    const isOff = sourceSpec !== undefined && hasInteractionsOff(payload.plan, sourceSpec);
    const explicitTargets = new Set(rules.filter((rule) => rule.kind === 'filter').map((rule) => rule.target));
    const sourcePage = sourceSpec?.page || 'Overview';
    const savedTargets = new Set(savedSlicers.find((entry) => entry.slicer === sourceVisual.name)?.targets);
    const candidates = payload.plan.visuals.filter((visual) => (
      visual.query
      && visual.name !== sourceVisual.name
      && (savedTargets.has(visual.name) || (
        (readsSource(visual, sourceDatasource) || (field && explicitTargets.has(visual.name)))
        && (rules.length === 0 && !isOff ? (visual.page || 'Overview') === sourcePage : explicitTargets.has(visual.name))
      ))
    ));
    const setRole = sourceVisual.roles.value;
    if (setRole?.ref.startsWith('parameter:') && value !== null && typeof value !== 'object') {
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
    const chosen = value !== null && typeof value === 'object' && 'in' in value ? value.in : undefined;
    if (optionId && value !== null && candidates.length > 0) {
      interactionEngine.applyFilter({
        filter_id: sourceVisual.name,
        is_interactive_slicer: true,
        name: sourceVisual.title,
        operator: chosen ? 'in' : typeof value === 'object' ? 'between' : 'equals',
        scope: 'page',
        ...(field ?? {
          ...(candidates.some((visual) => visual.blended_sources?.includes(sourceDatasource)) && { target_entity: sourceDatasource }),
          target_field: fieldName,
        }),
        target_visual_ids: candidates.map((visual) => visual.name),
        values: [chosen ?? value].flat(),
      });
    } else {
      interactionEngine.removeFilter(sourceVisual.name);
    }
    setActiveBookmarkId(null);
    setFilterValues((current) => ({ ...current, [sourceVisual.name]: optionId }));
    await refreshVisuals(candidates);
  }, [interactionEngine, payload, refreshVisuals, savedSlicers]);

  const handleParameterChange = useCallback(async (sourceVisual: InterpretedVisual, value: ParameterValue) => {
    const role = sourceVisual.roles.filter_target ?? sourceVisual.roles.value;
    if (!payload || !role?.ref.startsWith('parameter:')) {return;}
    const name = role.ref.slice('parameter:'.length);
    if (!(name in currentParameters.current)) {parameterDefaults.current[name] = role.data;}
    const updates = { [name]: value };
    currentParameters.current = { ...currentParameters.current, ...updates };
    setParameterValues(currentParameters.current);
    setActiveBookmarkId(null);
    setPayload((current) => applyParameterUpdatesToPayload(current, updates));
    const targets = parameterTargets(payload.plan, name);
    const page = pageByVisual.get(sourceVisual.name) ?? 'Overview';
    await refreshVisuals(payload.plan.visuals.filter((visual) => visual.query && visual.name !== sourceVisual.name
      && (targets.size ? targets.has(visual.name) : (visual.page || 'Overview') === page)));
  }, [pageByVisual, payload, refreshVisuals]);

  const applyMarkEffects = useCallback((source: VisualSpec, effects: readonly MarkEffect[]) => {
    if (!payload || !interactionEngine || !markRules) {return;}
    for (const effect of effects) {
      if (effect.kind === 'url') {
        window.open(effect.url, '_blank', 'noopener,noreferrer');
      } else if (effect.kind === 'page') {
        interactionEngine.goTo(effect.page);
        setActivePage(effect.page);
      }
    }
    const { defaults, targets, updates } = markRules.parameterEffects(payload, source, effects, currentParameters.current);
    if (Object.keys(updates).length === 0) {return;}
    Object.assign(parameterDefaults.current, defaults);
    currentParameters.current = { ...currentParameters.current, ...updates };
    setParameterValues(currentParameters.current);
    setActiveBookmarkId(null);
    setPayload((current) => applyParameterUpdatesToPayload(current, updates));
    void refreshVisuals(payload.plan.visuals.filter((visual) => visual.query && targets.has(visual.name)));
  }, [interactionEngine, payload, refreshVisuals]);

  useEffect(() => {
    if (payload?.plan.visuals.some(({ name }) => hasMarkRules(payload.plan, name))) {void loadMarkRules().catch(() => null);}
  }, [payload?.plan]);

  const selectMark = useCallback((visual: InterpretedVisual, source: VisualSpec, selection: MarkSelection) => {
    if (!payload || !hasMarkRules(payload.plan, visual.name)) {return;}
    const pick = ({ pickMark }: typeof MarkRules) => {
      const { effects, marks, selected } = pickMark(payload.plan, visual, selection, markSelections[visual.name]);
      setMarkSelections((current) => ({
        ...Object.fromEntries(Object.entries(current).filter(([name]) => name !== visual.name)), ...(selected && { [visual.name]: selected }),
      }));
      const page = source.page || 'Overview';
      setMarkHighlights((current) => ({
        ...Object.fromEntries(Object.entries(current).filter(([name]) => pageByVisual.get(name) !== page)), ...marks,
      }));
      applyMarkEffects(source, effects);
    };
    if (markRules) {pick(markRules);} else {void loadMarkRules().then(pick).catch(() => null);}
  }, [applyMarkEffects, markSelections, pageByVisual, payload]);

  const applyNavigator = useCallback((navigator: NavigationContract, id: string, { filter, mark, parameters, targets }: NavigatorEffect) => {
    currentParameters.current = { ...currentParameters.current, ...parameters };
    setParameterValues(currentParameters.current);
    setActiveBookmarkId(null);
    setNavigatorSelections((current) => ({ ...current, [navigator.navigation_id]: id }));
    if (mark) {setNavigatorMarkSelections((current) => ({ ...current, [navigator.source_visual_id]: mark }));}
    if (filter) {interactionEngine?.applyFilter(filter);}
    setPayload((current) => applyParameterUpdatesToPayload(current, parameters));
    void refreshVisuals(targets);
  }, [interactionEngine, refreshVisuals]);

  const handleDataSelect = useCallback(async (
    sourceVisual: InterpretedVisual,
    fieldRef: string,
    value: string | number,
    rowIndex?: number,
    extraFields?: readonly SelectedFieldValue[],
  ) => {
    if (!payload || !interactionEngine || !fieldRef.startsWith('field:')) {return;}
    const fieldName = fieldRef.slice('field:'.length);
    const sourceSpec = payload.plan.visuals.find((visual) => visual.name === sourceVisual.name);
    if (!sourceSpec) {return;}
    selectMark(sourceVisual, sourceSpec, { fieldRef, rowIndex, value });
    const sourcePage = sourceSpec.page || 'Overview';
    if (drillthroughFields.get(sourcePage)?.has(fieldName)) {
      setDrillthroughSelection((current) => (
        current?.pageId === sourcePage && current.field === fieldName && current.value === value
          ? null
          : { field: fieldName, pageId: sourcePage, target: physicalField(payload.plan, sourceSpec, fieldName), value }
      ));
    }
    const listener = navigators.find((navigator) => navigator.source_selection?.listen && sourceSpec.name === navigator.source_visual_id);
    if (listener) {
      const { navigatorEffect, selectionFromRow } = navigatorRules ?? await loadNavigator();
      const selection = selectionFromRow(listener, payload.results.visuals[sourceSpec.name] ?? {}, fieldRef, value, rowIndex);
      const effect = selection && navigatorEffect(listener, selection, payload.plan, payload.results);
      if (effect) {
        applyNavigator(listener, selection.id, effect);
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
    const field = physicalField(payload.plan, sourceSpec, fieldName);
    const candidates = payload.plan.visuals.filter((visual) => (
      visual.query
      && (field || readsSource(visual, sourceDatasource))
      && explicitTargets.has(visual.name)
    ));
    const otherFields = extraFields
      ? extraFields.filter(({ fieldRef: ref }) => ref.startsWith('field:')).map(({ fieldRef: ref, value: other }) => {
          const name = ref.slice('field:'.length);
          return { ...(physicalField(payload.plan, sourceSpec, name) ?? { target_field: name }), value: other };
        })
      : otherMarkFields(sourceVisual, sourceSpec.query, { fieldRef, rowIndex, value }).flatMap(({ alias, entity, name, value: other }) => {
          const physical = physicalField(payload.plan, sourceSpec, alias);
          if (physical) {return [{ ...physical, value: other }];}
          return entity && entity !== sourceDatasource ? [] : [{ target_field: name, value: other }];
        });
    interactionEngine.select(sourceVisual.name, field?.target_field ?? fieldName, value, field?.target_entity, otherFields);
    setActiveBookmarkId(null);
    setInteractionRevision((rev) => rev + 1);
    await refreshVisuals(candidates);
  }, [applyNavigator, drillthroughFields, interactionEngine, navigators, payload, refreshVisuals, selectMark]);

  useLayoutEffect(() => {
    setToggled((current) => current?.page === selectedPage ? current : null);
  }, [selectedPage]);

  useLayoutEffect(() => {
    setToggled(null);
    deferredRefresh.current.clear();
    setMarkSelections({});
    setMarkHighlights({});
    setActivePage('');
    setFilterValues(Object.fromEntries(savedSlicers.map((entry) => [entry.slicer, slicerShown(entry.field, entry.operator, entry.values)])));
    currentParameters.current = {};
    parameterDefaults.current = {};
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
    concealedNames.current = concealed;
    const due = payload?.plan.visuals.filter(({ name }) => !concealed.has(name) && deferredRefresh.current.delete(name));
    if (due?.length) {void refreshVisuals(due);}
  }, [concealed]);

  useLayoutEffect(() => {
    const page = pageRef.current;
    if (toggled && page && document.activeElement?.contains(page)) {
      void loadToggledFocus().then(({ focusToggled }) => focusToggled(page, toggled));
    }
  }, [toggled]);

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
      retryPending.current = false;
      setPayload(initialPayload);
      setError('');
      setCanRetryLoad(false);
      setDataState('ready');
      return dispose;
    }
    setPayload(null);
    if (!runtimeEndpoint) {
      retryPending.current = false;
      setError(tr('Falta la versión del informe.', 'The report version is missing.'));
      setCanRetryLoad(false);
      setDataState('error');
      return dispose;
    }

    setError('');
    setCanRetryLoad(false);
    setDataState('loading');
    const onLoadError = (error: unknown) => {
      if (controller.signal.aborted || (error instanceof RuntimeLoadError && error.code === 'aborted')) {return;}
      retryPending.current = false;
      if (error instanceof RuntimeLoadError && error.code === 'not_materialized') {
        setCanRetryLoad(false);
        setDataState('empty');
        return;
      }
      const code = error instanceof RuntimeLoadError ? error.code : undefined;
      setCanRetryLoad(code !== 'auth' && code !== 'not_found' && code !== 'config');
      setError(error instanceof Error && error.message || tr('El servicio de datos no está disponible. Inténtalo de nuevo más tarde.', 'The data service is unavailable. Try again later.'));
      setDataState('error');
    };
    if (!renderer) {
      void loadReportRenderer()
        .then((loaded) => {
          if (!controller.signal.aborted) {setRenderer(loaded);}
        })
        .catch(onLoadError);
    }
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
        retryPending.current = false;
        setPayload(data);
        setError('');
        setCanRetryLoad(false);
        setDataState('ready');
      })
      .catch(onLoadError);

    return dispose;
  }, [baseUrl, runtimeEndpoint, initialPayload, versionId, authToken, fetchImpl, runtimeReload]);

  const materializationToken = payload?.materialization_token;
  const knownPlan = payload?.plan;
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
      authToken, baseUrl, fetchImpl, endpoint: runtimeEndpoint,
      page: { id: pageId, materializationToken, knownPlan }, signal: controller.signal,
    }).then((data) => {
      if (controller.signal.aborted) {return;}
      setPayload((current) => {
        if (!current || controller.signal.aborted) {return current;}
        const visuals = { ...data.results.visuals, ...current.results.visuals };
        const forecastModels = data.results.forecast_models;
        const rowLimited = data.results.row_limited?.filter((name) => !(name in current.results.visuals)) ?? [];
        return {
          ...current,
          results: {
            ...current.results,
            visuals,
            ...(forecastModels && { forecast_models: { ...current.results.forecast_models, ...forecastModels } }),
            ...(rowLimited.length && { row_limited: [...current.results.row_limited ?? [], ...rowLimited] }),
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
        setCanRetryLoad(false);
        setError(error.message);
        setDataState('error');
        return;
      }
      setPageLoads((current) => new Map(current).set(pageId, error instanceof Error ? error.message : String(error)));
    }).finally(() => pendingPages.delete(pageId));
  }, [authToken, baseUrl, fetchImpl, knownPlan, materializationToken, restartRuntime, runtimeEndpoint]);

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
  const selectedNavigators = useMemo(() => navigators.filter((navigator) => navigator.page_id === selectedPage),
    [navigators, selectedPage]);
  const canvasPages = useMemo(() => new Set([selectedPage, ...selectedNavigators.flatMap((navigator) => {
    const sourcePage = pageByVisual.get(navigator.source_visual_id);
    return sourcePage ? [sourcePage] : [];
  })]), [pageByVisual, selectedNavigators, selectedPage]);
  const initialPage = payload?.page_id;
  const visualDataReady = !initialPage || [...canvasPages].every((page) => page === initialPage || pageLoads.get(page) === null);
  const canvasReady = Boolean(renderer) && visualDataReady;
  const tooltipReady = !initialPage || tooltipPage === initialPage || (tooltipPage !== undefined && pageLoads.get(tooltipPage) === null);
  const requiredPages = useMemo(() => tooltipPage ? [...canvasPages, tooltipPage] : [...canvasPages], [canvasPages, tooltipPage]);
  useEffect(() => {
    if (!initialPage) {return;}
    for (const page of requiredPages) {
      if (page && page !== initialPage && !pageLoads.has(page)) {loadPage(page);}
    }
  }, [initialPage, loadPage, pageLoads, requiredPages]);
  const { rendered, renderError } = useMemo(() => {
    if (!payload || !projectedPlan || !renderer) {return { rendered: [], renderError: '' };}
    try {
      const dataSelectionSources = new Set(
        (payload.plan.interactions ?? [])
          .filter((rule) => rule.kind === 'filter' || rule.kind === 'highlight' || isMarkRule(rule))
          .map((rule) => rule.source),
      );
      for (const visual of payload.plan.visuals) {
        const fields = drillthroughFields.get(visual.page || 'Overview');
        if (fields && Object.values(visual.data_roles ?? {}).some((ref) => ref.startsWith('field:') && fields.has(ref.slice('field:'.length)))) {
          dataSelectionSources.add(visual.name);
        }
      }
      for (const navigator of navigators) {
        if (navigator.source_selection?.listen) {dataSelectionSources.add(navigator.source_visual_id);}
      }
      return {
        renderError: '',
        rendered: renderer.renderPlan(
          projectedPlan,
          payload.results,
          (visual, optionId, value) => {
            void handleFilterChange(visual, optionId, value);
          },
          filterValues,
          (visual, fieldRef, value, rowIndex, extraFields) => {
            void handleDataSelect(visual, fieldRef, value, rowIndex, extraFields);
          },
          (visual) => dataSelectionSources.has(visual.name),
          (visual) => navigatorMarkSelections[visual.name] ?? markHighlights[visual.name] ?? selectionMark(visual, interactionState?.activeSelections),
          runtimeEndpoint && dataState !== 'refreshing' ? loadWindow : undefined,
          windows,
          runtimeEndpoint ? (visual, value) => { void handleParameterChange(visual, value); } : undefined,
          loadTotals,
        ),
      };
    } catch (error: unknown) {
      return { rendered: [], renderError: String(error instanceof Error ? error.message : error) };
    }
  }, [dataState, drillthroughFields, filterValues, interactionState, locale, handleDataSelect, handleFilterChange, handleParameterChange, loadTotals, loadWindow, markHighlights, navigatorMarkSelections, navigators, payload, projectedPlan, renderer, runtimeEndpoint, windows]);

  useLayoutEffect(() => {
    const pending = waitingBookmark.current;
    if (!pending) {return;}
    if (pending.engine !== interactionEngine || selectedPage !== pending.snapshot.targetPageId || error || renderError) {
      waitingBookmark.current = null;
    } else if (canvasReady && payload && dataState !== 'loading' && dataState !== 'empty') {
      waitingBookmark.current = null;
      handleApplyBookmark(pending.snapshot);
    }
  }, [canvasReady, dataState, error, interactionEngine, payload, renderError, selectedPage]);

  const mapViewContextValue = useMemo(() => ({
    onChange: (visualName: string, next: MapViewState) => {
      setActiveBookmarkId(null);
      setMapViews((current) => ({ ...current, [visualName]: next }));
    },
    views: mapViews,
  }), [mapViews]);
  const imageClient = useMemo(
    () => ({ authToken, baseUrl, endpoint: runtimeEndpoint, fetchImpl }),
    [authToken, baseUrl, fetchImpl, runtimeEndpoint],
  );

  useLayoutEffect(() => {
    if (!retried.current) {return;}
    if (dataState === 'loading') {
      loadingRef.current?.focus({ preventScroll: true });
      return;
    }
    retried.current = false;
    if (error || renderError) {
      (canRetryLoad && !renderError ? retryRef.current : errorRef.current)?.focus({ preventScroll: true });
    } else if (dataState === 'empty') {
      emptyRef.current?.focus({ preventScroll: true });
    } else if (payload) {
      (pageRef.current ?? emptyRef.current)?.focus({ preventScroll: true });
    }
  }, [canRetryLoad, dataState, error, payload, renderError]);

  if (dataState === 'empty') {
    return <main className="dv-runtime-empty" ref={emptyRef} tabIndex={-1}><p>{locale === 'en' ? 'This report has no content yet.' : 'Este informe todavía no tiene contenido.'}</p></main>;
  }
  if (error || renderError) {
    return (
      <main className="dv-runtime-error" ref={errorRef} role="alert" tabIndex={-1}>
        <p>{error || (locale === 'en' ? 'The report could not be displayed.' : 'No se pudo mostrar el informe.')}</p>
        {canRetryLoad && !renderError && (
          <button className="dv-report-action-btn" onClick={retryLoad} ref={retryRef} type="button">
            {locale === 'en' ? 'Retry' : 'Reintentar'}
          </button>
        )}
      </main>
    );
  }
  if (dataState === 'loading' || !payload) {
    return (
      <ViewerSkeleton
        containerRef={loadingRef}
        label={locale === 'en' ? 'Loading DataVIZ…' : 'Cargando DataVIZ…'}
        reportName={reportName}
        shell={shell}
      />
    );
  }

  if (!payload.plan.visuals || (payload.plan.visuals.length === 0 && pageNames.length < 2)) {
    return (
      <main className="dv-runtime-empty" ref={emptyRef} tabIndex={-1}>
        <p>{locale === 'en' ? 'No visuals.' : 'Sin visuales.'}</p>
      </main>
    );
  }

  const pages = new Map<string, PageVisual<React.ReactElement>[]>();
  const concealedPages: typeof pages = new Map();
  const embeddedAppData: React.ReactElement[] = [];
  const pageTitles = payload.plan.metadata?.page_titles;
  const pageTitle = (id: string) => {
    const title = pageTitles && typeof pageTitles === 'object' && Object.hasOwn(pageTitles, id)
      ? Reflect.get(pageTitles, id) : undefined;
    return pageLabel(typeof title === 'string' && title.trim() ? title : id);
  };
  const visualAccents = new Map(Object.entries(payload.plan.metadata?.visual_accents ?? {}));
  const importedBackgrounds = payload.plan.metadata?.pbi_backgrounds === true;
  const rawPageBackgrounds = importedBackgrounds && payload.plan.metadata?.page_backgrounds;
  const pageBackgroundFor = (id: string): string | undefined => {
    const candidate = rawPageBackgrounds && typeof rawPageBackgrounds === 'object' && Object.hasOwn(rawPageBackgrounds, id)
      ? Reflect.get(rawPageBackgrounds, id) : undefined;
    return isOpaqueHex(candidate) ? candidate : undefined;
  };
  const selectedPageBackground = pageBackgroundFor(selectedPage);
  const rawPictures = importedBackgrounds && payload.plan.metadata?.page_images;
  const selectedPicture = rawPictures && typeof rawPictures === 'object' && Object.hasOwn(rawPictures, selectedPage)
    ? pagePicture(Reflect.get(rawPictures, selectedPage)) : undefined;
  const backgroundFor = ({ kind, properties }: VisualSpec) => properties?.background_color
    ?? (['shape', 'image', 'text_box', 'slicer'].includes(kind) ? 'transparent' : undefined);
  const colorStyle = (spec: VisualSpec): Record<string, string> => {
    const { name } = spec;
    const accent = visualAccents.get(name);
    const background = backgroundFor(spec);
    const validBg = importedBackgrounds ? isVisualBackground(background) : isOpaqueHex(background);
    const backdrop = behind?.get(name)?.color ?? selectedPageBackground;
    const dark = validBg && isDarkSurface(background, backdrop);
    const accentColor = surfaceAccent(accent, dark);
    return {
      ...(accentColor && { '--dv-accent': accentColor }),
      ...(validBg && {
        '--dv-card-bg': background === 'transparent' || isAlphaHex(background) ? 'transparent' : background,
        background,
      }),
      ...(importedBackgrounds && validBg && { '--dv-surface': isOpaqueHex(background) ? background : backdrop ?? '#ffffff' }),
      ...(dark && DARK_SURFACE_TOKENS),
    };
  };
  payload.plan.visuals.forEach((spec, index) => {
    const isConcealed = concealed.has(spec.name);
    if (isConcealed && !toggles.has(spec.name)) {return;}
    const placed = isConcealed ? concealedPages : pages;
    const page = spec.page || 'Overview';
    const items = placed.get(page) ?? [];
    if (payload.plan.metadata?.origin === 'power_bi' && spec.kind === 'custom_visual'
      && !spec.custom_spec && spec.query && spec.title?.startsWith('PowerApps_')) {
      if (page === selectedPage && !isConcealed) {embeddedAppData.push(rendered[index]);}
      placed.set(page, items);
      return;
    }
    if (payload.plan.metadata?.origin === 'power_bi' && !spec.query && !spec.custom_spec && !reportActions.has(spec.name)) {
      if (spec.kind === 'text_box' && spec.title === 'textbox') {return;}
      const decoration = undrawnDecoration(spec);
      if (decoration) {
        if (decoration === 'unnamed') {return;}
        items.push({ element: rendered[index], spec: { ...spec, kind: 'text_box' } });
        placed.set(page, items);
        return;
      }
    }
    const title = importedVisualTitle(spec, payload.plan.metadata?.origin);
    items.push({ element: rendered[index], spec: title === spec.title ? spec : { ...spec, title } });
    placed.set(page, items);
  });
  const queriedVisuals = (page: string) => [pages, concealedPages]
    .flatMap((placed) => placed.get(page) ?? []).map(({ spec }) => spec).filter((spec) => spec.query);
  const activeFilterLabels = Object.values(interactionState?.activeFilters ?? {})
    .map((filter) => activeFilterLabel(filter.target_field, filter.operator, filter.values));
  for (const selection of Object.values(interactionState?.activeSelections ?? {})) {
    if (selection.selected_values.length) {activeFilterLabels.push(activeFilterLabel(selection.target_field, 'in', selection.selected_values));}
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
  const selectedVisuals = [...swapSheets(deduplicateCompactReplicas(selectedPageVisuals), payload.results)];
  const navigatorVisuals: PageVisual<React.ReactElement>[] = selectedNavigators.flatMap((navigator) => {
    const source = payload.plan.visuals.find((visual) => visual.name === navigator.source_visual_id);
    if (!source) {return [];}
    return [{
      element: (
        <Suspense fallback={<span aria-busy="true">{tr('Navegador de jerarquía', 'Hierarchy Navigator')}</span>}>
          <HierarchyNavigator
            contract={navigator}
            onSelect={(selection) => {
              const effect = navigatorRules?.navigatorEffect(navigator, selection, payload.plan, payload.results);
              if (effect) {applyNavigator(navigator, selection.id, effect);}
            }}
            results={payload.results.visuals[source.name] ?? {}}
            selectedId={navigatorSelections[navigator.navigation_id]}
            sourceRoles={source.data_roles ?? {}}
          />
        </Suspense>
      ),
      spec: {
        geometry: navigator.geometry,
        kind: 'hierarchy_navigator',
        name: `${navigator.page_id}::hierarchy-navigator::${navigator.navigation_id}`,
      },
    }];
  });
  const layoutVisuals: { spec: VisualSpec }[] = [...selectedVisuals, ...concealedPages.get(selectedPage) ?? [], ...navigatorVisuals];
  const drawnPicture = pictureState?.missing && selectedPicture?.sha256 === pictureState.sha256 ? undefined : selectedPicture;
  const pageSpec: VisualSpec = { geometry: { height: selectedPicture?.height ?? 0, width: selectedPicture?.width ?? 0, x: 0, y: 0 }, kind: 'page', name: '' };
  if (drawnPicture) {layoutVisuals.push({ spec: pageSpec });}
  const usesGeometryLayout = geometryBounds(layoutVisuals) !== null;
  const behind = usesGeometryLayout ? backdrops([...(drawnPicture ? [pictureSurface(drawnPicture, pictureState)] : []), ...selectedVisuals.map(({ spec }) => ({
    background: backgroundFor(spec) ?? '#ffffff',
    figure: spec.shape, id: spec.name, layer: layerOf(spec, layoutVisuals), picture: spec.kind === 'image', rect: visualRect(spec),
  })).sort((a, b) => a.layer - b.layer)], selectedPageBackground) : undefined;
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
  const navWindow = pageNavWindow(shownPages, selectedPage, navVisibleCount);

  const navigateToPage = (page: string) => {
    setBookmarkNotice('');
    interactionEngine?.goTo(page);
    setActivePage(page);
  };

  const show = (nextState: InteractionState | undefined) => {
    if (!nextState) {return;}
    setActivePage(nextState.currentPageId);
    setInteractionRevision((rev) => rev + 1);
  };

  const refreshPage = (page: string) => {
    if (runtimeEndpoint) {void refreshVisuals(queriedVisuals(page));}
  };

  const skippedBookmarkItems = (names: readonly string[]) => names.length
    ? `${tr('No se pudo aplicar parte del marcador', 'Some bookmark items could not be applied')} — ${[...new Set(names)].join(', ')}`
    : '';

  const refreshChanged = (before: InteractionState, after: InteractionState) => {
    const affected = changedTargets(payload.plan, before, after);
    setActiveBookmarkId(null);
    setInteractionRevision((rev) => rev + 1);
    void refreshVisuals(payload.plan.visuals.filter((spec) => spec.query && affected.has(spec.name)));
  };

  const resetPage = (page: string, scope: true | readonly string[], { filters, sorts }: Extract<ReportAction, { kind: 'bookmark' }>) => {
    if (!interactionEngine) {return;}
    const before = interactionEngine.goTo(page);
    interactionEngine.clearFilters(scope);
    filters?.forEach((filter) => interactionEngine.applyFilter(filter));
    sorts?.forEach((sort) => interactionEngine.applySort(sort));
    const after = interactionEngine.getState();
    setFilterValues((current) => ({
      ...Object.fromEntries(Object.entries(current).filter(([name]) => pageByVisual.get(name) !== page || (scope !== true && !scope.includes(name)))),
      ...Object.fromEntries(Object.values(after.activeFilters)
        .filter((filter) => filter.is_interactive_slicer && (scope === true || scope.includes(filter.filter_id)))
        .map((filter) => [filter.filter_id, slicerShown(filter.target_field, filter.operator, filter.values ?? [])])),
    }));
    if (scope === true) {setDrillthroughSelection(null);}
    refreshChanged(before, after);
  };

  const handleReportAction = (sourceVisualName: string, action: ReportAction, choice?: number) => {
    if (!interactionEngine) {return;}
    if (action.kind === 'bookmark') {
      const page = action.targetPageId ?? selectedPage;
      const visuals = payload.plan.visuals.filter((visual) => (visual.page || 'Overview') === page);
      const names = new Set(visuals.map((visual) => visual.name));
      const missing = action.missingPageId ? [missingPage(payload.plan, action.missingPageId)] : [];
      const steps = (page === selectedPage && toggled?.steps || []).filter(({ source }) => source !== sourceVisualName);
      const show = action.show.filter((name) => names.has(name));
      const hide = action.hide.filter((name) => names.has(name));
      const missingShow = !action.missingPageId && show.length !== action.show.length;
      if (missingShow) {missing.push(missingVisual());}
      if (missingShow && hide.length) {
        const visible = new Set(visuals.filter((visual) => visual.query && visual.geometry?.visibility !== 'hidden').map((visual) => visual.name));
        for (const step of steps) {
          step.show.forEach((name) => visible.add(name));
          step.hide.forEach((name) => visible.delete(name));
        }
        show.forEach((name) => visible.add(name));
        if (visible.size && [...visible].every((name) => hide.includes(name))) {
          for (const visual of visuals) {
            if (hide.includes(visual.name) && visualCaption(visual)) {missing.push(visualCaption(visual));}
          }
          hide.length = 0;
        }
      }
      if (action.reset) {resetPage(page, action.reset, action);}
      setBookmarkNotice(skippedBookmarkItems(missing));
      setToggled({ page, steps: [...steps, { show, hide, choice, source: sourceVisualName }] });
    }
    if (action.kind === 'back') {
      show(interactionEngine.goBack());
    } else if (action.kind === 'apply' || action.kind === 'withheld') {
      return;
    } else if (action.kind === 'clear') {
      const before = interactionEngine.getState();
      replacePageSlicers(selectedPage, {});
      refreshChanged(before, interactionEngine.clearSlicers());
    } else if (action.kind === 'drillthrough') {
      const selection = drillthroughSelection;
      if (!selection || selection.pageId !== selectedPage || !action.fields.includes(selection.field)) {return;}
      interactionEngine.goTo(action.targetPageId);
      show(interactionEngine.applyFilter({
        filter_id: `drillthrough:${action.targetPageId}`,
        operator: 'in',
        scope: 'page',
        ...(selection.target ?? { target_field: selection.field }),
        target_visual_ids: queriedVisuals(action.targetPageId).map((spec) => spec.name),
        values: [selection.value],
      }));
      refreshPage(action.targetPageId);
    } else if (action.targetPageId) {
      show(interactionEngine.goTo(action.targetPageId));
    }
  };

  const handleMarkMenu = (source: VisualSpec, action: MarkAction) => {
    setMarkSelections((current) => {
      const selected = current[source.name];
      return selected ? { ...current, [source.name]: { ...selected, ran: [...selected.ran, action.name] } } : current;
    });
    applyMarkEffects(source, [action.effect]);
  };

  const handleDetailNavigation = (targetPage: string) => {
    show(interactionEngine?.goTo(targetPage));
    refreshPage(targetPage);
  };

  const handleToggleTooltipPreview = (name: string) => {
    if (activeTooltip?.source_visual_id === name) {interactionEngine?.hideTooltip();}
    else {interactionEngine?.showTooltip(name);}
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
      || failedVisuals.current.has(spec.name)
      || (hasParameterUpdates && (pageByVisual.get(spec.name) === selectedPage || interactionResultTargets.current.has(spec.name)))
    ));
    interactionEngine?.clearFilters();
    setActiveBookmarkId(null);
    setBookmarkNotice('');
    replacePageSlicers(selectedPage, {});
    const clearedParameters = Object.fromEntries(payload.plan.visuals.flatMap((visual) => (
      Object.entries(visual.query?.parameters ?? {})
    )));
    const indicatorUpdates = Object.fromEntries(Object.keys(parameters).map((key) => [key, parameterDefaults.current[key] ?? clearedParameters[key] ?? null]));
    currentParameters.current = {};
    setParameterValues({});
    setNavigatorSelections({});
    setNavigatorMarkSelections({});
    setMarkSelections({});
    setMarkHighlights({});
    setDrillthroughSelection(null);
    setPayload((current) => applyParameterUpdatesToPayload(current, indicatorUpdates));
    setInteractionRevision((value) => value + 1);
    void refreshVisuals(candidates);
  };

  const handleDrill = (visualName: string, direction: 'down' | 'up') => {
    interactionEngine?.drill(visualName, direction === 'down' ? 1 : -1);
    setActiveBookmarkId(null);
    setInteractionRevision((rev) => rev + 1);
    const sourceVisual = payload.plan.visuals.find((visual) => visual.name === visualName);
    if (sourceVisual?.query) {void refreshVisuals([sourceVisual]);}
  };

  const navigatorChoices = (name: string): NavigatorChoice[] => {
    const bookmarks = navigatorBookmarks?.get(name) ?? [];
    return bookmarks.length ? bookmarks.map(({ action, label }, index) => ({
      active: toggled?.page === selectedPage && toggled.steps.some((step) => step.source === name && step.choice === index),
      key: String(index),
      label,
      onSelect: () => handleReportAction(name, action.targetPageId === selectedPage ? { ...action, targetPageId: null } : action, index),
    })) : authoredBookmarks.map((bookmark) => ({
      active: activeBookmarkId === bookmark.id, key: bookmark.id, label: bookmark.name, onSelect: () => handleApplyBookmark(bookmark),
    }));
  };

  const handleApplyBookmark = (snapshot: BookmarkSnapshot) => {
    if (!interactionEngine || !bookmarkCodec) {return;}
    const scopeKey = bookmarkCodec.deriveBookmarkScopeKey(bookmarkScope);
    if (snapshot.scopeKey && snapshot.scopeKey !== scopeKey) {return;}
    const pageId = pageNames.includes(snapshot.targetPageId) ? snapshot.targetPageId : selectedPage;
    waitingBookmark.current = null;
    if (initialPage && pageId !== initialPage && pageLoads.get(pageId) !== null && pageId === snapshot.targetPageId
      && Object.values(snapshot.activeFilters).some((filter) => filter.is_interactive_slicer && pageByVisual.get(filter.filter_id) === pageId)) {
      waitingBookmark.current = { engine: interactionEngine, snapshot };
      navigateToPage(pageId);
      return;
    }
    const { affected, defaults, parameters, slicers, restored, skipped } = bookmarkCodec.restoreBookmark(snapshot, {
      engine: interactionEngine, pageId, parameterDefaults: parameterDefaults.current, parameters: currentParameters.current, payload,
    });

    setActiveBookmarkId(snapshot.id);
    setBookmarkNotice([snapshot.valuesWithheld
      ? tr(
          'Los filtros de este marcador no se incluyen porque el informe tiene seguridad a nivel de fila.',
          'Filters from this bookmark are not included because the report has row-level security.',
        )
      : '', skippedBookmarkItems(skipped)].filter(Boolean).join(' '));
    setAnalysis(restored.analysis ?? {});
    setMapViews(restored.mapViews ?? {});
    setMarkSelections({});
    setMarkHighlights({});
    setDrillthroughSelection(null);
    setActivePage(pageId);
    if (pageId === snapshot.targetPageId) {replacePageSlicers(pageId, slicers);}
    parameterDefaults.current = defaults;
    currentParameters.current = parameters;
    setParameterValues(parameters);
    setNavigatorSelections(restored.navigatorSelections ?? {});
    setNavigatorMarkSelections(restored.navigatorMarkSelections ?? {});
    setInteractionRevision((rev) => rev + 1);
    setPayload((current) => applyParameterUpdatesToPayload(current, { ...defaults, ...parameters }));
    void refreshVisuals(payload.plan.visuals.filter((spec) => spec.query && (
      interactionResultTargets.current.has(spec.name) || pendingRefresh.current?.targets.has(spec.name) || affected.has(spec.name)
      || (spec.kind !== 'slicer' && (spec.page || 'Overview') === pageId)
    )));
  };

  const handleBookmarkListChange = (nextBookmarks: BookmarkSnapshot[]) => {
    setSavedBookmarks(nextBookmarks);
    if (bookmarkCodec && storeBookmarks && !bookmarksError) {
      const scopeKey = bookmarkCodec.deriveBookmarkScopeKey(bookmarkScope);
      const mySeq = ++bookmarkWriteSeq.current;
      bookmarkCodec.saveScopedBookmarksLocked(scopeKey, nextBookmarks, {
        isStale: () => bookmarkWriteSeq.current !== mySeq,
        onComplete: (result) => {
          if (!bookmarksMountedRef.current || bookmarkWriteSeq.current !== mySeq) {return;}
          if (result.ok) {
            persistedBookmarksRef.current = result.bookmarks;
            setSavedBookmarks(result.bookmarks);
            setBookmarksError('');
          } else {
            setBookmarksError(tr(
              `No se pudieron guardar los marcadores localmente. ${result.message}`,
              `Bookmarks could not be saved locally. ${result.message}`,
            ));
          }
        },
        previousBookmarks: () => persistedBookmarksRef.current,
      });
    }
  };

  const handleCreateRemoteBookmark = (draft: BookmarkSnapshot) => {
    const ready = remoteActionsCache.current?.loader === loadRemoteBookmarkActions ? remoteActionsCache.current.actions : undefined;
    return ready ? ready.create(draft) : remoteActions().then((actions) => actions.create(draft));
  };

  const handleDeleteRemoteBookmark = (bookmarkId: string) => {
    const ready = remoteActionsCache.current?.loader === loadRemoteBookmarkActions ? remoteActionsCache.current.actions : undefined;
    return ready ? ready.remove(bookmarkId) : remoteActions().then((actions) => actions.remove(bookmarkId));
  };

  const handleShareRemoteBookmark = (bookmarkId: string, visibility: BookmarkVisibility, sharedWith: readonly string[]) => {
    const ready = remoteActionsCache.current?.loader === loadRemoteBookmarkActions ? remoteActionsCache.current.actions : undefined;
    return ready ? ready.share(bookmarkId, visibility, sharedWith) : remoteActions().then((actions) => actions.share(bookmarkId, visibility, sharedWith));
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

  const toolbar = (
    <div className="dv-report-toolbar" role="toolbar" aria-label={tr('Acciones del reporte', 'Report actions')}>
      {showClearFilters && (
        <button
          aria-label={tr('Limpiar filtros', 'Clear filters')}
          className="dv-clear-filters"
          disabled={!hasActiveFilters}
          onClick={clearFilters}
          title={hasActiveFilters ? undefined : tr('Sin filtros activos en esta página', 'No active filters on this page')}
          type="button"
        >
          <ActionIcon name="clear" /><span>{tr('Limpiar filtros', 'Clear filters')}</span>
        </button>
      )}
      {canNavigateBack && (
        <button
          aria-label={`${tr('Volver a la página anterior', 'Back to previous page')} (${pageTitle(previousPageName)})`}
          className="dv-report-action-btn"
          onClick={() => show(interactionEngine?.goBack())}
          type="button"
        >
          <ActionIcon name="back" /><span>{tr('Volver a', 'Back to')} {pageTitle(previousPageName)}</span>
        </button>
      )}
      <button
        aria-expanded={bookmarksOpen}
        aria-haspopup="dialog"
        aria-label={bookmarkLabel}
        className="dv-report-action-btn"
        onClick={(event) => {event.currentTarget.focus(); setBookmarksOpen((open) => !open);}}
        type="button"
      >
        <ActionIcon name="bookmark" /><span>{locale === 'en' ? 'Bookmarks' : 'Marcadores'} ({savedBookmarks.length + authoredBookmarks.length})</span>
      </button>
      <button
        aria-label={locale === 'en' ? 'Print or save as PDF' : 'Imprimir o guardar como PDF del navegador'}
        className="dv-report-action-btn"
        disabled={!canvasReady}
        onClick={() => window.print()}
        type="button"
      >
        <ActionIcon name="print" /><span>{locale === 'en' ? 'Print view (PDF)' : 'Imprimir vista (PDF)'}</span>
      </button>
    </div>
  );
  const pageNav = shownPages.some((page) => page !== selectedPage) && (
      <nav
        aria-label={tr('Páginas del reporte', 'Report pages')}
        className="dv-page-nav"
        ref={navRef}
      >
        {navWindow.hasOverflow && (
          <button
            aria-label={tr('Ir a la página anterior', 'Go to the previous page')}
            disabled={!navWindow.canPrev}
            title={navWindow.canPrev ? undefined : tr('Ya estás en la primera página', 'First page')}
            onClick={() => {
              const target = shownPages[shownPages.indexOf(selectedPage) - 1];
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
            title={pageTitle(page)}
            onClick={() => navigateToPage(page)}
            type="button"
          >
            {pageTitle(page)}
          </button>
        ))}
        {navWindow.hasOverflow && (
          <>
            <button
              aria-label={tr('Ir a la página siguiente', 'Go to the next page')}
              disabled={!navWindow.canNext}
              title={navWindow.canNext ? undefined : tr('Ya estás en la última página', 'Last page')}
              onClick={() => {
                const target = shownPages[shownPages.indexOf(selectedPage) + 1];
                if (target) {navigateToPage(target);}
              }}
              type="button"
            >
              &rsaquo;
            </button>
            {shownPages.includes(selectedPage) && <span className="dv-page-nav-status">
              {tr('Página', 'Page')} {navWindow.position} {tr('de', 'of')} {navWindow.total}
            </span>}
          </>
        )}
      </nav>
    );
  const source = payload.plan.metadata?.source;
  const origin = payload.plan.metadata?.origin ?? (source && typeof source === 'object' && Reflect.get(source, 'origin'));
  const powerBi = origin === 'power_bi' || importedBackgrounds;
  const placement = new Map<VisualSpec, React.CSSProperties>();
  if (powerBi) {
    for (const { spec } of [...selectedVisuals, ...navigatorVisuals]) {placement.set(spec, geometryStyle(spec, layoutVisuals));}
    const styles = [...placement.values()];
    styles.sort((a, b) => Number(a.order ?? 0) - Number(b.order ?? 0)).forEach((style, index) => {style.order = index;});
    if (usesGeometryLayout) {
      [...placement.values()].sort((a, b) => Number(a.zIndex) - Number(b.zIndex)).forEach((style, index) => {style.zIndex = index + 1;});
    }
    selectedVisuals.sort(readingOrder);
  }
  const page = (
    <section aria-busy={canvasState === 'loading'} aria-label={pageTitle(selectedPage)} className="dv-page" data-page={selectedPage} ref={pageRef} tabIndex={-1}>
      {!shell && <h1>{pageTitle(selectedPage)}</h1>}
      {!canvasReady && (
        <div className="dv-canvas-viewport">
          <div
            aria-busy="true"
            className={`dv-canvas ${usesGeometryLayout ? 'dv-canvas--geometry' : 'dv-canvas--grid'}`}
            data-pbi-backgrounds={importedBackgrounds || undefined}
            data-skeleton="page-visuals"
            style={{ ...canvasSize(layoutVisuals), ...(selectedPageBackground && { background: selectedPageBackground }) }}
          >
            {selectedVisuals.map(({ spec }) => (
              <div
                className={`dv-skeleton-visual dv-visual--${layoutRole(spec)}`}
                data-visual={spec.name}
                data-visual-kind={spec.kind}
                key={`skel:${spec.name}`}
                style={{ ...placement.get(spec) ?? geometryStyle(spec, layoutVisuals) }}
              >
                <VisualKindSkeleton
                  kind={spec.kind}
                  showTitle={spec.properties?.show_title !== false}
                  title={displayTitle(spec.title ?? '', spec.name)}
                />
              </div>
            ))}
          </div>
        </div>
      )}
      {canvasReady && renderer && (() => {
        const { AnalysisVisual, hasUnavailableVisualData, isBookmarkNavigator, PagePictureLayer, ReportActionButton, reportActionLabel } = renderer;
        return (<MapViewStateContext.Provider value={mapViewContextValue}>
        <ImageClientContext.Provider value={imageClient}>
        <div className="dv-canvas-viewport">
        <div
          className={`dv-canvas ${usesGeometryLayout ? 'dv-canvas--geometry' : 'dv-canvas--grid'}`}
          data-pbi-backgrounds={importedBackgrounds || undefined}
          style={{ ...canvasSize(layoutVisuals), ...(selectedPageBackground && { background: selectedPageBackground }) }}
        >
          {selectedPicture && usesGeometryLayout && <Suspense fallback={null}>
            <PagePictureLayer key={selectedPage} onChange={setPictureState} picture={selectedPicture} style={pagePictureStyle(pageSpec, layoutVisuals)} />
          </Suspense>}
          {selectedVisuals.map(({ spec, element }) => {
            const skipped = powerBi && (spec.tab_order ?? 0) < 0;
            const reportAction = reportActions.get(spec.name);
            const detailTarget = reportAction ? undefined : detailTargetsByVisual.get(spec.name);
            const ttSpec = tooltipSpecsByVisual.get(spec.name);
            const visualTitle = displayTitle(spec.title ?? '', spec.name);
            const isTooltipOpen = activeTooltip?.source_visual_id === spec.name;
            const markMenu = markSelections[spec.name]?.actions.filter((action) => !action.runsOnSelect) ?? [];
            const decorative = skipped && !reportAction && !detailTarget && !ttSpec && !markMenu.length && !spec.image?.href && !spec.image?.alt && !spec.shape?.text
              && (spec.kind === 'shape' || spec.kind === 'image') && (!visualTitle || ['shape', 'basicShape', 'image'].includes(visualTitle));
            const rawBg = backgroundFor(spec);
            const text = importedText(spec.properties, rawBg ?? '#ffffff', behind?.get(spec.name), spec.look);
            if (!importedBackgrounds && isOpaqueHex(rawBg)) {delete text['--pbi-phone'];}
            const visualBg = importedBackgrounds && isVisualBackground(rawBg)
              ? rawBg === 'transparent' ? 'transparent' : isAlphaHex(rawBg) ? 'tinted' : 'solid'
              : undefined;
            return (
              <article
                aria-hidden={decorative || undefined}
                aria-label={powerBi ? spec.image?.alt || spec.shape?.text || visualTitle || undefined : undefined}
                className={`dv-visual dv-visual--${layoutRole(spec)}`}
                data-captioned={powerBi && usesGeometryLayout && spec.kind === 'slicer' && selectedVisuals.some((item) => coversSlicerTop(spec, item.spec)) || undefined}
                data-skip-tab={skipped || undefined}
                data-pbi-text={Object.keys(text).join(' ') || undefined}
                data-show-title={spec.properties?.show_title}
                data-visual={spec.name}
                data-visual-bg={visualBg}
                data-visual-kind={spec.kind}
                key={skipped ? `skip:${element.key}` : element.key}
                ref={powerBi ? visualFocus : undefined}
                style={{ ...placement.get(spec) ?? geometryStyle(spec, layoutVisuals), ...colorStyle(spec), ...text }}
              >
                {(detailTarget || ttSpec || markMenu.length > 0) && (
                  <div className="dv-visual-context-actions">
                    {markMenu.map((action) => (action.effect.kind === 'url' ? (
                      <a className="dv-visual-context-btn" href={action.effect.url} key={action.name} rel="noopener noreferrer" target="_blank">
                        {action.label}
                      </a>
                    ) : (
                      <button className="dv-visual-context-btn" key={action.name} onClick={() => handleMarkMenu(spec, action)} type="button">
                        {action.label}
                      </button>
                    )))}
                    {detailTarget && (
                      <button
                        aria-label={`${tr('Ir a detalle', 'Go to detail')} ${pageTitle(detailTarget)} ${tr('desde', 'from')} ${visualTitle}`}
                        className="dv-visual-context-btn"
                        onClick={() => handleDetailNavigation(detailTarget)}
                        type="button"
                      >
                        {tr('Ir a detalle', 'Go to detail')}: {pageTitle(detailTarget)}
                      </button>
                    )}
                    {ttSpec && (
                      <button
                        aria-expanded={isTooltipOpen}
                        aria-haspopup="dialog"
                        aria-label={`${tr('Vista previa de detalle para', 'Detail preview for')} ${visualTitle}`}
                        className="dv-visual-context-btn"
                        onClick={(event) => {event.currentTarget.focus(); handleToggleTooltipPreview(spec.name);}}
                        type="button"
                      >
                        {ttSpec.target_page_id ? `${tr('Vista previa', 'Preview')}: ${pageTitle(ttSpec.target_page_id)}` : tr('Detalle emergente', 'Detail tooltip')}
                      </button>
                    )}
                  </div>
                )}
                {reportAction ? (
                  <ReportActionButton
                    action={reportAction}
                    disabledReason={reportAction.kind === 'withheld' ? tr('No disponible en este informe', 'Not available in this report') : reportAction.kind === 'apply' ? tr('Las segmentaciones ya se aplican al elegir un valor', 'Slicers already apply when you choose a value') : reportAction.kind === 'page' && !reportAction.targetPageId ? tr('La página de destino está vacía', 'The destination page is empty') : reportAction.kind === 'drillthrough' && !(
                      drillthroughSelection?.pageId === selectedPage
                      && reportAction.fields.includes(drillthroughSelection.field)
                    ) ? `${tr('Selecciona un valor de', 'Select a value of')} ${reportAction.fields.join(tr(' o ', ' or '))} ${tr('para habilitar', 'to enable')}` : undefined}
                    label={reportActionLabel(spec)}
                    onActivate={() => handleReportAction(spec.name, reportAction)}
                  >
                    {spec.kind === 'image' && !spec.image?.href ? element : undefined}
                  </ReportActionButton>
                ) : ['decomposition_tree', 'key_influencers', 'qna'].includes(spec.kind)
                  && !hasUnavailableVisualData(payload.results, spec.name) ? (
                  <React.Suspense fallback={<p role="status">{tr('Cargando análisis…', 'Loading analysis…')}</p>}>
                    <AnalysisVisual spec={spec} plan={payload.plan} data={payload.results.visuals[spec.name]}
                      queryContext={interactionEngine ? { interactionEngine, pageByVisual, payload, savedSlicers, parameters: currentParameters.current } : undefined}
                      state={analysis[spec.name]} analyze={dataState === 'ready' ? analyze : undefined}
                      onChange={(state) => {
                        setActiveBookmarkId(null);
                        setAnalysis((current) => ({ ...current, [spec.name]: state }));
                      }} />
                  </React.Suspense>
                ) : spec.title === 'Page navigator' && !spec.query || isBookmarkNavigator(spec) ? (
                  <Suspense fallback={null}>
                    <ReportNavigator bookmarks={isBookmarkNavigator(spec)} choices={isBookmarkNavigator(spec) ? navigatorChoices(spec.name) : shownPages.map((page) => ({
                      active: page === selectedPage, key: page, label: pageTitle(page), onSelect: () => navigateToPage(page),
                    }))} geometry={spec.geometry} />
                  </Suspense>
                ) : element}
              </article>
            );
          })}
          {navigatorVisuals.map(({ spec, element }) => (
            <article
              className="dv-visual dv-visual--hierarchy-navigator"
              data-visual-kind={spec.kind}
              key={spec.name}
              style={placement.get(spec) ?? geometryStyle(spec, layoutVisuals)}
            >
              {element}
            </article>
          ))}
        </div>
      </div></ImageClientContext.Provider></MapViewStateContext.Provider>);
      })()}
      {canvasReady && embeddedAppData.map((element) => (
        <details className="dv-embedded-data" key={element.key}>
          <summary>{tr('Ver datos de Power Apps', 'Show Power Apps data')}</summary>
          <div>{element}</div>
        </details>
      ))}
    </section>
  );
  const natural = geometryBounds(layoutVisuals) ?? { height: 720, width: 1280 };

  return (
    <main className={shell ? 'dv-runtime dv-runtime--shell' : 'dv-runtime'} data-state={canvasState} ref={keepFocusInside}>
      <button className="dv-skip" onClick={() => pageRef.current?.focus()} type="button">
        {locale === 'en' ? 'Skip to report' : 'Saltar al informe'}
      </button>
      <p aria-atomic="false" aria-busy={canvasState === 'loading' || canvasState === 'refreshing'} className="dv-report-status" role="status">
        <strong>{reportContext}</strong> | <span>{dataStateLabel(canvasState)}</span> | <span>{pageTitle(selectedPage)}</span> | <span>{tr('Filtros', 'Filters')} {activeFilterCount}</span>
        {activeFilterLabels.map((label) => <span key={label}>{label}</span>)}
      </p>
      {shell && (
        <header className="dv-report-bar">
          <div className="dv-report-heading">
            <h1 title={pageTitle(selectedPage)}>{pageTitle(selectedPage)}</h1>
            <span title={reportContext}>{reportContext.replace(/\.(?:twbx?|pbi[xpt])$/i, '')}</span>
          </div>
          {toolbar}
        </header>
      )}
      {filterError && (
        <div className="dv-filter-error" role="alert">
          {tr('Filtro no aplicado:', 'Filter not applied:')} {filterError}{' '}
          <button
            disabled={dataState === 'refreshing'}
            onClick={() => {
              const retry = payload.plan.visuals.filter((visual) => visual.query && failedVisuals.current.has(visual.name));
              if (retry.length) {void refreshVisuals(retry);}
            }}
            type="button"
          >{tr('Reintentar', 'Retry')}</button>
        </div>
      )}
      {[...new Set(requiredPages)].map((page) => {
        const failure = pageLoads.get(page);
        return failure && (
          <div className="dv-filter-error" key={page} role="alert">
            {pageTitle(page)}: {failure} <button onClick={() => loadPage(page)} type="button">{tr('Reintentar', 'Retry')}</button>
          </div>
        );
      })}
      {bookmarkNotice && (
        <div className="dv-report-notice" role="status">
          <span>{bookmarkNotice}</span>
          <button
            aria-label={tr('Cerrar aviso', 'Dismiss notice')}
            onClick={() => setBookmarkNotice('')}
            type="button"
          >{tr('Cerrar', 'Dismiss')}</button>
        </div>
      )}
      {!shell && toolbar}
      {bookmarksOpen && interactionState && (
        <div
          aria-label={bookmarkLabel}
          className="dv-report-bookmarks-panel"
          ref={bookmarksPanel}
          role="dialog"
          tabIndex={-1}
          onKeyDown={(e) => {
            if (e.key === 'Escape' && !e.defaultPrevented && !e.nativeEvent.isComposing) {
              e.stopPropagation();
              setBookmarksOpen(false);
            }
          }}
        >
          <BookmarkPanelBoundary key={bookmarkRetryKey} onRetry={() => setBookmarkRetryKey((k) => k + 1)}>
            <Suspense
              fallback={
                <p role="status" aria-busy="true">
                  {tr('Cargando marcadores…', 'Loading bookmarks…')}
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
                  parameterStates: parameterValues,
                  slicerValues: filterValues,
                }}
                draftName={bookmarkDraftName}
                error={bookmarksError}
                initialBookmarks={savedBookmarks}
                loading={bookmarksLoading}
                onApplyBookmark={handleApplyBookmark}
                onBookmarkListChange={handleBookmarkListChange}
                onCaptured={setActiveBookmarkId}
                onCreateBookmark={useRemoteBookmarks ? handleCreateRemoteBookmark : undefined}
                onDeleteBookmark={useRemoteBookmarks ? handleDeleteRemoteBookmark : undefined}
                onDraftNameChange={setBookmarkDraftName}
                onRetryLoad={() => setBookmarksReload((n) => n + 1)}
                onShareBookmark={useRemoteBookmarks ? handleShareRemoteBookmark : undefined}
                pageTitle={(id) => pageNames.includes(id) ? pageTitle(id) : missingPage(payload.plan, id)}
                remoteMode={useRemoteBookmarks}
                scope={bookmarkScope}
              />
            </Suspense>
          </BookmarkPanelBoundary>
        </div>
      )}
      {!shell && pageNav}
      {canvasReady && selectedDrills.length > 0 && (
        <div aria-label={tr('Navegación de jerarquía', 'Hierarchy navigation')} className="dv-drill-bar" role="group">
          {selectedDrills.map(({ visual, levels }) => {
            const levelIndex = Math.min(interactionState?.activeDrills[visual.spec.name]?.current_level_index ?? 0, levels.length - 1);
            const drillTitle = displayTitle(visual.spec.title || visual.spec.name, visual.spec.name);
            const canDown = levelIndex < levels.length - 1;
            const canUp = levelIndex > 0;
            const up = tr('Subir nivel', 'Drill up');
            const down = tr('Bajar nivel', 'Drill down');
            return (
              <div
                className="dv-drill-control"
                key={visual.spec.name}
              >
                <span className="dv-drill-title">{drillTitle}</span>
                <button
                  aria-label={`${up} ${drillTitle}`}
                  className="dv-report-action-btn"
                  disabled={!canUp}
                  onClick={() => handleDrill(visual.spec.name, 'up')}
                  title={canUp ? undefined : tr('Ya estás en el nivel superior', 'Top level')}
                  type="button"
                >
                  {up}
                </button>
                <span aria-live="polite" className="dv-drill-level">
                  {tr('Nivel actual:', 'Current level:')} {levels[levelIndex]}
                </span>
                <button
                  aria-label={`${down} ${drillTitle}`}
                  className="dv-report-action-btn"
                  disabled={!canDown}
                  onClick={() => handleDrill(visual.spec.name, 'down')}
                  title={canDown ? undefined : tr('Ya estás en el nivel más profundo', 'Lowest level')}
                  type="button"
                >
                  {down}
                </button>
              </div>
            );
          })}
        </div>
      )}
      {shell ? (
        <ZoomableViewport footer={pageNav} height={natural.height} locale={locale} width={natural.width}>{page}</ZoomableViewport>
      ) : page}
      {activeTooltip && (
        <Suspense fallback={null}>
        <PageTooltipOverlay
          key={activeTooltip.source_visual_id}
          onClose={() => {
            interactionEngine?.hideTooltip();
            setInteractionRevision((rev) => rev + 1);
          }}
          fields={activeTooltip.fields}
          sourceSpec={payload.plan.visuals.find((visual) => visual.name === activeTooltip.source_visual_id)}
          state={{
            tooltipId: activeTooltip.tooltip_id,
            isVisible: true,
            position: { x: 100, y: 120 },
            sourceVisualId: activeTooltip.source_visual_id,
            targetPageId: pageTitle(activeTooltip.target_page_id ?? selectedPage),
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
