import type { AllowlistedQueryPredicate, FilterOperator } from '../interactions/types';
import { validateInteractionValues } from '../interactions/types';
import type { QueryResults, Row, VisualSpec } from './types';

export function queryEndpointForRuntime(runtimeEndpoint: string): string {
  return runtimeEndpoint.replace(/\/runtime(?:[?#].*)?$/, '/queries');
}

export function resultsFromDataset(visual: VisualSpec, rows: readonly Row[]): QueryResults {
  const resolved: QueryResults = {};
  const isText = visual.kind === 'text_box';
  const scalar = visual.kind === 'card' || visual.kind === 'kpi' || (isText && rows.length <= 1);
  for (const reference of Object.values(visual.data_roles ?? {})) {
    const separator = reference.indexOf(':');
    if (separator === -1 || separator === reference.length - 1 || Object.hasOwn(resolved, reference)) {continue;}
    const name = reference.slice(separator + 1);
    if (isText && rows.length === 1 && !Object.hasOwn(rows[0], name)) {continue;}
    resolved[reference] = scalar ? (rows[0]?.[name] ?? null) : rows.map((row) => row[name] ?? null);
  }
  return resolved;
}

const QUERY_OPERATOR: Partial<Record<FilterOperator, string>> = {
  between: 'between',
  is_not_null: 'is_not_null',
  relative_date: 'relative_date',
  contains: 'contains',
  ends_with: 'ends_with',
  equals: 'eq',
  greater_than: 'gt',
  greater_than_or_equals: 'gte',
  in: 'in',
  less_than: 'lt',
  less_than_or_equals: 'lte',
  not_contains: 'not_contains',
  not_ends_with: 'not_ends_with',
  not_equals: 'ne',
  not_in: 'not_in',
  not_starts_with: 'not_starts_with',
  starts_with: 'starts_with',
};

interface QueryFieldRef {
  readonly kind?: string;
  readonly name?: string;
  readonly entity?: string;
}

interface QueryFilterItem {
  readonly expression?: QueryFieldRef;
  readonly op?: string;
  readonly values?: readonly unknown[];
}

function fieldPredicateKey(value: QueryFilterItem): string | undefined {
  if (!(value instanceof Object) || !('op' in value) || !Array.isArray(value.values)) {return;}
  const expr = value.expression;
  if (!(expr instanceof Object) || expr.kind !== 'field_ref' || !('name' in expr) || !expr.entity) {return;}
  return JSON.stringify([expr.entity, expr.name, value.op, value.values]);
}

export function queryBody(
  visual: VisualSpec,
  predicates: readonly AllowlistedQueryPredicate[],
): string {
  if (!visual.query) {throw new Error(`visual ${visual.name} has no executable query`);}
  const filters = Array.isArray(visual.query.filters) ? [...visual.query.filters] : [];
  const seen = new Set(predicates.length ? filters.map(fieldPredicateKey) : []);
  for (const predicate of predicates) {
    const op = QUERY_OPERATOR[predicate.operator];
    if (!op) {throw new Error(`filter operator is not executable: ${predicate.operator}`);}
    validateInteractionValues(predicate.operator, predicate.values);
    const filter = {
      expression: { kind: 'field_ref', name: predicate.field, entity: predicate.entity },
      op,
      values: predicate.values,
    };
    const key = fieldPredicateKey(filter);
    if (key && seen.has(key)) {continue;}
    if (key) {seen.add(key);}
    filters.push(filter);
  }
  return JSON.stringify({ ...visual.query, filters });
}
