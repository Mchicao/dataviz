import type { LocalDataset } from '../dataset';
import type { Expression, SemanticModel } from '../types';
import type { Scalar } from '../../runtime/types';
import { LocalEvaluationError } from './localEvaluationError';

type Row = Record<string, Scalar>;

export interface EvaluationSource {
  dataset: LocalDataset;
  model: SemanticModel;
}

const MAX_SAFE = Number.MAX_SAFE_INTEGER;

function fail(message: string): never {
  throw new LocalEvaluationError(message);
}

function requireStringName(node: Expression, label: string): string {
  return typeof node.name === 'string' && node.name ? node.name : fail(`${label} sin nombre`);
}


function pyTruthy(value: Scalar): boolean {
  if (value === null) {return false;}
  if (typeof value === 'number') {return value !== 0;}
  if (typeof value === 'string') {return value.length > 0;}
  return value;
}

function isPyNumber(value: Scalar): value is number | boolean {
  return typeof value === 'number' || typeof value === 'boolean';
}

function toPyNumber(value: number | boolean): number {
  return typeof value === 'boolean' ? (value ? 1 : 0) : value;
}

function pyEq(left: Scalar, right: Scalar): boolean {
  if (left === null || right === null) {return left === null && right === null;}
  if (isPyNumber(left) && isPyNumber(right)) {return toPyNumber(left) === toPyNumber(right);}
  if (isPyNumber(left) || isPyNumber(right)) {return false;}
  return left === right;
}

function pyCompare(op: 'lt' | 'le' | 'gt' | 'ge', left: Scalar, right: Scalar): Scalar {
  if (left === null || right === null) {return null;}
  if (isPyNumber(left) && isPyNumber(right)) {
    const a = toPyNumber(left);
    const b = toPyNumber(right);
    return op === 'lt' ? a < b : op === 'le' ? a <= b : op === 'gt' ? a > b : a >= b;
  }
  if (typeof left === 'string' && typeof right === 'string') {
    return op === 'lt' ? left < right : op === 'le' ? left <= right
      : op === 'gt' ? left > right : left >= right;
  }
  return null;
}


function pyStr(value: Exclude<Scalar, null>): string {
  if (typeof value === 'boolean') {return value ? 'True' : 'False';}
  if (typeof value === 'string') {return value;}
  if (Number.isInteger(value) && Number.isSafeInteger(value)) {return String(value);}
  return pyFloatRepr(value);
}

function pyFloatRepr(value: number): string {
  if (!Number.isFinite(value)) {fail(`str() de un valor no finito: ${String(value)}`);}
  const sign = Object.is(value, -0) || value < 0 ? '-' : '';
  const shortest = String(Math.abs(value));
  const [mantissa, expPart] = shortest.split('e');
  const dot = mantissa.indexOf('.');
  const pointPos = dot === -1 ? mantissa.length : dot;
  const digits = mantissa.replace('.', '');
  const firstNonZero = digits.search(/[1-9]/);
  const exponent = pointPos - 1 - (firstNonZero === -1 ? 0 : firstNonZero) + (expPart ? Number(expPart) : 0);
  const significant = firstNonZero === -1 ? '0' : digits.slice(firstNonZero).replace(/0+$/, '');
  if (significant === '0') {return `${sign}0.0`;}
  if (exponent >= 16 || exponent <= -5) {
    const body = significant.length === 1
      ? significant
      : `${significant[0]}.${significant.slice(1)}`;
    return `${sign}${body}e${exponent < 0 ? '-' : '+'}${String(Math.abs(exponent)).padStart(2, '0')}`;
  }
  if (exponent >= 0) {
    const wholeEnd = exponent + 1;
    if (significant.length <= wholeEnd) {
      return `${sign}${significant.padEnd(wholeEnd, '0')}.0`;
    }
    return `${sign}${significant.slice(0, wholeEnd)}.${significant.slice(wholeEnd)}`;
  }
  const leading = '0.'.concat('0'.repeat(-exponent - 1));
  return `${sign}${leading}${significant}`;
}


