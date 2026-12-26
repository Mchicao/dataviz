import type { Scalar } from '../../runtime/types';

type Operand = Exclude<Scalar, null>;

export const ENCODED_OPTION_PREFIX = 'dv:';
const SAVED_SELECTION_PREFIX = 'dv:saved:';

export function slicerOptionId(value: Exclude<Scalar, null>): string {
  if (typeof value === 'string' && value && !value.startsWith(ENCODED_OPTION_PREFIX)) {return value;}
  return `${ENCODED_OPTION_PREFIX}${JSON.stringify(value)}`;
}

export function slicerValuesId(values: readonly Exclude<Scalar, null>[]): string {
  return values.length === 1 ? slicerOptionId(values[0]) : `${ENCODED_OPTION_PREFIX}${JSON.stringify(values)}`;
}

interface SavedSelection {
  readonly label: string;
  readonly range?: readonly [string, string];
}

export function slicerSavedId(label: string, range?: readonly [string, string]): string {
  return `${SAVED_SELECTION_PREFIX}${JSON.stringify({ label, range })}`;
}

function parsed(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

export function savedSelection(id: string): SavedSelection | undefined {
  if (!id.startsWith(SAVED_SELECTION_PREFIX)) {return undefined;}
  const saved = parsed(id.slice(SAVED_SELECTION_PREFIX.length)) as Partial<SavedSelection> | null | undefined;
  if (typeof saved?.label !== 'string') {return undefined;}
  const { label, range } = saved;
  if (range === undefined) {return { label };}
  return Array.isArray(range) && range.length === 2 && range.every((bound) => typeof bound === 'string') ? { label, range } : undefined;
}

export function encodedOperands(id: string): Operand[] {
  if (!id) {return [];}
  if (!id.startsWith(ENCODED_OPTION_PREFIX)) {return [id];}
  const values = parsed(id.slice(ENCODED_OPTION_PREFIX.length));
  const operands = Array.isArray(values) ? values : [values];
  return operands.every((value): value is Operand => ['string', 'number', 'boolean'].includes(typeof value)) ? operands : [];
}

export const readableSelection = (id: string): string => (savedSelection(id) || encodedOperands(id).length > 0 ? id : '');
