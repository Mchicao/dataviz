import { RUNTIME_RESULTS_SCHEMA_VERSION } from '../runtime/types';
import type { RuntimeResults, Scalar } from '../runtime/types';
import { isLocalEvaluationError, LocalEvaluationError } from './modeling/localEvaluationError';
import type { Filter, SemanticModel, VisualLayoutSpec } from './types';

const dates = ['2026-01-01', '2026-02-01', '2026-03-01', '2026-04-01', '2026-05-01', '2026-06-01'];
const regions = ['Norte', 'Centro', 'Sur', 'Oriente', 'Norte', 'Centro'];
const categories = ['Tecnología', 'Oficina', 'Mobiliario', 'Servicios', 'Tecnología', 'Oficina'];

const samples: Record<string, readonly Scalar[] | Scalar> = {
  'field:Category': categories,
  'field:OrderDate': dates,
  'field:Profit': [12400, 16800, 9900, 23100, 17200, 26800],
  'field:Region': regions,
  'field:Sales': [182000, 224000, 198000, 276000, 241000, 309000],
  'field:Segment': ['Consumo', 'Empresa', 'Pyme', 'Gobierno', 'Consumo', 'Empresa'],
  'measure:Orders': [312, 377, 341, 429, 398, 476],
  'measure:Profit': [24000, 31000, 22000, 44000, 36000, 51000],
  'measure:ProfitMargin': 0.148,
  'measure:Sales': [182000, 224000, 198000, 276000, 241000, 309000],
};

export function sampleResultsFor(
  visuals: VisualLayoutSpec[],
  model?: SemanticModel | null,
  pageId?: string,
): RuntimeResults {
  return {
    schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
    visuals: Object.fromEntries(visuals.map((visual) => [visual.name, sortedSeries(visual, sampleSeriesFor(visual, model, pageId))])),
  };
}

export function sortedSeries(
  { sort }: VisualLayoutSpec,
  series: Record<string, Scalar | readonly Scalar[]>,
): Record<string, Scalar | readonly Scalar[]> {
  const keys = sort && Object.entries(series).find(([ref]) => ref.slice(ref.indexOf(':') + 1) === sort.by)?.[1];
  if (!sort || !Array.isArray(keys)) {return series;}
  const before = (left: Scalar, right: Scalar) => (left === right ? 0 : left === null ? 1 : right === null ? -1 : left < right ? -1 : 1);
  const order = keys.map((_, index) => index)
    .sort((left, right) => (sort.direction === 'desc' ? before(keys[right], keys[left]) : before(keys[left], keys[right])));
  return Object.fromEntries(Object.entries(series).map(([ref, column]) => [
    ref, Array.isArray(column) && column.length === keys.length ? order.map((index) => column[index]) : column,
  ]));
}

export function sampleSeriesFor(
  visual: VisualLayoutSpec,
  model?: SemanticModel | null,
  pageId?: string,
): Record<string, Scalar | readonly Scalar[]> {
  try {
    if ((model?.filters ?? []).some((filter) => filterApplies(filter, visual.id, pageId))) {
      return emptySeriesFor(visual);
    }
  } catch (error) {
    if (!isLocalEvaluationError(error)) {throw error;}
    return emptySeriesFor(visual);
  }
  return groupedSeriesFor(visual, Object.fromEntries(Object.values(visual.data_roles).map((ref) => [
    ref, scalarOrSeries(ref, isScalarVisual(visual)),
  ])));
}

export function emptySeriesFor(visual: VisualLayoutSpec): Record<string, Scalar | readonly Scalar[]> {
  return Object.fromEntries(Object.values(visual.data_roles).map((ref) => [ref, isScalarVisual(visual) ? null : []]));
}

export function filterApplies(filter: Filter, visualId: string, pageId?: string): boolean {
  if (!filter.applies_to?.length) {return true;}
  return filter.applies_to.map((hint) => {
    const scope = hint.trim().toLowerCase();
    if (scope === 'report' || scope === 'workbook') {return true;}
    if (scope.startsWith('visual:') && scope.length > 7) {
      return scope.slice(7).trim() === visualId.toLowerCase();
    }
    if (scope.startsWith('page:') && scope.length > 5 && pageId !== undefined) {
      return scope.slice(5).trim() === pageId.toLowerCase();
    }
    throw new LocalEvaluationError(`alcance de filtro no resoluble: ${hint}`);
  }).some(Boolean);
}