function pyInt(value: Scalar, context: string): number {
  if (typeof value === 'boolean') {return value ? 1 : 0;}
  if (typeof value === 'number') {
    if (!Number.isFinite(value)) {fail(`${context}: int() de un valor no finito`);}
    return Math.trunc(value);
  }
  if (typeof value === 'string' && /^[+-]?\d+$/.test(value.trim())) {
    const parsed = Number(value.trim());
    if (Number.isSafeInteger(parsed)) {return parsed;}
    fail(`${context}: entero fuera del rango exacto de JS`);
  }
  fail(`${context}: int() no admite ${JSON.stringify(value)}`);
}


const ROUND_VIEW = new DataView(new ArrayBuffer(8));

function decomposeAbs(value: number): { mantissa: bigint; exponent: number } {
  ROUND_VIEW.setFloat64(0, Math.abs(value));
  const hi = ROUND_VIEW.getUint32(0);
  const lo = ROUND_VIEW.getUint32(4);
  const bits = (BigInt(hi) << 32n) | BigInt(lo);
  const biased = Number((bits >> 52n) & 0xfffn);
  const frac = bits & 0xfffffffffffffn;
  if (biased === 0) {
    return { exponent: -1074, mantissa: frac };
  }
  return { exponent: biased - 1075, mantissa: frac + 0x10000000000000n };
}

function divRoundHalfEven(num: bigint, den: bigint): bigint {
  const twice = (num % den) * 2n;
  const q = num / den;
  if (twice > den) {return q + 1n;}
  if (twice < den) {return q;}
  return q % 2n === 0n ? q : q + 1n;
}

function bigDivideDecimal(num: bigint, den: bigint, digits: number): string {
  const sign = num < 0n ? '-' : '';
  let rest = num < 0n ? -num : num;
  let out = (rest / den).toString();
  rest %= den;
  if (rest === 0n) {return sign + out;}
  out += '.';
  while (rest !== 0n && out.length - out.indexOf('.') - 1 < digits) {
    rest *= 10n;
    out += String(rest / den);
    rest %= den;
  }
  return sign + out;
}

function pyRound(value: number, ndigits: number): number {
  if (!Number.isFinite(value)) {fail('round() de un valor no finito');}
  if (!Number.isSafeInteger(ndigits)) {fail('round() con ndigits fuera de rango');}
  if (ndigits > 323 || value === 0) {return value;}
  if (ndigits < -308) {return value < 0 ? -0 : 0;}
  const { mantissa, exponent } = decomposeAbs(value);
  const scale = 10n ** BigInt(Math.abs(ndigits));
  const num = (mantissa << BigInt(Math.max(0, exponent))) * (ndigits >= 0 ? scale : 1n);
  const den = (1n << BigInt(Math.max(0, -exponent))) * (ndigits < 0 ? scale : 1n);
  const scaled = divRoundHalfEven(num, den);
  if (ndigits < 0) {
    const result = Number(scaled * scale);
    if (!Number.isFinite(result)) {fail('round() fuera del rango finito de JS');}
    return value < 0 ? -result : result;
  }
  if (scaled === 0n) {return value < 0 || Object.is(value, -0) ? -0 : 0;}
  const text = `${scaled.toString()}e${-ndigits}`;
  return value < 0 ? -Number(text) : Number(text);
}


const ISO_DATE = /^(\d{4})-(\d{2})-(\d{2})$/;

function parseIsoDate(value: Scalar, context: string): { year: number; month: number; day: number } {
  if (typeof value !== 'string') {fail(`${context}: se esperaba una fecha ISO`);}
  const match = ISO_DATE.exec(value);
  if (!match) {fail(`${context}: fecha ISO no válida "${value}"`);}
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const parts = { year, month, day };
  const probe = isoToUtc(parts);
  if (year < 1 || probe.getUTCMonth() !== month - 1 || probe.getUTCDate() !== day) {
    fail(`${context}: fecha ISO no válida "${value}"`);
  }
  return parts;
}

