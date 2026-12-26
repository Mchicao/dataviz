import React, { Suspense, lazy, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';

import { swapSheets } from './sheetSwap';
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
  bookmarkPersistenceEnabled,
  deriveBookmarkScopeKey,
  hasScopedBookmarks,
} from './report';
import './report/report.css';
import type { NavigatorChoice } from './report/BookmarkNavigator';
import type { ToggledVisuals } from './report/toggledFocus';
import { usePanelFocus } from './usePanelFocus';
import { isVersionRuntimeEndpoint, runtimeEndpointFor } from './runtime/endpoints';
import { fetchRuntime, loadQueryClient, loadRuntimeClient, requestAnalysis, RuntimeLoadError } from './runtime/deferred';
import type { RuntimeFetch, RuntimePayload } from './runtime/client';
import { queryBody } from './runtime/queryBody';
import { applySlicers, querySources, slicerDefaults } from './interactions/slicerDefaults';
import { hasMarkRules, highlightedMarks, isMarkRule, isSameMark, markActions } from './interactions/markActions';
import type { MarkAction, MarkEffect, MarkSelection } from './interactions/markActions';
import type { RefreshVisualsResult } from './runtime/query';
import type { FilterChoice, LoadWindow } from './visuals/base/types';
import { ImageClientContext } from './visuals/base/imageClient';
import type {
  InterpretedVisual,
  ParameterValue,
  QueryResults,
  RenderPlan,
  Scalar,
  VisualSpec,
} from './runtime/types';
import { hasUnavailableVisualData, renderPlan } from './visuals/base/registry';
import { displayTitle, importedVisualTitle, undrawnDecoration } from './visuals/base/title';
import { AnalysisVisual } from './visuals/base/deferredVisuals';
import { datePartText, shownRows } from './visuals/base/data';
import { slicerSavedId, slicerValuesId } from './visuals/base/slicerIds';
import { pageLabel, tr, uiLang } from './uiText';
import { ZoomableViewport } from './runtime/ZoomableViewport';
import {
  ReportActionButton,
  drillthroughFieldsByPage,
  isBookmarkNavigator,
  navigatorBookmarksFromPlan,
  reportActionsFromPlan,
} from './report/ReportActionButton';
import type { DrillthroughSelection, ReportAction } from './report/ReportActionButton';
import type { RequestAnalysis } from './visuals/advanced/analysisClient';
import type { HierarchyNavigatorSelection } from './visuals/advanced/HierarchyNavigatorVisual';
import { MapViewStateContext } from './visuals/advanced/mapViewState';
import type { BookmarkSnapshot, BookmarkVisibility, MapViewState, ParameterStateMap } from './visuals/advanced/types';

export type { RuntimePayload };
export { queryEndpointForRuntime, resultsFromDataset } from './runtime/queryBody';

const loadToggledFocus = () => import('./report/toggledFocus');
const loadRemoteBookmarks = () => import('./report/remoteBookmarks');
const loadBookmarks = () => import('./report/bookmarks');
const loadBookmarkManager = () => lazy(async () => {
  const [manager] = await Promise.all([import('./visuals/advanced/BookmarkManager'), loadBookmarks()]);
  return manager;
});
const HierarchyNavigatorVisual = lazy(() => import('./visuals/advanced/HierarchyNavigatorVisual').then((module) => ({ default: module.HierarchyNavigatorVisual })));
const BookmarkNavigator = lazy(() => import('./report/BookmarkNavigator'));
const PageNavigator = lazy(() => import('./report/PageNavigator'));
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

