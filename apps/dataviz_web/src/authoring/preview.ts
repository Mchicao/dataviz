import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../runtime/types';
import type { RenderPlan, RuntimeResults, Scalar } from '../runtime/types';
import { evaluateExpression, evaluateFieldColumn, isLocalEvaluationError, LocalEvaluationError } from './modeling/evaluate';
import type { LocalDataset } from './csv';
import type { Expression, Filter, PresentationSnapshot, SemanticFilterOperator, SemanticModel, VisualLayoutSpec } from './types';

const dates = ['2026-01-01', '2026-02-01', '2026-03-01', '2026-04-01', '2026-05-01', '2026-06-01'];
const regions = ['Norte', 'Centro', 'Sur', 'Oriente', 'Norte', 'Centro'];
const categories = ['Tecnología', 'Oficina', 'Mobiliario', 'Servicios', 'Tecnología', 'Oficina'];

const FILTER_ARITY: Record<SemanticFilterOperator, 0 | 1 | 2 | 'many'> = {
  between: 2,
  contains: 1,
  ends_with: 1,
  eq: 1,
  gt: 1,
  gte: 1,
  in: 'many',
  is_not_null: 0,
  is_null: 0,
  lt: 1,
  lte: 1,
  ne: 1,
  not_contains: 1,
  not_in: 'many',
  starts_with: 1,
};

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

export function renderPlanForPresentation(
  presentation: PresentationSnapshot,
  model?: SemanticModel | null,
): RenderPlan {
  return {
    description: 'Vista previa local del editor DataVIZ',
    schema_version: RENDER_PLAN_SCHEMA_VERSION,
    visuals: presentation.visuals.map((visual) => {
      const metricRef = Object.values(visual.data_roles).find((r) => r.startsWith('measure:'));
      const metricName = metricRef ? metricRef.slice('measure:'.length) : undefined;
      const metric = model?.metrics.find((m) => m.name === metricName);
      const formatString = metric?.format_string || undefined;
      return {
        data_roles: visual.data_roles,
        format_string: formatString,
        geometry: { ...visual.geometry },
        kind: visual.kind,
        name: visual.name,
        page: 'Canvas',
        properties: {
          show_category_labels: visual.format_settings?.show_category_labels ?? true,
          show_data_labels: visual.format_settings?.show_data_labels ?? true,
        },
        title: visual.title,
        ...(visual.custom_spec ? { custom_spec: visual.custom_spec } : {}),
      };
    }),
  };
}

export function previewResultsFor(
  visuals: VisualLayoutSpec[],
  dataset?: LocalDataset | null,
  model?: SemanticModel | null,
  pageId?: string,
): RuntimeResults {
  return {
    schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
    visuals: Object.fromEntries(visuals.map((visual) => [
      visual.name,
      previewSeriesFor(visual, dataset, model, pageId),
    ])),
  };
}

function previewSeriesFor(
  visual: VisualLayoutSpec,
  dataset?: LocalDataset | null,
  model?: SemanticModel | null,
  pageId?: string,
): Record<string, Scalar | readonly Scalar[]> {
  try {
    const filters = (model?.filters ?? []).filter((filter) => filterApplies(filter, visual.id, pageId));
    if (filters.length > 0) {
      if (!dataset || !model) {throw new LocalEvaluationError('filtros sin dataset local');}
      const predicates = filters.map((filter) => {
        const values = filterOperands(filter, dataset, model);
        assertRowFilterExpression(filter.target, dataset, model);
        if (filter.target.entity && filter.target.entity !== dataset.name) {
          throw new LocalEvaluationError('campo de otra entidad sin datos locales relacionados');
        }
        if (dataset.rows.length === 0) {
          evaluateExpression(filter.target, [], { activeMetrics: new Set(), source: { dataset, model } });
        }
        const column = evaluateFieldColumn(filter.target.name!, { dataset, model });
        return (index: number): boolean => filterMatches(filter, values, column[index]);
      });
      const rows = dataset.rows.filter((_, index) => {
        let matches = true;
        for (const predicate of predicates) {
          if (!predicate(index)) {matches = false;}
        }
        return matches;
      });
      return datasetSeriesFor(visual, { ...dataset, rows }, model);
    }
    if (dataset && model) {return datasetSeriesFor(visual, dataset, model);}
    return groupedSeriesFor(visual, Object.fromEntries(Object.values(visual.data_roles).map((ref) => [
      ref, scalarOrSeries(ref, visual.kind),
    ])));
  } catch (error) {
    if (!isLocalEvaluationError(error)) {throw error;}
    return Object.fromEntries(Object.values(visual.data_roles).map((ref) => [ref, isScalarVisual(visual.kind) ? null : []]));
  }
}

