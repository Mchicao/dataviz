export type AnalysisScalar = string | number | boolean | null;

export interface AnalysisNode {
  key: string;
  parent?: string;
  alias: string;
  value?: AnalysisScalar;
}

export interface QuestionContext {
  measure: { name: string; entity: string };
  group_by: { name: string; entity: string; grain: 'year' | 'quarter' | 'month' | null }[];
  filters: { name: string; entity: string; values: AnalysisScalar[] }[];
  top: { count: number; direction: 'asc' | 'desc' } | null;
}

export interface AnalysisState {
  tree?: AnalysisNode[];
  path?: { alias: string; value?: AnalysisScalar }[];
  mode?: 'high' | 'low';
  target?: string;
  question?: string;
  context?: QuestionContext;
}

const MAX_NODES = 128;
const MAX_TEXT = 500;
const FORBIDDEN = /(token|secret|password|passwd|pwd|api[_-]?key|authorization|bearer|credential|dsn)/i;
const UNSAFE_KEYS = new Set(['__proto__', 'constructor', 'prototype']);

function isRecord(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === 'object' && !Array.isArray(value);
}

function isScalar(value: unknown): value is AnalysisScalar {
  return value === null || typeof value === 'boolean' || (typeof value === 'string' && value.length <= 1024)
    || (typeof value === 'number' && Number.isFinite(value));
}

function name(value: unknown): value is string {
  return typeof value === 'string' && value.length > 0 && value.length <= 256 && !FORBIDDEN.test(value) && !UNSAFE_KEYS.has(value);
}

function entity(value: unknown): value is string {
  return typeof value === 'string' && value.length <= 256;
}

function ref(value: unknown) {
  return isRecord(value) && name(value.name) && entity(value.entity) ? { entity: value.entity, name: value.name } : undefined;
}

export function pathToTree(path: readonly { alias: string; value?: AnalysisScalar }[]): AnalysisNode[] {
  const nodes: AnalysisNode[] = [];
  for (const [index, step] of path.entries()) {
    const previous = path[index - 1];
    if (previous && previous.value === undefined) {break;}
    nodes.push({ alias: step.alias, key: `n${index}`,
      ...(previous ? { parent: `n${index - 1}`, value: previous.value } : {}) });
  }
  return nodes;
}

function sanitizeTree(raw: unknown): AnalysisNode[] | undefined {
  if (!Array.isArray(raw) || raw.length > MAX_NODES) {return undefined;}
  const keys = new Set<string>();
  const nodes: AnalysisNode[] = [];
  for (const item of raw) {
    if (!isRecord(item) || !name(item.key) || !name(item.alias) || keys.has(item.key)) {return undefined;}
    if (item.parent !== undefined && !(name(item.parent) && keys.has(item.parent))) {return undefined;}
    if (item.value !== undefined && !isScalar(item.value)) {return undefined;}
    keys.add(item.key);
    nodes.push({ alias: item.alias, key: item.key, ...(item.parent === undefined ? {} : { parent: item.parent as string }),
      ...(item.value === undefined ? {} : { value: item.value as AnalysisScalar }) });
  }
  return nodes;
}

export function sanitizeQuestionContext(raw: unknown): QuestionContext | undefined {
  if (!isRecord(raw) || !Array.isArray(raw.group_by) || !Array.isArray(raw.filters)) {return undefined;}
  const measure = ref(raw.measure);
  if (!measure || raw.group_by.length > 2 || raw.filters.length > 16) {return undefined;}
  const group_by: QuestionContext['group_by'] = [];
  for (const item of raw.group_by) {
    const field = ref(item);
    const grain = isRecord(item) ? item.grain ?? null : undefined;
    if (!field || !(grain === null || grain === 'year' || grain === 'quarter' || grain === 'month')) {return undefined;}
    group_by.push({ ...field, grain });
  }
  const filters: QuestionContext['filters'] = [];
  for (const item of raw.filters) {
    const field = ref(item);
    const values = isRecord(item) ? item.values : undefined;
    if (!field || !Array.isArray(values) || !values.length || values.length > 500 || !values.every(isScalar)) {return undefined;}
    filters.push({ ...field, values: [...values] });
  }
  let top: QuestionContext['top'] = null;
  if (raw.top !== null && raw.top !== undefined) {
    const value = raw.top;
    if (!isRecord(value) || !Number.isInteger(value.count) || (value.count as number) < 1 || (value.count as number) > 1000
      || (value.direction !== 'asc' && value.direction !== 'desc')) {return undefined;}
    top = { count: value.count as number, direction: value.direction };
  }
  return { filters, group_by, measure, top };
}

export function sanitizeAnalysisState(raw: unknown): AnalysisState | undefined {
  if (!isRecord(raw)) {return undefined;}
  const state: AnalysisState = {};
  const legacy = Array.isArray(raw.path) && raw.path.length <= MAX_NODES && raw.path.every((step) => isRecord(step)
    && name(step.alias) && (step.value === undefined || isScalar(step.value)))
    ? pathToTree((raw.path as { alias: string; value?: AnalysisScalar }[]).map(({ alias, value }) => ({ alias, value })))
    : undefined;
  const tree = raw.tree === undefined ? legacy : sanitizeTree(raw.tree);
  if (tree) {state.tree = tree;}
  if (raw.mode === 'high' || raw.mode === 'low') {state.mode = raw.mode;}
  if (typeof raw.target === 'string' && raw.target.length <= 1024) {state.target = raw.target;}
  if (typeof raw.question === 'string' && raw.question.length <= MAX_TEXT) {state.question = raw.question;}
  const context = sanitizeQuestionContext(raw.context);
  if (context) {state.context = context;}
  return Object.keys(state).length ? state : undefined;
}
