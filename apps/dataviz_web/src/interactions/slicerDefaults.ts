import { validateInteractionValues } from './types';
import type { FilterCondition, FilterOperator } from './types';
import type { RenderPlan, Scalar, VisualSpec } from '../runtime/types';

export interface SlicerDefault {
  readonly field: string;
  readonly operator: FilterOperator;
  readonly saved: readonly string[];
  readonly slicer: string;
  readonly targets: readonly string[];
  readonly values: readonly Scalar[];
}

interface QueryExpression {
  readonly children?: unknown;
  readonly entity?: unknown;
  readonly kind?: unknown;
  readonly name?: unknown;
  readonly op?: unknown;
  readonly value?: unknown;
}

const SELECTION_OPERATORS = {
  between: 'between',
  eq: 'equals',
  gt: 'greater_than',
  gte: 'greater_than_or_equals',
  in: 'in',
  lt: 'less_than',
  lte: 'less_than_or_equals',
  ne: 'not_equals',
  not_in: 'not_in',
  relative_date: 'relative_date',
} as const satisfies Record<string, FilterOperator>;

type SelectionOp = keyof typeof SELECTION_OPERATORS;

interface QueryFilter {
  readonly expression: QueryExpression;
  readonly op: SelectionOp;
  readonly values: readonly Scalar[];
}

const QUERY_OPERATORS = new Map<FilterOperator, string>(Object.entries(SELECTION_OPERATORS).map(([op, operator]) => [operator, op]));
const VALUE_COUNTS: Partial<Record<SelectionOp, number>> = { between: 2, relative_date: 4 };
const LIST_OPERATORS = new Set<SelectionOp>(['in', 'not_in']);

const isObject = (value: unknown): value is object => typeof value === 'object' && value !== null;

const isScalar = (value: unknown): value is Scalar => value === null || ['boolean', 'number', 'string'].includes(typeof value);

function queryFilters(visual: VisualSpec): readonly unknown[] {
  const filters = visual.query?.filters;
  return Array.isArray(filters) ? filters : [];
}

function isSelectionFilter(filter: unknown): filter is QueryFilter {
  if (!isObject(filter) || !('expression' in filter) || !isObject(filter.expression)
    || !('op' in filter) || typeof filter.op !== 'string' || !Object.hasOwn(SELECTION_OPERATORS, filter.op)
    || !('values' in filter) || !Array.isArray(filter.values) || !filter.values.every(isScalar)) {return false;}
  const op = filter.op as SelectionOp;
  if (LIST_OPERATORS.has(op) ? filter.values.length === 0 : filter.values.length !== (VALUE_COUNTS[op] ?? 1)) {return false;}
  try {
    validateInteractionValues(SELECTION_OPERATORS[op], filter.values);
    return true;
  } catch {
    return false;
  }
}

const signature = (filter: QueryFilter): string => JSON.stringify([filter.op, filter.values]);

const children = (expression: QueryExpression): QueryExpression[] => (
  Array.isArray(expression.children) ? expression.children.filter(isObject) : []
);

function sameExpression(left: QueryExpression, right: QueryExpression): boolean {
  const leftChildren = children(left);
  const rightChildren = children(right);
  return left.kind === right.kind && left.name === right.name && (left.op || '') === (right.op || '')
    && (left.value ?? null) === (right.value ?? null)
    && (!left.entity || !right.entity || left.entity === right.entity)
    && leftChildren.length === rightChildren.length
    && leftChildren.every((child, index) => sameExpression(child, rightChildren[index]));
}

function filtersField(filter: QueryFilter, field: string, source: QueryExpression | undefined): boolean {
  const { entity, kind, name } = filter.expression;
  return (kind === 'field_ref' && name === field && (!entity || !source?.entity || entity === source.entity))
    || (source !== undefined && sameExpression(filter.expression, source));
}

function fieldFilters(visual: VisualSpec, field: string, source: QueryExpression | undefined): QueryFilter[] {
  return queryFilters(visual).filter((filter): filter is QueryFilter => isSelectionFilter(filter) && filtersField(filter, field, source));
}

function entities(expression: QueryExpression): string[] {
  const own = typeof expression.entity === 'string' && expression.entity ? [expression.entity] : [];
  return [...own, ...children(expression).flatMap(entities)];
}

export function querySources(visual: VisualSpec): string[] {
  const { facts, from_datasource: source } = visual.query ?? {};
  return (Array.isArray(facts) ? facts : [source ?? '']).map(String);
}

function queriedTables(visual: VisualSpec): string[] {
  const select = visual.query?.select;
  const selected = (Array.isArray(select) ? select : []).flatMap((item: unknown) => (
    isObject(item) && 'expression' in item && isObject(item.expression) ? entities(item.expression) : []
  ));
  return [...querySources(visual), ...selected];
}

function slicerField(visual: VisualSpec): string | undefined {
  const ref = visual.kind === 'slicer' ? visual.data_roles?.filter_target ?? visual.data_roles?.value : undefined;
  return ref?.startsWith('field:') ? ref.slice('field:'.length) : undefined;
}

function slicerExpression(visual: VisualSpec, field: string): QueryExpression | undefined {
  const select = visual.query?.select;
  const item: unknown = Array.isArray(select) ? select.find((entry) => isObject(entry) && 'alias' in entry && entry.alias === field) : undefined;
  return isObject(item) && 'expression' in item && isObject(item.expression) ? item.expression : undefined;
}