function filterApplies(filter: Filter, visualId: string, pageId?: string): boolean {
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

function filterOperands(filter: Filter, dataset: LocalDataset, model: SemanticModel): Scalar[] {
  const op = filter.operator;
  const values = filter.values ?? [];
  const arity = FILTER_ARITY[op];
  if (filter.target.kind !== 'field_ref'
    || (arity === 'many' ? values.length < 1 : values.length !== arity)) {
    throw new LocalEvaluationError(`operador/operandos de filtro no soportados: ${op}`);
  }
  const fieldType = dataset.columns.find((column) => column.name === filter.target.name)?.data_type
    ?? model.entities.find((entity) => entity.name === dataset.name)?.fields
      .find((field) => field.name === filter.target.name)?.data_type
    ?? filter.target.data_type;
  return values.map((value) => {
    if (fieldType === 'date' && value !== null) {
      if (typeof value !== 'string' || !/^\d{4}-\d{2}-\d{2}$/.test(value) || value.startsWith('0000')) {
        throw new LocalEvaluationError('operando de fecha no canónico');
      }
      const parsed = new Date(`${value}T00:00:00.000Z`);
      if (!Number.isFinite(parsed.getTime()) || parsed.toISOString().slice(0, 10) !== value) {
        throw new LocalEvaluationError('operando de fecha inexistente');
      }
    }
    if (value === null || typeof value === 'string' || typeof value === 'boolean'
      || (typeof value === 'number' && Number.isFinite(value))) {return value;}
    throw new LocalEvaluationError('operando de filtro no escalar');
  });
}

function assertRowFilterExpression(
  expression: Expression,
  dataset: LocalDataset,
  model: SemanticModel,
  active = new Set<string>(),
): void {
  if (expression.kind === 'agg') {throw new LocalEvaluationError('filtro agregado sin contrato de grain');}
  let dependency: Expression | null | undefined;
  const key = `${expression.kind}:${expression.name}`;
  if (expression.kind === 'measure_ref') {
    dependency = model.metrics.find((metric) => metric.name === expression.name)?.expression;
  } else if (expression.kind === 'field_ref'
    && (!expression.entity || expression.entity === dataset.name)
    && !dataset.columns.some((column) => column.name === expression.name)) {
    dependency = model.entities.find((entity) => entity.name === dataset.name)?.fields
      .find((field) => field.name === expression.name)?.expression;
  }
  if (dependency) {
    if (active.has(key)) {throw new LocalEvaluationError('ciclo en filtro de columna calculada');}
    assertRowFilterExpression(dependency, dataset, model, new Set([...active, key]));
  }
  for (const child of expression.children ?? []) {assertRowFilterExpression(child, dataset, model, active);}
}

function filterOrder(left: Scalar, right: Scalar): number | null {
  if (typeof left !== typeof right || left === null || right === null) {return null;}
  if (typeof left === 'number' && typeof right === 'number') {return left - right;}
  if (typeof left === 'string' && typeof right === 'string') {
    if (/[\uD800-\uDFFF]/.test(left) || /[\uD800-\uDFFF]/.test(right)) {
      throw new LocalEvaluationError('orden de texto fuera del subconjunto local BMP');
    }
    return left < right ? -1 : left > right ? 1 : 0;
  }
  return null;
}

function filterCasefold(value: Scalar): string {
  if (typeof value !== 'string' || /[^\u0000-\u00FF]/.test(value)) {
    throw new LocalEvaluationError('filtro de texto fuera del subconjunto local Latin-1');
  }
  return value.toLowerCase().replaceAll('ß', 'ss').replaceAll('µ', 'μ');
}

function filterMatches(filter: Filter, values: readonly Scalar[], value: Scalar): boolean {
  const op = filter.operator;
  if (op === 'is_null') {return value === null;}
  if (op === 'is_not_null') {return value !== null;}
  if (op === 'eq') {return value === values[0];}
  if (op === 'ne') {return value !== values[0];}
  if (op === 'in') {return values.includes(value);}
  if (op === 'not_in') {return !values.includes(value);}
  if (value === null) {return false;}
  if (op === 'contains' || op === 'not_contains' || op === 'starts_with' || op === 'ends_with') {
    const source = filterCasefold(value);
    const pattern = filterCasefold(values[0]);
    return op === 'contains' ? source.includes(pattern)
      : op === 'not_contains' ? !source.includes(pattern)
      : op === 'starts_with' ? source.startsWith(pattern) : source.endsWith(pattern);
  }
  const order = filterOrder(value, values[0]);
  if (order === null) {return false;}
  if (op === 'between') {
    const upper = filterOrder(value, values[1]);
    return order >= 0 && upper !== null && upper <= 0;
  }
  return op === 'gt' ? order > 0 : op === 'gte' ? order >= 0 : op === 'lt' ? order < 0 : order <= 0;
}

function groupedSeriesFor(
  visual: VisualLayoutSpec,
  base: Record<string, Scalar | readonly Scalar[]>,
): Record<string, Scalar | readonly Scalar[]> {
  const roles = Object.values(visual.data_roles);

  if (visual.kind === 'heatmap') {return base;}
  const categoryRef = roles.find((ref) => ref.startsWith('field:'));
  if (isScalarVisual(visual.kind) || !categoryRef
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

type LocalRow = Record<string, Scalar>;

function datasetSeriesFor(
  visual: VisualLayoutSpec,
  dataset: LocalDataset,
  model: SemanticModel,
): Record<string, Scalar | readonly Scalar[]> {
  const roles = Object.values(visual.data_roles);
  const scalarVisual = isScalarVisual(visual.kind);
  const results: Record<string, Scalar | readonly Scalar[]> = {};

  for (const ref of roles) {
    if (ref.startsWith('field:')) {
      const values = fieldValues(ref.slice('field:'.length), dataset, model);
      results[ref] = scalarVisual ? (values[0] ?? null) : values;
    }
  }

  const categoryRef = roles.find((ref) => ref.startsWith('field:'));
  if (scalarVisual || visual.kind === 'heatmap' || !categoryRef
    || !roles.some((ref) => ref.startsWith('measure:'))) {
    for (const ref of roles) {
      if (!ref.startsWith('measure:')) {continue;}
      if (scalarVisual) {
        const outcome = evaluateMeasure(ref, dataset.rows, dataset, model);
        results[ref] = outcome.ok ? outcome.value : null;
        continue;
      }
      const series: Scalar[] = [];
      let supported = true;
      for (const row of dataset.rows) {
        const outcome = evaluateMeasure(ref, [row], dataset, model);
        if (!outcome.ok) {supported = false; break;}
        series.push(outcome.value);
      }
      results[ref] = supported ? series : [];
    }
    return results;
  }

  const seriesRef = roles.find((ref) => ref.startsWith('field:') && ref !== categoryRef);
  const categories = results[categoryRef];
  if (!Array.isArray(categories)) {return results;}
  const seriesColumn = seriesRef ? results[seriesRef] : undefined;
  const groups = rowGroups(categories, dataset.rows, Array.isArray(seriesColumn) ? seriesColumn : undefined);

  results[categoryRef] = groups.map((group) => group.category);
  if (seriesRef && Array.isArray(seriesColumn)) {
    results[seriesRef] = groups.map((group) => group.series);
  }
  for (const ref of roles) {
    if (!ref.startsWith('measure:')) {continue;}
    const series: Scalar[] = [];
    let supported = true;
    for (const group of groups) {
      const outcome = evaluateMeasure(ref, group.rows, dataset, model);
      if (!outcome.ok) {supported = false; break;}
      series.push(outcome.value);
    }
    results[ref] = supported ? series : [];
  }
  if (!seriesRef || !Array.isArray(seriesColumn)) {
    for (const ref of roles) {
      if (!ref.startsWith('field:') || ref === categoryRef) {continue;}
      const values = results[ref];
      results[ref] = Array.isArray(values)
        ? groups.map((group) => values[group.firstIndex] ?? null) : values;
    }
  }
  return results;
}

interface RowGroup {
  category: Scalar;
  series: Scalar;
  firstIndex: number;
  rows: LocalRow[];
}

function rowGroups(
  categories: readonly Scalar[],
  rows: readonly LocalRow[],
  seriesColumn?: readonly Scalar[],
): RowGroup[] {
  const byCategory = new Map<Scalar, Map<Scalar, RowGroup>>();
  const groups: RowGroup[] = [];
  for (let index = 0; index < categories.length; index += 1) {
    const category = categories[index];
    const series = seriesColumn?.[index] ?? null;
    let bySeries = byCategory.get(category);
    if (!bySeries) {
      bySeries = new Map();
      byCategory.set(category, bySeries);
    }
    let group = bySeries.get(series);
    if (!group) {
      group = { category, firstIndex: index, rows: [], series };
      bySeries.set(series, group);
      groups.push(group);
    }
    group.rows.push(rows[index]!);
  }
  return groups;
}

function evaluateMeasure(
  ref: string,
  rows: readonly LocalRow[],
  dataset: LocalDataset,
  model: SemanticModel,
): { ok: true; value: Scalar } | { ok: false } {
  const metricName = ref.slice('measure:'.length);
  const metric = model.metrics.find((candidate) => candidate.name === metricName);
  if (!metric || (metric.entity && metric.entity !== dataset.name)) {return { ok: false };}
  try {
    const value = evaluateExpression(metric.expression, rows, {
      activeMetrics: new Set([metricName]),
      source: { dataset, model },
    });
    return { ok: true, value };
  } catch (error) {
    if (isLocalEvaluationError(error)) {return { ok: false };}
    throw error;
  }
}

function isScalarVisual(kind: string): boolean {
  return kind === 'card' || kind === 'kpi' || kind === 'gauge';
}

function fieldValues(name: string, dataset: LocalDataset, model: SemanticModel): Scalar[] {
  try {
    return evaluateFieldColumn(name, { dataset, model });
  } catch (error) {
    if (isLocalEvaluationError(error)) {return [];}
    throw error;
  }
}

function scalarOrSeries(ref: string, kind: string) {
  const sample = samples[ref];
  if (sample === undefined) {return isScalarVisual(kind) ? null : [];}
  if (!isScalarVisual(kind)) {return sample;}
  if (!Array.isArray(sample)) {return sample;}
  return sample.reduce<number>((total, value) => (
    total + (typeof value === 'number' ? value : 0)
  ), 0);
}