function interactionPages(metadata: Record<string, unknown> | undefined): Record<string, unknown>[] {
  const pages = (metadata?.interaction_ir as { pages?: unknown } | null | undefined)?.pages;
  return Array.isArray(pages) ? pages.filter((page) => page && typeof page === 'object') : [];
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

function readsSource(visual: VisualSpec, source: string): boolean {
  return querySources(visual).includes(source) || Boolean(visual.blended_sources?.includes(source));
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

function shownParameter(payload: RuntimePayload, name: string): unknown {
  const ref = `parameter:${name}`;
  const slicer = payload.plan.visuals.find((visual) => visual.kind === 'slicer'
    && (visual.data_roles?.value === ref || visual.data_roles?.filter_target === ref));
  return slicer && payload.results.visuals[slicer.name]?.[ref];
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

function parameterTargets(plan: RenderPlan, parameter: string): Set<string> {
  const targets = new Set((plan.interactions ?? [])
    .filter((rule) => rule.data_role === `parameter:${parameter}` && !isMarkRule(rule)).map((rule) => rule.target));
  for (const { name, query } of plan.visuals) {
    const defaults = query?.parameters;
    if (defaults && typeof defaults === 'object' && parameter in defaults) {targets.add(name);}
  }
  return targets;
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

const FILTER_SIGNS: Readonly<Record<string, string>> = {
  greater_than: ' >', greater_than_or_equals: ' ≥', less_than: ' <', less_than_or_equals: ' ≤', not_contains: ' ≠', not_equals: ' ≠', not_in: ' ≠',
};

const RELATIVE_UNITS: Readonly<Record<string, readonly [one: string, many: string, feminine: boolean, english: string]>> = {
  calendar_month: ['mes calendario', 'meses calendario', false, 'calendar month'],
  calendar_week: ['semana calendario', 'semanas calendario', true, 'calendar week'],
  calendar_year: ['año calendario', 'años calendario', false, 'calendar year'],
  day: ['día', 'días', false, 'day'],
  month: ['mes', 'meses', false, 'month'],
  week: ['semana', 'semanas', true, 'week'],
  year: ['año', 'años', false, 'year'],
};

function relativeDateSummary([direction, count, unit]: readonly unknown[]): string {
  const [one, many, feminine, english] = RELATIVE_UNITS[String(unit)] ?? [String(unit), String(unit), false, String(unit)];
  if (direction === 'this') {
    return unit === 'day' ? tr('Hoy', 'Today') : tr(`${feminine ? 'Esta' : 'Este'} ${one}`, `This ${english}`);
  }
  const single = count === 1;
  const amount = single ? '' : `${String(count)} `;
  const start = `${direction === 'last' ? 'Últim' : 'Próxim'}${feminine ? 'a' : 'o'}${single ? '' : 's'}`;
  return tr(`${start} ${amount}${single ? one : many}`, `${direction === 'last' ? 'Last' : 'Next'} ${amount}${english}${single ? '' : 's'}`);
}

function filterSummary(field: string, operator: string, values: readonly unknown[], limit = values.length): string {
  if (operator === 'relative_date') {return relativeDateSummary(values);}
  const shown = values.slice(0, limit).map((value) => (value === null ? tr('(En blanco)', '(Blank)')
    : (datePartText(field, value as Scalar) ?? String(value)).replace(/T00:00:00(?:\.0+)?Z?$/, '')));
  const hidden = values.length > limit ? ` +${values.length - limit}` : '';
  return `${shown.join(operator === 'between' ? ' – ' : ', ')}${hidden}`;
}

function activeFilterLabel(field: string, operator: string, values: readonly unknown[] = []): string {
  return `${field}${operator === 'relative_date' ? ':' : FILTER_SIGNS[operator] ?? ':'} ${filterSummary(field, operator, values)}`;
}

function slicerShown(field: string, operator: string, values: readonly unknown[]): string {
  const present = values.filter((value): value is string | number | boolean => ['boolean', 'number', 'string'].includes(typeof value));
  if ((operator === 'equals' || operator === 'in') && present.length > 0 && present.length === values.length) {return slicerValuesId(present);}
  const [first = '', second = ''] = values.map(String);
  const bounds: Readonly<Record<string, [string, string]>> = {
    between: [first, second], greater_than_or_equals: [first, ''], less_than_or_equals: ['', first],
  };
  const range = bounds[operator];
  const sign = FILTER_SIGNS[operator]?.trim();
  return slicerSavedId(
    [sign, filterSummary(field, operator, values, 3)].filter(Boolean).join(' '),
    range?.every((bound) => !bound || /^\d{4}-\d{2}-\d{2}|^-?[\d.]+$/.test(bound)) ? range : undefined,
  );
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

export const App: React.FC<AppProps> = ({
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
  const [markSelections, setMarkSelections] = useState<Record<string, MarkSelection & { actions: MarkAction[]; ran: string[] }>>({});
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
  const [bookmarksReload, setBookmarksReload] = useState(0);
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
  const pageNames = useMemo(() => payload ? reportPageIds(payload.plan) : [], [payload?.plan]);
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
  const savedSlicers = useMemo(() => payload ? slicerDefaults(payload.plan) : [], [payload?.plan]);
  const reportActions = useMemo(
    () => payload ? reportActionsFromPlan(payload.plan) : new Map<string, ReportAction>(),
    [payload?.plan],
  );
  const navigatorBookmarks = useMemo(() => payload ? navigatorBookmarksFromPlan(payload.plan) : null, [payload?.plan]);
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
    setBookmarksError('');
    setAuthoredBookmarks([]);
    setSavedBookmarks([]);
    setActiveBookmarkId(null);
    setBookmarkDraftName('');
  }, [bookmarkScopeKey, storeBookmarks, useRemoteBookmarks, interactionEngine]);

  useEffect(() => {
    const plan = payload?.plan;
    const stored = storeBookmarks && hasScopedBookmarks(bookmarkScopeKey);
    if (!plan || !(stored || plan.bookmarks?.length)) {return;}
    let current = true;
    void loadBookmarks().then((codec) => {
      if (!current) {return;}
      setAuthoredBookmarks(codec.authoredBookmarksFromPlan(plan, bookmarkScopeKey));
      if (stored) {
        setSavedBookmarks(codec.loadScopedBookmarks(bookmarkScopeKey));
        setBookmarksError('');
      }
    }).catch(() => {
      if (current) {setBookmarksError(tr('No se pudieron cargar los marcadores.', 'Bookmarks could not be loaded.'));}
    });
    return () => {current = false;};
  }, [bookmarkScopeKey, bookmarksReload, interactionEngine, payload?.plan, storeBookmarks]);

  useEffect(() => {
    if (!useRemoteBookmarks || !runtimeEndpoint || !payload) {
      setBookmarksLoading(false);
      return;
    }
    const controller = new AbortController();
    setBookmarksLoading(true);
    setBookmarksError('');
    void loadRuntimeClient().then((client) => client.listRemoteBookmarks({
      authToken,
      baseUrl,
      fetchImpl,
      runtimeEndpoint,
      signal: controller.signal,
    }).catch((error: unknown) => {
      throw new Error(client.describeRuntimeError(error));
    }))
      .then(async (items) => {
        const { bookmarkFromRemote } = await loadBookmarks();
        if (controller.signal.aborted) {return;}
        setSavedBookmarks(items.map((item) => bookmarkFromRemote(item, bookmarkScopeKey)));
        setBookmarksError('');
        setBookmarksLoading(false);
      })
      .catch((error_: unknown) => {
        if (controller.signal.aborted) {return;}
        setSavedBookmarks([]);
        setBookmarksError(error_ instanceof Error && error_.message || tr('No se pudieron cargar los marcadores.', 'Bookmarks could not be loaded.'));
        setBookmarksLoading(false);
      });
    return () => controller.abort();
  }, [authToken, baseUrl, bookmarkScopeKey, fetchImpl, payload?.plan, bookmarksReload, runtimeEndpoint, useRemoteBookmarks]);

  const restartRuntime = useCallback(() => {
    pageSession.current?.controller.abort();
    pendingRefresh.current?.controller.abort();
    pendingRefresh.current = null;
    discardedInitialPayload.current = initialPayload;
    setPayload(null);
    setDataState('loading');
    setRuntimeReload((current) => current + 1);
  }, [initialPayload]);

  const slicedVisual = useCallback((visual: VisualSpec) => {
    if (!payload || !interactionEngine) {return { predicates: [], visual };}
    const { handled, query } = applySlicers(visual, payload.plan, savedSlicers, (slicer, page) => interactionEngine.pageFilter(slicer, page));
    const defaults = visual.query?.parameters;
    const parameters = { ...(defaults && typeof defaults === 'object' ? defaults : {}), ...currentParameters.current };
    return {
      predicates: interactionEngine.generateAllowlistedQueries(visual.name, pageByVisual.get(visual.name), handled),
      visual: { ...visual, query: { ...query, parameters } },
    };
  }, [interactionEngine, pageByVisual, payload, savedSlicers]);

  const requestVisuals = useCallback(async (specs: VisualSpec[], signal: AbortSignal) => {
    if (!runtimeEndpoint || !interactionEngine || !payload) {throw new Error('Runtime unavailable');}
    const more = new Map<string, boolean>();
    const { refreshVisuals } = await loadQueryClient();
    signal.throwIfAborted();
    const sliced = new Map(specs.map((spec) => [spec.name, slicedVisual(spec)]));
    const result = await refreshVisuals({
      authToken, fetchImpl, runtimeEndpoint, signal,
      materializationToken: payload.materialization_token,
      trustedApiBaseUrl: baseUrl,
      onWindow: (name, hasMore) => more.set(name, hasMore),
      predicatesFor: (name) => sliced.get(name)?.predicates ?? [],
      visuals: [...sliced.values()].map(({ visual }) => visual),
    });
    for (const [name, data] of result.updates) {
      const hasMore = more.get(name);
      if (hasMore !== undefined) {windows.set(data, hasMore);}
    }
    return result;
  }, [authToken, baseUrl, fetchImpl, interactionEngine, payload, runtimeEndpoint, slicedVisual, windows]);

  const analyze = useMemo<RequestAnalysis | undefined>(() => runtimeEndpoint ? (request, signal) => requestAnalysis({
    authToken, baseUrl, fetchImpl, materializationToken: payload?.materialization_token, runtimeEndpoint,
  }, request, signal) : undefined, [authToken, baseUrl, fetchImpl, payload?.materialization_token, runtimeEndpoint]);

  const analysisSpec = useCallback((visual: VisualSpec): VisualSpec => {
    if (!visual.query || !interactionEngine) {return visual;}
    try {
      const sliced = slicedVisual(visual);
      return { ...visual, query: JSON.parse(queryBody(sliced.visual, sliced.predicates)) as VisualSpec['query'] };
    } catch {
      return { ...visual, query: null };
    }
  }, [interactionEngine, slicedVisual]);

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
        failedVisuals.current.set(name, failureStatus ? `${title} (${failureStatus})` : title);
        changes.set(name, {});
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
    const explicitTargets = new Set(rules.filter((rule) => rule.kind === 'filter').map((rule) => rule.target));
    const sourcePage = sourceSpec?.page || 'Overview';
    const savedTargets = new Set(savedSlicers.find((entry) => entry.slicer === sourceVisual.name)?.targets);
    const candidates = payload.plan.visuals.filter((visual) => (
      visual.query
      && visual.name !== sourceVisual.name
      && (savedTargets.has(visual.name) || (
        (readsSource(visual, sourceDatasource) || (field && explicitTargets.has(visual.name)))
        && (rules.length === 0 ? (visual.page || 'Overview') === sourcePage : explicitTargets.has(visual.name))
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
    if (!payload || !interactionEngine) {return;}
    const updates: Record<string, unknown> = {};
    const targets = new Set<string>();
    for (const effect of effects) {
      if (effect.kind === 'url') {
        window.open(effect.url, '_blank', 'noopener,noreferrer');
      } else if (effect.kind === 'page') {
        interactionEngine.navigate({
          action_id: `mark-nav:${source.name}:${effect.page}`,
          kind: 'page_nav',
          target_page_id: effect.page,
          trigger_source_id: source.name,
        });
        setActivePage(effect.page);
      } else {
        const { name } = effect;
        const shown = shownParameter(payload, name);
        if (!(name in currentParameters.current) && shown !== undefined) {parameterDefaults.current[name] = shown;}
        const previous = updates[name] ?? currentParameters.current[name] ?? shown;
        updates[name] = effect.kind === 'set' ? effect.change(Array.isArray(previous) ? previous : []) : effect.value;
        const readers = parameterTargets(payload.plan, name);
        for (const visual of payload.plan.visuals) {
          const isAffected = effect.kind === 'set'
            ? readsSource(visual, String(source.query?.from_datasource ?? ''))
            : readers.size ? readers.has(visual.name) : (visual.page || 'Overview') === (source.page || 'Overview');
          if (isAffected) {targets.add(visual.name);}
        }
      }
    }
    if (Object.keys(updates).length === 0) {return;}
    currentParameters.current = { ...currentParameters.current, ...updates };
    setParameterValues(currentParameters.current);
    setActiveBookmarkId(null);
    setPayload((current) => applyParameterUpdatesToPayload(current, updates));
    void refreshVisuals(payload.plan.visuals.filter((visual) => visual.query && targets.has(visual.name)));
  }, [interactionEngine, payload, refreshVisuals]);

  const selectMark = useCallback((visual: InterpretedVisual, source: VisualSpec, selection: MarkSelection) => {
    if (!payload || !hasMarkRules(payload.plan, visual.name)) {return;}
    const previous = markSelections[visual.name];
    const isCleared = previous !== undefined && isSameMark(previous, selection);
    const actions = isCleared ? [] : markActions(payload.plan, visual, selection);
    const running = actions.filter((action) => action.runsOnSelect);
    const leavesPage = running.some((action) => action.effect.kind === 'page');
    const selected = isCleared || leavesPage ? {} : {
      [visual.name]: { ...selection, actions, ran: running.map((action) => action.name) },
    };
    setMarkSelections((current) => ({
      ...Object.fromEntries(Object.entries(current).filter(([name]) => name !== visual.name)), ...selected,
    }));
    const marks = isCleared ? {} : highlightedMarks(payload.plan, visual, selection);
    const page = source.page || 'Overview';
    setMarkHighlights((current) => ({
      ...Object.fromEntries(Object.entries(current).filter(([name]) => pageByVisual.get(name) !== page)), ...marks,
    }));
    applyMarkEffects(source, isCleared
      ? previous.actions.flatMap(({ clear, name }) => (clear && previous.ran.includes(name) ? [clear] : []))
      : running.map((action) => action.effect));
  }, [applyMarkEffects, markSelections, pageByVisual, payload]);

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
    selectMark(sourceVisual, sourceSpec, { fieldRef, rowIndex, value });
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
    const field = physicalField(payload.plan, sourceSpec, fieldName);
    const candidates = payload.plan.visuals.filter((visual) => (
      visual.query
      && (field || readsSource(visual, sourceDatasource))
      && explicitTargets.has(visual.name)
    ));
    interactionEngine.select(sourceVisual.name, field?.target_field ?? fieldName, [value], undefined, undefined, field?.target_entity);
    setActiveBookmarkId(null);
    setInteractionRevision((rev) => rev + 1);
    await refreshVisuals(candidates);
  }, [drillthroughFields, interactionEngine, payload, refreshVisuals, selectMark]);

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
    if (toggled && page && document.activeElement === document.body) {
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
      setPayload(initialPayload);
      setError('');
      setDataState('ready');
      return dispose;
    }
    setPayload(null);
    if (!runtimeEndpoint) {
      setError(tr('Falta la versión del informe.', 'The report version is missing.'));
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
        if (error instanceof RuntimeLoadError && error.code === 'not_materialized') {
          setDataState('empty');
          return;
        }
        setError(error instanceof Error && error.message || tr('El servicio de datos no está disponible. Inténtalo de nuevo más tarde.', 'The data service is unavailable. Try again later.'));
        setDataState('error');
      });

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
          .filter((rule) => rule.kind === 'filter' || rule.kind === 'highlight' || isMarkRule(rule))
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
          (visual) => navigatorMarkSelections[visual.name] ?? markHighlights[visual.name],
          runtimeEndpoint && dataState !== 'refreshing' ? loadWindow : undefined,
          windows,
          runtimeEndpoint ? (visual, value) => { void handleParameterChange(visual, value); } : undefined,
        ),
      };
    } catch (error: unknown) {
      return { rendered: [], renderError: String(error instanceof Error ? error.message : error) };
    }
  }, [dataState, drillthroughFields, filterValues, locale, handleDataSelect, handleFilterChange, handleParameterChange, loadWindow, markHighlights, navigatorMarkSelections, payload, projectedPlan, runtimeEndpoint, windows]);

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

  if (dataState === 'empty') {
    return <main className="dv-runtime-empty"><p>{tr('Este informe todavía no tiene contenido.', 'This report has no content yet.')}</p></main>;
  }
  if (error || renderError) {
    return <main role="alert" className="dv-runtime-error">{error || tr('No se pudo mostrar el informe.', 'The report could not be displayed.')}</main>;
  }
  if (dataState === 'loading' || !payload) {return <main aria-busy="true" className="dv-runtime-loading">{tr('Cargando DataVIZ…', 'Loading DataVIZ…')}</main>;}

  if (!payload.plan.visuals || (payload.plan.visuals.length === 0 && pageNames.length < 2)) {
    return (
      <main className="dv-runtime-empty">
        <p>{tr('Sin visuales.', 'No visuals.')}</p>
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
  const accentStyle = (name: string): Record<string, string> => {
    const accent = String(visualAccents.get(name));
    return /^#[0-9a-f]{6}$/i.test(accent) ? { '--dv-accent': accent } : {};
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
  const selectedVisuals = swapSheets(deduplicateCompactReplicas(selectedPageVisuals), payload.results);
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
        <Suspense fallback={<span aria-busy="true">{tr('Navegador de jerarquía', 'Hierarchy Navigator')}</span>}>
          <HierarchyNavigatorVisual
            navigator={navigator}
            onSelect={(selection) => handleNavigatorSelect(navigator, selection)}
            results={sourceResults}
            selectedId={navigatorSelections[navigator.navigationId]}
            sourceRoles={sourceSpec.data_roles ?? {}}
          />
        </Suspense>
      ),
      spec,
    }];
  });
  const layoutVisuals = [...selectedVisuals, ...concealedPages.get(selectedPage) ?? [], ...navigatorVisuals];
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

  const handleReportAction = (sourceVisualName: string, action: ReportAction, choice?: number) => {
    if (!interactionEngine) {return;}
    if (action.kind === 'bookmark') {
      const page = action.targetPageId ?? selectedPage;
      const steps = page === selectedPage && toggled?.steps || [];
      setToggled({ page, steps: [...steps.filter(({ source }) => source !== sourceVisualName), { ...action, choice, source: sourceVisualName }] });
    }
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
      const targetVisuals = queriedVisuals(action.targetPageId);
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
      nextState = interactionEngine.navigate({
        action_id: actionId, kind: action.kind === 'page' ? 'page_nav' : action.kind, target_page_id: action.targetPageId, trigger_source_id: sourceVisualName,
      });
    } else {
      return;
    }
    setActivePage(nextState.currentPageId);
    setInteractionRevision((rev) => rev + 1);
  };

  const handleMarkMenu = (source: VisualSpec, action: MarkAction) => {
    setMarkSelections((current) => {
      const selected = current[source.name];
      return selected ? { ...current, [source.name]: { ...selected, ran: [...selected.ran, action.name] } } : current;
    });
    applyMarkEffects(source, [action.effect]);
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
    const targetVisuals = queriedVisuals(targetPage);
    if (targetVisuals.length > 0 && runtimeEndpoint) {
      void refreshVisuals(targetVisuals);
    }
  };

  const handleToggleTooltipPreview = (spec: VisualSpec) => {
    if (!interactionEngine) {return;}
    const currentTooltip = interactionEngine.getState().activeTooltip;
    if (currentTooltip?.source_visual_id === spec.name) {
      interactionEngine.hideTooltip();
      setInteractionRevision((rev) => rev + 1);
      return;
    }
    interactionEngine.showTooltip(spec.name);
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
      && (!sourceDatasource || readsSource(visual, sourceDatasource))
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
          name: tr('Navegador de jerarquía', 'Hierarchy Navigator'),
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
    setMarkSelections({});
    setMarkHighlights({});
    setDrillthroughSelection(null);
    setActivePage(restoredState.currentPageId);

    const restoredSlicers: Record<string, string> = snapshot.slicerValues
      ? { ...snapshot.slicerValues }
      : {};
    for (const [filterId, filter] of Object.entries(restoredState.activeFilters)) {
      if (filter.is_interactive_slicer && filter.values?.length) {
        restoredSlicers[filterId] = slicerShown(filter.target_field, filter.operator, filter.values);
      }
    }
    replacePageSlicers(targetPage, restoredSlicers);

    const nextParameters: Record<string, unknown> = { ...snapshot.parameterStates };
    for (const visual of payload.plan.visuals) {
      const ref = visual.kind === 'slicer' ? visual.data_roles?.filter_target : undefined;
      const name = ref?.startsWith('parameter:') ? ref.slice('parameter:'.length) : '';
      const shown = ref && payload.results.visuals[visual.name]?.[ref];
      if (name in nextParameters && !(name in currentParameters.current) && !(name in parameterDefaults.current) && shown !== undefined) {
        parameterDefaults.current[name] = shown;
      }
    }
    const parameterRefreshes = new Set(Object.keys({ ...currentParameters.current, ...nextParameters })
      .flatMap((name) => [...parameterTargets(payload.plan, name)]));
    currentParameters.current = nextParameters;
    setParameterValues(nextParameters);
    setNavigatorSelections(snapshot.navigatorSelections ? { ...snapshot.navigatorSelections } : {});
    setNavigatorMarkSelections(
      snapshot.navigatorMarkSelections ? structuredClone(snapshot.navigatorMarkSelections) : {},
    );
    setInteractionRevision((rev) => rev + 1);
    setPayload((current) => applyParameterUpdatesToPayload(current, { ...parameterDefaults.current, ...nextParameters }));

    const restoredTargets = activeInteractionTargets(payload.plan, restoredState);
    const pageCandidates = payload.plan.visuals.filter((spec) => spec.query && (
      interactionResultTargets.current.has(spec.name) || pendingRefresh.current?.targets.has(spec.name) || restoredTargets.has(spec.name) || parameterRefreshes.has(spec.name)
      || (spec.kind !== 'slicer' && (spec.page || 'Overview') === targetPage)
    ));

    void refreshVisuals(pageCandidates);
  };

  const handleBookmarkListChange = (nextBookmarks: BookmarkSnapshot[]) => {
    setSavedBookmarks(nextBookmarks);
    if (bookmarkScopeKey && storeBookmarks && !bookmarksError) {
      void loadBookmarks().then((codec) => codec.saveScopedBookmarks(bookmarkScopeKey, nextBookmarks));
    }
  };

  const remoteActions = async () => {
    if (!runtimeEndpoint) {throw new Error('Runtime endpoint unavailable');}
    const [{ remoteBookmarkActions }, client, codec] = await Promise.all([loadRemoteBookmarks(), loadRuntimeClient(), loadBookmarks()]);
    return remoteBookmarkActions(client, codec, { authToken, baseUrl, fetchImpl, runtimeEndpoint }, bookmarkScopeKey, setSavedBookmarks);
  };

  const handleCreateRemoteBookmark = async (draft: BookmarkSnapshot) => (await remoteActions()).create(draft);

  const handleDeleteRemoteBookmark = async (bookmarkId: string) => {
    await (await remoteActions()).remove(bookmarkId);
    setActiveBookmarkId((current) => (current === bookmarkId ? null : current));
  };

  const handleShareRemoteBookmark = async (bookmarkId: string, visibility: BookmarkVisibility, sharedWith: readonly string[]) => (
    (await remoteActions()).share(bookmarkId, visibility, sharedWith)
  );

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
          onClick={handleBackNavigation}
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
  const pageNav = pageNames.length > 1 && (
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
                const target = pageNames[pageNames.indexOf(selectedPage) + 1];
                if (target) {navigateToPage(target);}
              }}
              type="button"
            >
              &rsaquo;
            </button>
            <span className="dv-page-nav-status">
              {tr('Página', 'Page')} {navWindow.position} {tr('de', 'of')} {navWindow.total}
            </span>
          </>
        )}
      </nav>
    );
  const page = (
    <section aria-busy={canvasState === 'loading'} aria-label={pageTitle(selectedPage)} className="dv-page" data-page={selectedPage} ref={pageRef} tabIndex={-1}>
      {!shell && <h1>{pageTitle(selectedPage)}</h1>}
      {canvasReady && <MapViewStateContext.Provider value={mapViewContextValue}>
        <ImageClientContext.Provider value={imageClient}>
        <div className="dv-canvas-viewport">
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
            const markMenu = markSelections[spec.name]?.actions.filter((action) => !action.runsOnSelect) ?? [];
            return (
              <article
                className={`dv-visual dv-visual--${layoutRole(spec)}`}
                data-visual={spec.name}
                data-visual-kind={spec.kind}
                key={element.key}
                style={{ ...geometryStyle(spec, layoutVisuals), ...accentStyle(spec.name) }}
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
                        aria-label={`${tr('Ir a detalle', 'Go to detail')} ${detailTarget} ${tr('desde', 'from')} ${visualTitle}`}
                        className="dv-visual-context-btn"
                        onClick={() => handleDetailNavigation(spec.name, detailTarget)}
                        type="button"
                      >
                        {tr('Ir a detalle', 'Go to detail')}: {detailTarget}
                      </button>
                    )}
                    {ttSpec && (
                      <button
                        aria-expanded={isTooltipOpen}
                        aria-haspopup="dialog"
                        aria-label={`${tr('Vista previa de detalle para', 'Detail preview for')} ${visualTitle}`}
                        className="dv-visual-context-btn"
                        onClick={(event) => {event.currentTarget.focus(); handleToggleTooltipPreview(spec);}}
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
                    disabledReason={reportAction.kind === 'page' && !reportAction.targetPageId ? tr('La página de destino está vacía', 'The destination page is empty') : reportAction.kind === 'drillthrough' && !(
                      drillthroughSelection?.pageId === selectedPage
                      && reportAction.fields.includes(drillthroughSelection.field)
                    ) ? `${tr('Selecciona un valor de', 'Select a value of')} ${reportAction.fields.join(tr(' o ', ' or '))} ${tr('para habilitar', 'to enable')}` : undefined}
                    label={spec.shape?.text ?? (['actionButton', 'basicShape', 'shape'].includes(spec.title ?? '') ? undefined : spec.title)}
                    onActivate={() => handleReportAction(spec.name, reportAction)}
                  />
                ) : ['decomposition_tree', 'key_influencers', 'qna'].includes(spec.kind)
                  && !hasUnavailableVisualData(payload.results, spec.name) ? (
                  <React.Suspense fallback={<p role="status">{tr('Cargando análisis…', 'Loading analysis…')}</p>}>
                    <AnalysisVisual spec={analysisSpec(spec)} plan={payload.plan} data={payload.results.visuals[spec.name]}
                      state={analysis[spec.name]} analyze={dataState === 'ready' ? analyze : undefined}
                      onChange={(state) => {
                        setActiveBookmarkId(null);
                        setAnalysis((current) => ({ ...current, [spec.name]: state }));
                      }} />
                  </React.Suspense>
                ) : spec.title === 'Page navigator' && !spec.query ? (
                  <Suspense fallback={null}>
                    <PageNavigator current={selectedPage} geometry={spec.geometry} onSelect={navigateToPage} pages={pageNames} titleOf={pageTitle} />
                  </Suspense>
                ) : isBookmarkNavigator(spec) ? (
                  <Suspense fallback={null}>
                    <BookmarkNavigator choices={navigatorChoices(spec.name)} geometry={spec.geometry} />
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
              style={geometryStyle(spec, layoutVisuals)}
            >
              {element}
            </article>
          ))}
        </div>
      </div></ImageClientContext.Provider></MapViewStateContext.Provider>}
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
    <main className={shell ? 'dv-runtime dv-runtime--shell' : 'dv-runtime'} data-state={canvasState}>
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
      {filterError && <p className="dv-filter-error" role="alert">{tr('Filtro no aplicado:', 'Filter not applied:')} {filterError}</p>}
      {[...new Set(requiredPages)].map((page) => {
        const failure = pageLoads.get(page);
        return failure && (
          <div className="dv-filter-error" key={page} role="alert">
            {page}: {failure} <button onClick={() => loadPage(page)} type="button">{tr('Reintentar', 'Retry')}</button>
          </div>
        );
      })}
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
                  parameterStates: parameterStateMap,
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
                pageTitle={pageTitle}
                remoteMode={useRemoteBookmarks}
                scopeKey={bookmarkScopeKey}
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