const MIDNIGHT_DAY = /^(?<day>\d{4}-\d{2}-\d{2})(?:T00:00:00(?:\.0+)?Z?)?$/;

function dayBefore(value: Scalar): string | undefined {
  const day = MIDNIGHT_DAY.exec(String(value))?.groups?.day;
  const time = day ? Date.parse(`${day}T00:00:00Z`) : NaN;
  return Number.isNaN(time) ? undefined : new Date(time - 86_400_000).toISOString().slice(0, 10);
}

function selectionValues(selection: readonly QueryFilter[]): Scalar[] {
  return selection.flatMap(({ op, values }) => (selection.length > 1 && op === 'lt' ? values.map((value) => dayBefore(value) ?? value) : values));
}

function wholeDays(lower: QueryFilter, upper: QueryFilter): boolean {
  const [first] = lower.values;
  const last = dayBefore(upper.values[0]);
  return last !== undefined && dayBefore(first) !== undefined && String(first).slice(0, 10) <= last;
}

function savedSelection(shared: readonly QueryFilter[], declared: readonly string[]): readonly QueryFilter[] | undefined {
  const lower = shared.filter(({ op }) => op === 'gte');
  const upper = shared.filter(({ op }) => op === 'lte' || op === 'lt');
  const range = lower.length === 1 && upper.length === 1 && (upper[0].op === 'lte' || wholeDays(lower[0], upper[0]))
    ? [lower[0], upper[0]] : undefined;
  if (!declared.length) {
    if (shared.length === 1) {return shared;}
    return shared.length === 2 ? range : undefined;
  }
  const matching = [...shared.map((filter) => [filter]), ...(range ? [range] : [])]
    .filter((group) => declared.every((values) => values === JSON.stringify(group.flatMap((filter) => filter.values))));
  return matching.length === 1 ? matching[0] : undefined;
}

export function slicerDefaults(plan: RenderPlan): SlicerDefault[] {
  return plan.visuals.flatMap((slicer): SlicerDefault[] => {
    const field = slicerField(slicer);
    if (!field || slicer.data_roles?.value?.startsWith('parameter:')) {return [];}
    const source = slicerExpression(slicer, field);
    const rules = (plan.interactions ?? []).filter((rule) => rule.kind === 'filter' && rule.source === slicer.name);
    const linked = new Set(rules.map((rule) => rule.target));
    const page = slicer.page || 'Overview';
    const targets = plan.visuals.filter((visual) => visual.query && visual.name !== slicer.name && visual.kind !== 'slicer'
      && (linked.size ? linked.has(visual.name) : (visual.page || 'Overview') === page));
    const filtered = targets.filter((visual) => fieldFilters(visual, field, source).length > 0);
    if (filtered.length === 0) {return [];}
    const own = new Set(fieldFilters(slicer, field, source).map(signature));
    const [first, ...others] = filtered.map((visual) => fieldFilters(visual, field, source));
    const shared = [...new Map(first.map((filter) => [signature(filter), filter])).values()]
      .filter((filter) => !own.has(signature(filter))
        && others.every((list) => list.some((other) => signature(other) === signature(filter))));
    const declared = rules.flatMap((rule) => (rule.values?.length ? [JSON.stringify(rule.values)] : []));
    const selection = savedSelection(shared, declared);
    if (!selection) {return [];}
    if (!declared.length) {
      const reached = new Set(filtered.flatMap(querySources));
      const slicerTables = new Set([...querySources(slicer), ...(source ? entities(source) : [])]);
      const missing = targets.filter((visual) => !filtered.includes(visual));
      if (missing.some((visual) => querySources(visual).some((table) => reached.has(table))
        || queriedTables(visual).some((table) => table && slicerTables.has(table)))) {return [];}
    }
    return [{
      field,
      operator: selection.length > 1 ? 'between' : SELECTION_OPERATORS[selection[0].op],
      saved: selection.map(signature),
      slicer: slicer.name,
      targets: filtered.map(({ name }) => name),
      values: selectionValues(selection),
    }];
  });
}

export function applySlicers(
  visual: VisualSpec,
  plan: RenderPlan,
  defaults: readonly SlicerDefault[],
  activeFilter: (slicer: string, page: string) => FilterCondition | null | undefined,
): { readonly query: VisualSpec['query']; readonly handled: ReadonlySet<string> } {
  const handled = new Set<string>();
  const replacements = new Map<unknown, unknown[]>();
  for (const entry of defaults) {
    if (!entry.targets.includes(visual.name)) {continue;}
    const slicer = plan.visuals.find(({ name }) => name === entry.slicer);
    const source = slicer && slicerExpression(slicer, entry.field);
    const active = activeFilter(entry.slicer, slicer?.page || 'Overview');
    if (active === undefined) {continue;}
    const owned = fieldFilters(visual, entry.field, source).filter((filter) => entry.saved.includes(signature(filter)));
    const op = active && QUERY_OPERATORS.get(active.operator);
    if (owned.length === 0 || (active && !op)) {continue;}
    handled.add(entry.slicer);
    if (active?.operator === entry.operator && JSON.stringify(active.values) === JSON.stringify(entry.values)) {continue;}
    for (const filter of owned) {replacements.set(filter, replacements.get(filter) ?? []);}
    if (active && op) {replacements.get(owned[0])?.push({ ...owned[0], op, values: [...active.values ?? []] });}
  }
  const filters = queryFilters(visual).flatMap((filter) => replacements.get(filter) ?? [filter]);
  return { handled, query: handled.size ? { ...visual.query, filters } : visual.query };
}
