import { RUNTIME_RESULTS_SCHEMA_VERSION } from '../runtime/types';
import type { RuntimeResults, Scalar } from '../runtime/types';
import { evaluateExpression, evaluateFieldColumn } from './modeling/evaluate';
import { isLocalEvaluationError, LocalEvaluationError } from './modeling/localEvaluationError';
import { emptySeriesFor, filterApplies, isScalarVisual, keepsSourceRows, sampleSeriesFor, sortedSeries } from './samplePreview';
import type { LocalDataset } from './dataset';
import type { Expression, Filter, SemanticFilterOperator, SemanticModel, VisualLayoutSpec } from './types';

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

export function previewResultsFor(
  visuals: VisualLayoutSpec[],
  dataset?: LocalDataset | null,
  model?: SemanticModel | null,
  pageId?: string,
): RuntimeResults {
  let previous: { filters: Filter[]; data: LocalDataset } | undefined;
  function series(visual: VisualLayoutSpec) {
    if (!dataset || !model) {return sampleSeriesFor(visual, model, pageId);}
    try {
      const filters = model.filters.filter((filter) => filterApplies(filter, visual.id, pageId));
      if (filters.length === 0) {return datasetSeriesFor(visual, dataset, model);}
      if (!previous || previous.filters.length !== filters.length
        || filters.some((filter, index) => filter !== previous?.filters[index])) {
        previous = { filters, data: filteredDataset(filters, dataset, model) };
      }
      return datasetSeriesFor(visual, previous.data, model);
    } catch (error) {
      if (!isLocalEvaluationError(error)) {throw error;}
      return emptySeriesFor(visual);
    }
  }

  return {
    schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
    visuals: Object.fromEntries(visuals.map((visual) => [visual.name, sortedSeries(visual, series(visual))])),
  };
}

function filteredDataset(filters: Filter[], dataset: LocalDataset, model: SemanticModel): LocalDataset {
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
  return { ...dataset, rows };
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

type LocalRow = Record<string, Scalar>;

function datasetSeriesFor(
  visual: VisualLayoutSpec,
  dataset: LocalDataset,
  model: SemanticModel,
): Record<string, Scalar | readonly Scalar[]> {
  const roles = [...new Set(Object.values(visual.data_roles))];
  const scalarVisual = isScalarVisual(visual);
  const results: Record<string, Scalar | readonly Scalar[]> = {};

  const fields = roles.filter((ref) => ref.startsWith('field:'));
  const columns = fields.map((ref) => fieldValues(ref.slice('field:'.length), dataset, model));
  if (scalarVisual || keepsSourceRows(visual) || !fields.length
    || !roles.some((ref) => ref.startsWith('measure:'))) {
    for (const [index, ref] of fields.entries()) {
      results[ref] = scalarVisual ? (columns[index][0] ?? null) : columns[index];
    }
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

  const groups = rowGroups(columns, dataset.rows);
  for (const [index, ref] of fields.entries()) {
    results[ref] = groups.map((group) => columns[index][group.firstIndex] ?? null);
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
  return results;
}

interface RowGroup {
  firstIndex: number;
  rows: LocalRow[];
}

interface GroupNode {
  children?: Map<Scalar, GroupNode>;
  group?: RowGroup;
}

function rowGroups(
  columns: readonly (readonly Scalar[])[],
  rows: readonly LocalRow[],
): RowGroup[] {
  const root: GroupNode = {};
  const groups: RowGroup[] = [];
  if (columns.some((column) => column.length !== rows.length)) {return groups;}
  for (const [index, row] of rows.entries()) {
    let node = root;
    for (const column of columns) {
      node.children ??= new Map();
      const key = column[index];
      let child = node.children.get(key);
      if (!child) {
        child = {};
        node.children.set(key, child);
      }
      node = child;
    }
    if (!node.group) {
      node.group = { firstIndex: index, rows: [] };
      groups.push(node.group);
    }
    node.group.rows.push(row);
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

function fieldValues(name: string, dataset: LocalDataset, model: SemanticModel): Scalar[] {
  try {
    const entity = model.entities.find((candidate) => candidate.name === dataset.name);
    const field = entity?.fields.find((candidate) => `${entity.name}.${candidate.name}` === name);
    return evaluateFieldColumn(field?.name ?? name, { dataset, model });
  } catch (error) {
    if (isLocalEvaluationError(error)) {return [];}
    throw error;
  }
}
