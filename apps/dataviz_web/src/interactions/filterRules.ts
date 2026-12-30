import { validateInteractionValues } from './types';
import type { AllowlistedQueryPredicate, FilterCondition, FilterOperator } from './types';

export const QUERY_OPERATORS: Partial<Record<FilterOperator, string>> = {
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

export function filterTarget(filter: Pick<FilterCondition, 'target_entity' | 'target_field'>): Pick<AllowlistedQueryPredicate, 'entity' | 'field'> {
  const field = filter.target_field;
  if (filter.target_entity) {
    const entity = filter.target_entity;
    return { entity, field: field.startsWith(`${entity}.`) ? field.slice(entity.length + 1) : field };
  }
  const dot = field.indexOf('.');
  if (dot === -1) {return { field };}
  if (!dot || dot !== field.lastIndexOf('.') || dot === field.length - 1) {
    throw new Error('Ambiguous qualified filter target');
  }
  return { entity: field.slice(0, dot), field: field.slice(dot + 1) };
}

export function validateField(field: string): void {
  if (!field || typeof field !== 'string') {
    throw new Error('Field name must be a non-empty string');
  }
}

export function validateFilter(filter: FilterCondition): void {
  validateField(filter.target_field);
  if (!Object.hasOwn(QUERY_OPERATORS, filter.operator)) {
    throw new Error(`Filter operator '${filter.operator}' is not allowed`);
  }
  validateInteractionValues(filter.operator, filter.values);
  if (!filterTarget(filter).field) {throw new Error('Filter field is required');}
}

export function usableFilter(filter: FilterCondition): boolean {
  try {validateFilter(filter);} catch {return false;}
  return filter.values === undefined || Array.isArray(filter.values);
}