function groupedSeriesFor(
  visual: VisualLayoutSpec,
  base: Record<string, Scalar | readonly Scalar[]>,
): Record<string, Scalar | readonly Scalar[]> {
  const roles = Object.values(visual.data_roles);

  if (keepsSourceRows(visual)) {return base;}
  const categoryRef = roles.find((ref) => ref.startsWith('field:'));
  if (isScalarVisual(visual) || !categoryRef
    || !roles.some((ref) => ref.startsWith('measure:'))) {
    return base;
  }

  const categories = base[categoryRef];
  if (!Array.isArray(categories)) {return base;}

  const seriesRef = roles.find((ref) => ref.startsWith('field:') && ref !== categoryRef);
  const seriesColumn = seriesRef ? base[seriesRef] : undefined;
  if (seriesRef && Array.isArray(seriesColumn)) {
    const firstIndexOfPair = new Map<string, { category: string; series: string }>();
    for (let index = 0; index < categories.length; index += 1) {
      const category = categories[index];
      const series = seriesColumn[index];
      if (category === null || series === null) {continue;}
      const key = `${String(category)}\u0000${String(series)}`;
      if (!firstIndexOfPair.has(key)) {
        firstIndexOfPair.set(key, { category: String(category), series: String(series) });
      }
    }
    const pairs = [...firstIndexOfPair.values()];
    const groupedPairs: Record<string, Scalar | readonly Scalar[]> = {
      [categoryRef]: pairs.map((pair) => pair.category),
      [seriesRef]: pairs.map((pair) => pair.series),
    };
    for (const ref of roles) {
      if (ref === categoryRef || ref === seriesRef || !ref.startsWith('measure:')) {continue;}
      const values = base[ref];
      if (!Array.isArray(values)) {groupedPairs[ref] = values; continue;}
      const totals = new Map<string, number>([...firstIndexOfPair.keys()].map((key) => [key, 0]));
      for (let index = 0; index < categories.length; index += 1) {
        const category = categories[index];
        const series = seriesColumn[index];
        const value = values[index];
        if (category === null || series === null || typeof value !== 'number') {continue;}
        const key = `${String(category)}\u0000${String(series)}`;
        totals.set(key, (totals.get(key) ?? 0) + value);
      }
      groupedPairs[ref] = pairs.map((pair) => totals.get(`${pair.category}\u0000${pair.series}`) ?? 0);
    }
    return groupedPairs;
  }

  const firstIndexOfCategory = new Map<string, number>();
  for (let index = 0; index < categories.length; index += 1) {
    const category = categories[index];
    if (category === null) {continue;}
    const key = String(category);
    if (!firstIndexOfCategory.has(key)) {firstIndexOfCategory.set(key, index);}
  }

  const grouped: Record<string, Scalar | readonly Scalar[]> = {
    [categoryRef]: [...firstIndexOfCategory.keys()],
  };
  for (const ref of roles) {
    if (ref === categoryRef || !ref.startsWith('measure:')) {continue;}
    const values = base[ref];
    if (!Array.isArray(values)) { grouped[ref] = values; continue; }
    const totals = new Map<string, number>([...firstIndexOfCategory.keys()].map((key) => [key, 0]));
    for (let index = 0; index < categories.length; index += 1) {
      const category = categories[index];
      const value = values[index];
      if (category === null || typeof value !== 'number') {continue;}
      totals.set(String(category), (totals.get(String(category)) ?? 0) + value);
    }
    grouped[ref] = [...firstIndexOfCategory.keys()].map((key) => totals.get(key) ?? 0);
  }
  for (const ref of roles) {
    if (!ref.startsWith('field:') || ref === categoryRef) {continue;}
    const values = base[ref];
    grouped[ref] = Array.isArray(values)
      ? [...firstIndexOfCategory.values()].map((index) => values[index] ?? null) : values;
  }
  return grouped;
}

type VisualShape = Pick<VisualLayoutSpec, 'kind' | 'data_roles'>;

export function isScalarVisual({ kind, data_roles }: VisualShape): boolean {
  return kind === 'card' || kind === 'kpi' || kind === 'gauge'
    || ((kind === 'multi_row_card' || kind === 'text_box') && !Object.values(data_roles).some((ref) => ref.startsWith('field:') && !/^field:__inline_\d+$/.test(ref)));
}

const SOURCE_ROW_KINDS = new Set(['density', 'heatmap', 'polygon', 'sankey', 'sunburst']);

export function keepsSourceRows({ kind, data_roles }: VisualShape): boolean {
  return SOURCE_ROW_KINDS.has(kind) || (kind === 'circle_view' && data_roles.detail !== undefined);
}

function scalarOrSeries(ref: string, scalar: boolean) {
  const sample = samples[ref];
  if (sample === undefined) {return scalar ? null : [];}
  if (!scalar) {return sample;}
  if (!Array.isArray(sample)) {return sample;}
  return sample.reduce<number>((total, value) => (
    total + (typeof value === 'number' ? value : 0)
  ), 0);
}
