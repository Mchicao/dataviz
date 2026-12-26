import type { CsvColumn } from './api';

export const types = ['string', 'int64', 'decimal', 'date', 'boolean'] as const;
export const filters = ['eq', 'ne', 'contains', 'gt', 'gte', 'lt', 'lte', 'is_null', 'not_null'] as const;
export const arithmetic = ['add', 'subtract', 'multiply', 'divide'] as const;
export type Step =
  | { op: 'rename'; column: string; to: string }
  | { op: 'remove' | 'select' | 'deduplicate'; columns: string[] }
  | { op: 'filter'; column: string; operator: typeof filters[number]; value?: string }
  | { op: 'replace'; column: string; from: string; to: string }
  | { op: 'split'; column: string; delimiter: string; into: string[] }
  | { op: 'combine'; columns: string[]; delimiter: string; to: string }
  | { op: 'change_type'; column: string; physical_type: CsvColumn['physical_type']; nullable?: boolean; precision?: number; scale?: number }
  | { op: 'trim'; column: string }
  | { op: 'skip'; count: number }
  | { op: 'append'; table: string }
  | { op: 'join'; table: string; left_on: string; right_on: string; how: 'inner' | 'left' }
  | { op: 'unpivot'; columns: string[]; attribute: string; value: string }
  | { op: 'pivot'; column: string; values_from: string }
  | { op: 'calculate'; left: string; right: string; operator: typeof arithmetic[number]; to: string }
  | { op: 'sort'; column: string; descending?: boolean };

export interface Preparation { csv_text: string; tables: Record<string, string>; steps: Step[] }
export interface Sample {
  schema: (CsvColumn & { suggested_type?: Pick<CsvColumn, 'physical_type' | 'precision' | 'scale'> })[];
  row_count: number;
  rows: Record<string, string | null>[];
  next_offset: number | null;
}

const record = (value: unknown): value is Record<string, unknown> => typeof value === 'object' && value !== null && !Array.isArray(value);
const isType = (value: unknown) => types.some((type) => type === value);
const optionalInteger = (value: unknown) => value === undefined || Number.isSafeInteger(value);

export function validSample(body: unknown, offset: number, limit: number): body is Sample {
  if (!record(body) || !Number.isSafeInteger(body.row_count) || Number(body.row_count) < offset
    || !Array.isArray(body.schema) || !body.schema.length || !body.schema.every((field: unknown) => record(field)
      && typeof field.name === 'string' && isType(field.physical_type) && typeof field.nullable === 'boolean'
      && optionalInteger(field.precision) && optionalInteger(field.scale)
      && (field.suggested_type === undefined || (record(field.suggested_type) && isType(field.suggested_type.physical_type)
        && optionalInteger(field.suggested_type.precision) && optionalInteger(field.suggested_type.scale))))
    || !Array.isArray(body.rows) || body.rows.length > limit || offset + body.rows.length > Number(body.row_count)) { return false; }
  const columns = body.schema.map((field: { name: string }) => field.name);
  const end = offset + body.rows.length;
  return new Set(columns).size === columns.length && body.rows.every((row: unknown) => record(row)
    && columns.every((name) => Object.hasOwn(row, name) && (row[name] === null || typeof row[name] === 'string')))
    && (end === body.row_count ? body.next_offset === null : end > offset && body.next_offset === end);
}

export function validStep(step: unknown): step is Step {
  if (!record(step)) { return false; }
  const only = (...keys: string[]) => Object.keys(step).every((key) => key === 'op' || keys.includes(key));
  const strings = (...keys: string[]) => keys.every((key) => typeof step[key] === 'string');
  const list = (value: unknown) => Array.isArray(value) && value.length > 0 && value.every((item: unknown) => typeof item === 'string');
  switch (step.op) {
    case 'remove': case 'select': case 'deduplicate': { return only('columns') && list(step.columns); }
    case 'rename': { return only('column', 'to') && strings('column', 'to'); }
    case 'filter': {
      return only('column', 'operator', 'value') && strings('column') && filters.some((item) => step.operator === item)
        && (step.value === undefined ? step.operator === 'is_null' || step.operator === 'not_null' : strings('value'));
    }
    case 'replace': { return only('column', 'from', 'to') && strings('column', 'from', 'to'); }
    case 'split': { return only('column', 'delimiter', 'into') && strings('column', 'delimiter') && list(step.into); }
    case 'combine': { return only('columns', 'delimiter', 'to') && list(step.columns) && strings('delimiter', 'to'); }
    case 'change_type': {
      return only('column', 'physical_type', 'nullable', 'precision', 'scale') && strings('column') && isType(step.physical_type)
        && optionalInteger(step.precision) && optionalInteger(step.scale) && (step.nullable === undefined || typeof step.nullable === 'boolean');
    }
    case 'trim': { return only('column') && strings('column'); }
    case 'skip': { return only('count') && Number.isSafeInteger(step.count) && Number(step.count) >= 0; }
    case 'append': { return only('table') && strings('table'); }
    case 'join': {
      return only('table', 'left_on', 'right_on', 'how') && strings('table', 'left_on', 'right_on') && (step.how === 'inner' || step.how === 'left');
    }
    case 'unpivot': { return only('columns', 'attribute', 'value') && list(step.columns) && strings('attribute', 'value'); }
    case 'pivot': { return only('column', 'values_from') && strings('column', 'values_from'); }
    case 'calculate': {
      return only('left', 'right', 'operator', 'to') && strings('left', 'right', 'to') && arithmetic.some((item) => step.operator === item);
    }
    case 'sort': { return only('column', 'descending') && strings('column') && (step.descending === undefined || typeof step.descending === 'boolean'); }
    default: { return false; }
  }
}

const STEP_REASONS: Record<string, [string, string]> = {
  unknown_column: ['La columna no existe en este punto de la receta.', 'The column does not exist at this point of the recipe.'],
  duplicate_column: ['Ya existe una columna con ese nombre.', 'A column with that name already exists.'],
  invalid_column_name: ['El nombre de la columna no es válido.', 'The column name is not valid.'],
  unknown_table: ['La tabla indicada no está disponible.', 'The table is not available.'],
  invalid_step: ['Falta un dato del paso o tiene un valor no válido.', 'A setting of the step is missing or not valid.'],
  type_mismatch: ['El paso no admite el tipo de esta columna.', 'The step does not support the type of this column.'],
  invalid_filter_value: ['El valor del filtro no corresponde al tipo de la columna.', 'The filter value does not match the column type.'],
  conversion_failed: ['Hay valores que no se pueden convertir al tipo elegido. Las fechas deben ser AAAA-MM-DD.', 'Some values cannot be converted to the chosen type. Dates must be YYYY-MM-DD.'],
  null_violation: ['La columna tiene valores vacíos y el paso no los admite.', 'The column has empty values and the step does not allow them.'],
  arithmetic_overflow: ['Un resultado supera el rango numérico admitido.', 'A result exceeds the supported numeric range.'],
  pivot_conflict: ['Hay más de un valor para la misma celda de la tabla dinámica.', 'There is more than one value for the same pivot cell.'],
};

export function stepReason(code: string, locale: 'es' | 'en'): string {
  const reason = Object.hasOwn(STEP_REASONS, code) ? STEP_REASONS[code] : undefined;
  return reason ? reason[locale === 'es' ? 0 : 1] : code;
}