function isoFromDayNumber(dayNumber: number, context: string): string {
  const utc = new Date(dayNumber * 86_400_000);
  const year = utc.getUTCFullYear();
  if (year < 1 || year > 9999) {fail(`${context}: resultado fuera del rango de fechas`);}
  const month = String(utc.getUTCMonth() + 1).padStart(2, '0');
  const day = String(utc.getUTCDate()).padStart(2, '0');
  return `${String(year).padStart(4, '0')}-${month}-${day}`;
}

function isoToUtc(parts: { year: number; month: number; day: number }): Date {
  const date = new Date(0);
  date.setUTCFullYear(parts.year, parts.month - 1, parts.day);
  return date;
}

function isoToDayNumber(parts: { year: number; month: number; day: number }): number {
  return isoToUtc(parts).getTime() / 86_400_000;
}


const PY_WHITESPACE = '[\\t\\n\\v\\f\\r \\u001c-\\u001f\\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]';
const PY_TRIM_START = new RegExp(`^${PY_WHITESPACE}+`);
const PY_TRIM_END = new RegExp(`${PY_WHITESPACE}+$`);

function pyTrim(value: string): string {
  let out = value;
  for (;;) {
    const next = out.replace(PY_TRIM_START, '').replace(PY_TRIM_END, '');
    if (next === out) {return out;}
    out = next;
  }
}


const SHORTHAND_CLASSES = /\\[dDwWsS]/;
const NON_ASCII = /[^\u0000-\u007F]/;

function compileRegex(pattern: Scalar, subject: Scalar, context: string): RegExp | null {
  if (typeof pattern !== 'string') {fail(`${context}: patrón debe ser texto`);}
  if (SHORTHAND_CLASSES.test(pattern) && NON_ASCII.test(typeof subject === 'string' ? subject : pyStr(subject as Exclude<Scalar, null>))) {
    fail(`${context}: clases regex sobre texto no ASCII no tienen paridad local`);
  }
  try {
    return new RegExp(pattern, 'u');
  } catch {
    return null;
  }
}


function pySlice(text: string, start: number, length: number): string {
  let from = start;
  let to = start + length;
  const points = [...text];
  const len = points.length;
  if (from < 0) {from += len;}
  if (to < 0) {to += len;}
  if (from < 0) {from = 0;}
  if (to < 0) {to = 0;}
  if (from > len) {from = len;}
  if (to > len) {to = len;}
  return to <= from ? '' : points.slice(from, to).join('');
}


function aggregateValues(
  name: string,
  distinctIgnored: boolean,
  values: readonly Scalar[],
): Scalar {
  void distinctIgnored;
  if (name === 'count') {return values.length;}
  if (name === 'count_distinct') {
    const seen = new Set<string>();
    for (const value of values) {
      seen.add(distinctKey(value));
    }
    return seen.size;
  }
  if (values.length === 0) {return null;}
  if (name === 'sum') {return pySum(values);}
  if (name === 'avg') {return pyAvg(values);}
  if (name === 'min' || name === 'max') {return pyMinMax(name, values);}
  if (name === 'median') {return pyMedian(values);}
  fail(`agregación no implementada: ${name}`);
}

function distinctKey(value: Scalar): string {
  if (isPyNumber(value)) {return `n:${toPyNumber(value)}`;}
  return `s:${String(value)}`;
}

function bigintValueOf(value: boolean | number): bigint {
  return BigInt(typeof value === 'boolean' ? (value ? 1 : 0) : value);
}

function pySum(values: readonly Scalar[]): Scalar {
  const allIntegral = values.every((value) => (
    typeof value === 'boolean' || (typeof value === 'number' && Number.isInteger(value))
  ));
  if (allIntegral) {
    let total = 0n;
    for (const value of values) {
      total += bigintValueOf(value as boolean | number);
    }
    if (total <= BigInt(MAX_SAFE) && total >= -BigInt(MAX_SAFE)) {return Number(total);}
    fail('suma entera fuera del rango exacto de JS');
  }
  if (values.some((value) => typeof value === 'string')) {
    fail('sum() sobre valores de texto');
  }
  return values.reduce<number>((total, value) => total + toPyNumber(value as number | boolean), 0);
}

