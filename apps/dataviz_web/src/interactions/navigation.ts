
import type { VisualSpec } from '../runtime/types';
import { querySources } from './slicerDefaults';
import type { DrillSpec } from './types';

const LEVEL_ROLE_PATTERN = /^(x|y)_axis(?:_(\d+))?$/;

export interface DeclaredDrillPath {
  readonly name?: string;
  readonly levels: readonly string[];
  readonly datasource?: string;
}

export function drillPathsFromMetadata(metadata?: Record<string, unknown>): DeclaredDrillPath[] {
  const raw = metadata?.drill_paths;
  if (!Array.isArray(raw)) {return [];}
  const paths: DeclaredDrillPath[] = [];
  for (const item of raw) {
    if (!item || typeof item !== 'object') {continue;}
    const record = item as Record<string, unknown>;
    if (!Array.isArray(record.levels)) {continue;}
    const levels = record.levels.filter((level): level is string => typeof level === 'string' && level.length > 0);
    if (levels.length < 2) {continue;}
    paths.push({
      datasource: typeof record.datasource === 'string' ? record.datasource : undefined,
      levels,
      name: typeof record.name === 'string' ? record.name : undefined,
    });
  }
  return paths;
}

function axisFieldLevels(spec: VisualSpec): string[] {
  interface Level {
    family: 'x' | 'y';
    index: number;
    field: string;
  }
  const levels: Level[] = [];
  for (const [role, ref] of Object.entries(spec.data_roles ?? {})) {
    const match = role.match(LEVEL_ROLE_PATTERN);
    if (!match || !String(ref).startsWith('field:')) {continue;}
    levels.push({
      family: match[1] === 'x' ? 'x' : 'y',
      field: String(ref).slice('field:'.length),
      index: Number(match[2] ?? 0),
    });
  }
  if (levels.length < 2) {return [];}
  const xLevels = levels.filter((level) => level.family === 'x');
  const yLevels = levels.filter((level) => level.family === 'y');
  const chosen = yLevels.length >= xLevels.length ? yLevels : xLevels;
  return [...new Set(
    [...chosen].sort((left, right) => left.index - right.index).map((level) => level.field),
  )];
}

function belongsToDeclaredPath(
  fields: readonly string[],
  path: DeclaredDrillPath,
  datasource: string,
): boolean {
  if (path.datasource && datasource && path.datasource !== datasource) {return false;}
  let cursor = -1;
  for (const field of fields) {
    cursor = path.levels.indexOf(field, cursor + 1);
    if (cursor < 0) {return false;}
  }
  return true;
}

export function hierarchyLevelsForVisual(
  spec: VisualSpec,
  declaredPaths: readonly DeclaredDrillPath[] = [],
): string[] {
  const fields = axisFieldLevels(spec);
  if (fields.length < 2 || declaredPaths.length === 0) {return [];}
  return declaredPaths.some((path) => querySources(spec).some((source) => belongsToDeclaredPath(fields, path, source))) ? fields : [];
}

export function derivePageDrills(
  pageId: string,
  visuals: readonly VisualSpec[],
  declaredPaths: readonly DeclaredDrillPath[] = [],
): DrillSpec[] {
  const drills: DrillSpec[] = [];
  for (const spec of visuals) {
    const hierarchyLevels = hierarchyLevelsForVisual(spec, declaredPaths);
    if (hierarchyLevels.length < 2) {continue;}
    drills.push({
      current_level_index: 0,
      drill_id: `${pageId}:derived-drill:${spec.name}`,
      hierarchy_levels: hierarchyLevels,
      target_visual_id: spec.name,
    });
  }
  return drills;
}

function expressionFieldName(value: unknown): string {
  if (!value || typeof value !== 'object') {return '';}
  const expression = value as Record<string, unknown>;
  return expression.kind === 'field_ref' && typeof expression.name === 'string' ? expression.name : '';
}

function selectFieldName(value: unknown): string {
  if (!value || typeof value !== 'object') {return '';}
  return expressionFieldName((value as Record<string, unknown>).expression);
}