function pyAvg(values: readonly Scalar[]): Scalar {
  const allIntegral = values.every((value) => (
    typeof value === 'boolean' || (typeof value === 'number' && Number.isInteger(value))
  ));
  if (!allIntegral && values.some((value) => typeof value === 'string')) {
    fail('avg() sobre valores de texto');
  }
  if (allIntegral) {
    let total = 0n;
    for (const value of values) {
      total += bigintValueOf(value as boolean | number);
    }
    const count = BigInt(values.length);
    if (total % count === 0n) {return Number(total / count);}
    return Number(bigDivideDecimal(total, count, 25));
  }
  const total = values.reduce<number>((acc, value) => acc + toPyNumber(value as number | boolean), 0);
  return total / values.length;
}

function pyMinMax(name: 'min' | 'max', values: readonly Scalar[]): Scalar {
  const allNumeric = values.every(isPyNumber);
  const allStrings = values.every((value) => typeof value === 'string');
  if (!allNumeric && !allStrings) {fail(`${name}() con tipos mixtos`);}
  let best = values[0];
  for (const value of values.slice(1)) {
    const order = allNumeric
      ? toPyNumber(value as number | boolean) - toPyNumber(best as number | boolean)
      : String(value) < String(best) ? -1 : String(value) > String(best) ? 1 : 0;
    if (name === 'min' ? order < 0 : order > 0) {best = value;}
  }
  return best;
}

function pyMedian(values: readonly Scalar[]): Scalar {
  const allNumeric = values.every(isPyNumber);
  const allStrings = values.every((value) => typeof value === 'string');
  if (!allNumeric && !allStrings) {fail('median() con tipos mixtos');}
  const sorted = [...values].sort((a, b) => {
    if (allNumeric) {return toPyNumber(a as number | boolean) - toPyNumber(b as number | boolean);}
    const sa = String(a);
    const sb = String(b);
    return sa < sb ? -1 : sa > sb ? 1 : 0;
  });
  const middle = sorted.length >> 1;
  if (sorted.length % 2 === 1) {return sorted[middle];}
  const left = sorted[middle - 1];
  const right = sorted[middle];
  if (!isPyNumber(left) || !isPyNumber(right)) {
    fail('median() par con centrales no numéricos');
  }
  return (toPyNumber(left) + toPyNumber(right)) / 2;
}


const DATE_PART_FUNCS = new Set(['year', 'month', 'day', 'quarter']);
const TIMELINE_UNITS: Readonly<Record<string, bigint>> = {
  weeks: 7n * 86_400_000_000n,
  days: 86_400_000_000n,
  hours: 3_600_000_000n,
  minutes: 60_000_000n,
  seconds: 1_000_000n,
  milliseconds: 1_000n,
  microseconds: 1n,
};

export interface EvaluationState {
  source: EvaluationSource;
  activeMetrics: ReadonlySet<string>;
  activeFields?: ReadonlySet<string>;
}

function fieldValue(name: string, rows: readonly Row[], state: EvaluationState): Scalar {
  const { dataset, model } = state.source;
  if (dataset.columns.some((column) => column.name === name)) {
    return (rows[0] ?? {})[name] ?? null;
  }
  const entity = model.entities.find((candidate) => candidate.name === dataset.name);
  const calculated = entity?.fields.find((field) => field.name === name)?.expression;
  if (!calculated) {fail(`campo desconocido: ${name}`);}
  const active = state.activeFields ?? new Set<string>();
  if (active.has(name)) {
    fail(`ciclo de columnas calculadas: ${[...active, name].join(' → ')}`);
  }
  return evaluateExpression(calculated, rows, { ...state, activeFields: new Set([...active, name]) });
}

export function evaluateFieldColumn(name: string, source: EvaluationSource): Scalar[] {
  if (source.dataset.columns.some((column) => column.name === name)) {
    return source.dataset.rows.map((row) => row[name] ?? null);
  }
  const state: EvaluationState = { activeMetrics: new Set(), source };
  return source.dataset.rows.map((row) => fieldValue(name, [row], state));
}

export function evaluateExpression(
  expression: Expression,
  rows: readonly Row[],
  state: EvaluationState,
): Scalar {
  switch (expression.kind) {
    case 'literal': {
      return (expression.value ?? null) as Scalar;
    }
    case 'field_ref': {
      const name = requireStringName(expression, 'field_ref');
      if (expression.entity && expression.entity !== state.source.dataset.name) {
        fail('campo de otra entidad sin datos locales relacionados');
      }
      return fieldValue(name, rows, state);
    }
    case 'measure_ref': {
      const name = requireStringName(expression, 'measure_ref');
      const metric = state.source.model.metrics.find((candidate) => candidate.name === name);
      if (!metric) {fail(`medida desconocida: ${name}`);}
      if (metric.entity && metric.entity !== state.source.dataset.name) {
        fail('medida de otra entidad sin datos locales relacionados');
      }
      if (state.activeMetrics.has(name)) {
        fail(`ciclo de métricas: ${[...state.activeMetrics, name].join(' → ')}`);
      }
      return evaluateExpression(metric.expression, rows, {
        ...state,
        activeMetrics: new Set([...state.activeMetrics, name]),
      });
    }
    case 'parameter_ref': {
      const name = requireStringName(expression, 'parameter_ref');
      const parameter = state.source.model.parameters.find((candidate) => candidate.name === name);
      if (!parameter) {fail(`parámetro desconocido: ${name}`);}
      const defaultValue = parameter.default_value ?? null;
      if (defaultValue !== null
        && typeof defaultValue !== 'number'
        && typeof defaultValue !== 'string'
        && typeof defaultValue !== 'boolean') {
        fail(`parámetro ${name} con valor por defecto no escalar`);
      }
      return defaultValue;
    }
    case 'unary': {
      const op = expression.op;
      const value = evaluateChild(expression, 0, rows, state);
      if (op === 'not') {return !pyTruthy(value);}
      if (op === 'neg') {return value === null ? null : -toPyNumber(value as number | boolean);}
      return fail(`operador unario no implementado: ${String(op)}`);
    }
    case 'binary': {
      return evaluateBinary(expression, rows, state);
    }
    case 'conditional': {
      if ((expression.children?.length ?? 0) !== 3) {fail('IF requiere tres argumentos');}
      const condition = evaluateChild(expression, 0, rows, state);
      const branch = pyTruthy(condition) ? 1 : 2;
      return evaluateChild(expression, branch, rows, state);
    }
    case 'agg': {
      return evaluateAggregate(expression, rows, state);
    }
    case 'func': {
      return evaluateFunc(expression, rows, state);
    }
    default: {
      fail(`expresión no soportada localmente: ${expression.kind}`);
    }
  }
}

function evaluateChild(
  expression: Expression,
  index: number,
  rows: readonly Row[],
  state: EvaluationState,
): Scalar {
  const child = expression.children?.[index];
  if (!child) {fail(`${expression.kind} sin argumento ${index + 1}`);}
  return evaluateExpression(child, rows, state);
}