export function visualAtHierarchyLevel(
  spec: VisualSpec,
  hierarchyLevels: readonly string[],
  levelIndex: number,
): VisualSpec {
  if (!spec.query || hierarchyLevels.length < 2) {return spec;}
  const activeLevel = hierarchyLevels[Math.max(0, Math.min(levelIndex, hierarchyLevels.length - 1))];
  const query = spec.query as Record<string, unknown>;
  const groupBy = Array.isArray(query.group_by) ? query.group_by : [];
  const select = Array.isArray(query.select) ? query.select : [];
  const hierarchy = new Set(hierarchyLevels);

  const activeGroup = groupBy.find((expression) => expressionFieldName(expression) === activeLevel);
  const activeSelect = select.find((item) => selectFieldName(item) === activeLevel);
  const activeExpression = activeGroup
    ?? (activeSelect && typeof activeSelect === 'object'
      ? (activeSelect as Record<string, unknown>).expression
      : undefined);
  if (!activeExpression || !activeSelect) {return spec;}

  const retainedGroup = groupBy.filter((expression) => !hierarchy.has(expressionFieldName(expression)));
  const retainedSelect = select.filter((item) => !hierarchy.has(selectFieldName(item)));
  const aliases = new Map(select.map((item) => [item?.alias, selectFieldName(item)]));
  const sortedField = (item: unknown) => aliases.get(selectFieldName(item)) ?? selectFieldName(item);
  const sortBy = Array.isArray(query.sort_by) ? query.sort_by : undefined;
  const kept = sortBy?.find((item) => sortedField(item) === activeLevel) ?? sortBy?.find((item) => hierarchy.has(sortedField(item)));
  const nextSortBy = sortBy?.filter((item) => item === kept || !hierarchy.has(sortedField(item)))
    .map((item) => item === kept && sortedField(item) !== activeLevel ? { ...item, expression: activeExpression } : item);
  const roles = Object.entries(spec.data_roles ?? {});
  const hierarchyRefs = new Set(hierarchyLevels.map((level) => `field:${level}`));
  const dataRoles = Object.fromEntries(roles.flatMap(([role, ref]) => {
    if (!hierarchyRefs.has(ref)) {return [[role, ref]];}
    if (LEVEL_ROLE_PATTERN.exec(role)?.[2]) {return [];}
    return [[role, `field:${activeLevel}`]];
  }));
  return {
    ...spec,
    data_roles: dataRoles,
    query: {
      ...query,
      group_by: [...retainedGroup, activeExpression],
      select: [...retainedSelect, activeSelect],
      ...(nextSortBy && { sort_by: nextSortBy }),
    },
  };
}

export interface NavigationContract {
  readonly geometry?: VisualSpec['geometry'];
  readonly kind: 'hierarchy';
  readonly mode: 'flat' | 'recursive';
  readonly navigation_id: string;
  readonly page_id: string;
  readonly source_selection?: { readonly listen?: boolean };
  readonly source_visual_id: string;
}

export function navigationContracts(metadata?: Record<string, unknown>): NavigationContract[] {
  const contracts = metadata?.navigation_contracts;
  return Array.isArray(contracts) ? contracts.filter((contract) => contract?.kind === 'hierarchy'
    && ['flat', 'recursive'].includes(contract.mode) && contract.page_id && contract.source_visual_id) : [];
}

export interface PageNavWindow {
  readonly visible: readonly string[];
  readonly hasOverflow: boolean;
  readonly canPrev: boolean;
  readonly canNext: boolean;
  readonly position: number;
  readonly total: number;
}

export function pageNavWindow(
  pageNames: readonly string[],
  selectedPage: string,
  visibleCount: number,
): PageNavWindow {
  const total = pageNames.length;
  const selectedIndex = Math.max(0, pageNames.indexOf(selectedPage));
  const windowSize = Math.max(1, Math.min(Math.floor(visibleCount), total));
  let start = selectedIndex - Math.floor((windowSize - 1) / 2);
  start = Math.max(0, Math.min(start, total - windowSize));
  const hasOverflow = total > windowSize;
  return {
    canNext: hasOverflow && selectedIndex < total - 1,
    canPrev: hasOverflow && selectedIndex > 0,
    hasOverflow,
    position: selectedIndex + 1,
    total,
    visible: pageNames.slice(start, start + windowSize),
  };
}