function evaluateBinary(expression: Expression, rows: readonly Row[], state: EvaluationState): Scalar {
  const op = expression.op;
  const left = evaluateChild(expression, 0, rows, state);
  const right = evaluateChild(expression, 1, rows, state);
  if (op === 'and') {return pyTruthy(left) && pyTruthy(right);}
  if (op === 'or') {return pyTruthy(left) || pyTruthy(right);}
  if (op === 'eq') {return pyEq(left, right);}
  if (op === 'ne') {return !pyEq(left, right);}
  if (op === 'lt' || op === 'le' || op === 'gt' || op === 'ge') {return pyCompare(op, left, right);}
  if (left === null || right === null) {return null;}
  const numeric = isPyNumber(left) && isPyNumber(right);
  switch (op) {
    case 'add': {
      if (numeric) {return toPyNumber(left as number | boolean) + toPyNumber(right as number | boolean);}
      if (typeof left === 'string' && typeof right === 'string') {return left + right;}
      return null;
    }
    case 'sub': {
      return numeric
        ? toPyNumber(left as number | boolean) - toPyNumber(right as number | boolean)
        : null;
    }
    case 'mul': {
      if (numeric) {
        return toPyNumber(left as number | boolean) * toPyNumber(right as number | boolean);
      }
      if (typeof left === 'string' && isPyNumber(right) && Number.isInteger(toPyNumber(right as number | boolean))) {
        const count = toPyNumber(right as number | boolean);
        return count <= 0 ? '' : left.repeat(count);
      }
      return null;
    }
    case 'div': {
      if (!numeric) {return null;}
      const divisor = toPyNumber(right as number | boolean);
      return divisor === 0 ? null : toPyNumber(left as number | boolean) / divisor;
    }
    case 'concat': {
      return pyStr(left as Exclude<Scalar, null>) + pyStr(right as Exclude<Scalar, null>);
    }
    default: {
      fail(`operador binario no implementado: ${String(op)}`);
    }
  }
}

function evaluateAggregate(expression: Expression, rows: readonly Row[], state: EvaluationState): Scalar {
  const name = requireStringName(expression, 'agg');
  const children = expression.children ?? [];
  if (children.length < 1 || children.length > 2) {fail(`${name} admite uno o dos argumentos`);}
  const selected = children.length === 2
    ? rows.filter((groupRow) => pyTruthy(evaluateExpression(children[1]!, [groupRow], state)))
    : rows;
  const child = children[0]!;
  const physicalField = child.kind === 'field_ref' && child.name
    && (!child.entity || child.entity === state.source.dataset.name)
    && state.source.dataset.columns.some((column) => column.name === child.name)
    ? child.name : null;
  const values: Scalar[] = [];
  for (const row of selected) {
    const value = physicalField ? row[physicalField] ?? null : evaluateExpression(child, [row], state);
    if (value !== null) {values.push(value);}
  }
  return aggregateValues(name, expression.distinct === true, values);
}

function evaluateFunc(expression: Expression, rows: readonly Row[], state: EvaluationState): Scalar {
  const name = requireStringName(expression, 'func');
  const args = (expression.children ?? []).map((_, index) => (
    evaluateChild(expression, index, rows, state)
  ));
  const value = args[0] ?? null;
  const strValue = (): string => (
    value === null ? 'None' : pyStr(value as Exclude<Scalar, null>)
  );

  if (name === 'coalesce') {return args.find((item) => item !== null) ?? null;}
  if (name === 'is_blank') {return value === null || value === '';}
  if (name === 'contains') {
    if (value === null) {return false;}
    return strValue().includes(args[1] === null ? 'None' : pyStr(args[1] as Exclude<Scalar, null>));
  }

  if (DATE_PART_FUNCS.has(name)) {
    const { year, month, day } = parseIsoDate(value, name);
    if (name === 'year') {return year;}
    if (name === 'month') {return month;}
    if (name === 'day') {return day;}
    return Math.floor((month - 1) / 3) + 1;
  }

  if (name === 'date_add') {
    const unit = args[1];
    if (typeof unit !== 'string' || !(unit in TIMELINE_UNITS)) {
      fail(`date_add(): unidad no admitida ${JSON.stringify(unit)}`);
    }
    const parts = parseIsoDate(value, 'date_add');
    const totalMicros = TIMELINE_UNITS[unit]! * BigInt(pyInt(args[2] ?? null, 'date_add'));
    const dayShift = totalMicros / 86_400_000_000n + (totalMicros % 86_400_000_000n < 0n ? -1n : 0n);
    return isoFromDayNumber(isoToDayNumber(parts) + Number(dayShift), 'date_add');
  }
  if (name === 'date_trunc') {
    if (value === null) {return null;}
    const parts = parseIsoDate(value, 'date_trunc');
    const day = isoToDayNumber(parts);
    const sinceSunday = new Date(day * 86_400_000).getUTCDay();
    const starts: Readonly<Record<string, () => number>> = {
      day: () => day,
      month: () => day - parts.day + 1,
      quarter: () => isoToDayNumber({ ...parts, day: 1, month: Math.floor((parts.month - 1) / 3) * 3 + 1 }),
      week_monday: () => day - (sinceSunday + 6) % 7,
      week_sunday: () => day - sinceSunday,
      year: () => isoToDayNumber({ ...parts, day: 1, month: 1 }),
    };
    const unit = args[1];
    if (typeof unit !== 'string' || !Object.hasOwn(starts, unit)) {fail(`date_trunc(): unidad no admitida ${JSON.stringify(unit)}`);}
    return isoFromDayNumber(starts[unit](), 'date_trunc');
  }
  if (name === 'date_diff') {
    const from = parseIsoDate(value, 'date_diff');
    if (args[1] === undefined || args[1] === null) {return null;}
    const to = parseIsoDate(args[1], 'date_diff');
    return isoToDayNumber(to) - isoToDayNumber(from);
  }

  if (name === 'abs' || name === 'floor' || name === 'ceil' || name === 'round') {
    if (value === null) {return null;}
    if (!isPyNumber(value)) {fail(`${name}() sobre ${typeof value}`);}
    const number = toPyNumber(value as number | boolean);
    if (!Number.isFinite(number)) {fail(`${name}() de un valor no finito`);}
    if (name === 'abs') {return Math.abs(number);}
    if (name === 'floor') {return Math.floor(number);}
    if (name === 'ceil') {return Math.ceil(number);}
    const ndigits = args.length > 1 ? pyInt(args[1] ?? null, 'round') : 0;
    return pyRound(number, ndigits);
  }

  if (name === 'now' || name === 'today') {
    fail('now()/today() no son deterministas; la vista previa local no las evalúa');
  }

  if (value === null) {return null;}

  if (name === 'to_string') {return strValue();}
  if (name === 'cast') {return value;}
  if (name === 'trim' || name === 'lower' || name === 'upper') {
    const text = strValue();
    if (name === 'trim') {return pyTrim(text);}
    return name === 'lower' ? text.toLowerCase() : text.toUpperCase();
  }
  if (name === 'length') {
    if (typeof value !== 'string') {fail('length() sobre valor sin longitud');}
    return [...value].length;
  }
  if (name === 'substring') {
    const start = pyInt(args[1] ?? null, 'substring');
    const length = pyInt(args[2] ?? null, 'substring');
    return pySlice(strValue(), start, length);
  }
  if (name === 'split') {
    const separator = args[1];
    if (typeof separator !== 'string' || separator === '') {fail('split() requiere separador no vacío');}
    const index = pyInt(args[2] ?? null, 'split');
    const parts = strValue().split(separator);
    return index > 0 && index <= parts.length ? parts[index - 1]! : null;
  }
  if (name === 'regexp_extract' || name === 'regexp_replace') {
    const regex = compileRegex(args[1] ?? null, value, name);
    if (!regex) {return null;}
    const text = strValue();
    if (name === 'regexp_replace') {
      const replacement = args[2] === null ? 'None' : pyStr(args[2] as Exclude<Scalar, null>);
      if (replacement.includes('\\')) {fail('reemplazos regex con escapes no se evalúan localmente');}
      return text.replace(new RegExp(regex.source, 'gu'), () => replacement);
    }
    const group = pyInt(args[2] ?? null, 'regexp_extract');
    const match = new RegExp(regex.source, regex.flags).exec(text);
    if (!match || group < 0 || group >= match.length) {return null;}
    return match[group] ?? null;
  }
  fail(`función no soportada localmente: ${name}`);
}
