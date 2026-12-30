import type { RuntimePayload } from '../runtime/client';
import type { InterpretedVisual, RenderPlan, Scalar, VisualSpec } from '../runtime/types';
import { isFieldHighlight, isMarkRule, markValue } from './markActions';
import type { MarkAction, MarkEffect, MarkSelection, PlanRule, SelectedMark } from './markActions';
import { parameterTargets, readsSource } from './planTargets';

function filledUrl(parts: readonly unknown[], valueOf: (ref: string) => Scalar | undefined): string | undefined {
  let link = '';
  for (const [index, part] of parts.entries()) {
    const text = String(part);
    if (index % 2 === 0) {
      link += text;
      continue;
    }
    const isEncoded = text.startsWith('encoded:');
    const value = valueOf(isEncoded ? text.slice('encoded:'.length) : text);
    if (value === undefined || value === null) {return undefined;}
    link += isEncoded ? encodeURIComponent(String(value)) : String(value);
  }
  try {
    const url = new URL(link);
    return ['http:', 'https:'].includes(url.protocol) ? url.href : undefined;
  } catch {
    return undefined;
  }
}

function parameterValue(ref: string, value: Scalar | undefined, allowed: readonly unknown[]): Scalar | undefined {
  if (value === undefined || value === null) {return undefined;}
  if (allowed.length > 0) {return allowed.find((item) => String(item) === String(value)) as Scalar | undefined;}
  if (!ref.startsWith('measure:') || typeof value !== 'string') {return value;}
  return String(Number(value)) === value ? Number(value) : undefined;
}

function changedMembers(mode: string, value: Scalar): (members: readonly Scalar[]) => Scalar[] {
  return (members) => {
    if (mode === 'assign') {return [value];}
    const others = members.filter((member) => member !== value);
    return mode === 'add' ? [...others, value] : others;
  };
}

function resolved(rule: PlanRule, visual: InterpretedVisual, selection: MarkSelection): Pick<MarkAction, 'clear' | 'effect'> | undefined {
  const values = (rule.values ?? []).slice(2);
  if (rule.kind === 'page_navigation') {return { effect: { kind: 'page', page: rule.target } };}
  if (rule.kind === 'open_url') {
    const url = filledUrl(values, (ref) => markValue(visual, selection, ref));
    return url === undefined ? undefined : { effect: { kind: 'url', url } };
  }
  const name = (rule.data_role ?? '').replace(/^parameter:/, '');
  const ref = String(values[0]);
  const value = markValue(visual, selection, ref);
  if (rule.kind === 'set_parameter') {
    const [, clear, ...allowed] = values;
    const next = parameterValue(ref, value, allowed);
    if (next === undefined) {return undefined;}
    return {
      ...(clear === null || clear === undefined ? {} : { clear: { kind: 'parameter', name, value: clear as Scalar } }),
      effect: { kind: 'parameter', name, value: next },
    };
  }
  if (value === undefined || value === null) {return undefined;}
  return {
    ...(values[2] === 'exclude-all' ? { clear: { change: () => [], kind: 'set', name } } : {}),
    effect: { change: changedMembers(String(values[1]), value), kind: 'set', name },
  };
}

export function markActions(plan: RenderPlan, visual: InterpretedVisual, selection: MarkSelection): MarkAction[] {
  return (plan.interactions ?? []).flatMap((rule) => {
    if (rule.source !== visual.name || !isMarkRule(rule)) {return [];}
    const found = resolved(rule, visual, selection);
    return found ? [{ ...found, label: String(rule.values?.[0]), name: rule.name, runsOnSelect: rule.values?.[1] === 'select' }] : [];
  });
}

export function highlightedMarks(plan: RenderPlan, visual: InterpretedVisual, selection: MarkSelection): Record<string, MarkSelection> {
  const marks: Record<string, MarkSelection> = {};
  for (const rule of plan.interactions ?? []) {
    if (rule.source !== visual.name || !isFieldHighlight(rule) || !rule.data_role) {continue;}
    const value = markValue(visual, selection, rule.data_role);
    if (typeof value !== 'string' && typeof value !== 'number') {continue;}
    marks[visual.name] = { fieldRef: rule.data_role, value };
    marks[rule.target] = { fieldRef: rule.data_role, value };
  }
  return marks;
}

function isSameMark(left: MarkSelection, right: MarkSelection): boolean {
  return left.fieldRef === right.fieldRef && left.rowIndex === right.rowIndex && String(left.value) === String(right.value);
}

export function pickMark(plan: RenderPlan, visual: InterpretedVisual, selection: MarkSelection, previous: SelectedMark | undefined): {
  effects: MarkEffect[];
  marks: Record<string, MarkSelection>;
  selected?: SelectedMark;
} {
  if (previous && isSameMark(previous, selection)) {
    return { effects: previous.actions.flatMap(({ clear, name }) => (clear && previous.ran.includes(name) ? [clear] : [])), marks: {} };
  }
  const actions = markActions(plan, visual, selection);
  const running = actions.filter((action) => action.runsOnSelect);
  return {
    effects: running.map((action) => action.effect),
    marks: highlightedMarks(plan, visual, selection),
    ...(!running.some((action) => action.effect.kind === 'page') && {
      selected: { ...selection, actions, ran: running.map((action) => action.name) },
    }),
  };
}

function shownParameter(payload: RuntimePayload, name: string): unknown {
  const ref = `parameter:${name}`;
  const slicer = payload.plan.visuals.find((visual) => visual.kind === 'slicer'
    && (visual.data_roles?.value === ref || visual.data_roles?.filter_target === ref));
  return slicer && payload.results.visuals[slicer.name]?.[ref];
}

export function parameterEffects(payload: RuntimePayload, source: VisualSpec, effects: readonly MarkEffect[], current: Readonly<Record<string, unknown>>) {
  const { plan } = payload;
  const defaults: Record<string, unknown> = {};
  const updates: Record<string, unknown> = {};
  const targets = new Set<string>();
  for (const effect of effects) {
    if (effect.kind === 'url' || effect.kind === 'page') {continue;}
    const { name } = effect;
    const shown = shownParameter(payload, name);
    if (!(name in current) && shown !== undefined) {defaults[name] = shown;}
    const previous = updates[name] ?? current[name] ?? shown;
    updates[name] = effect.kind === 'set' ? effect.change(Array.isArray(previous) ? previous : []) : effect.value;
    const readers = parameterTargets(plan, name);
    for (const visual of plan.visuals) {
      const isAffected = effect.kind === 'set'
        ? readsSource(visual, String(source.query?.from_datasource ?? ''))
        : readers.size ? readers.has(visual.name) : (visual.page || 'Overview') === (source.page || 'Overview');
      if (isAffected) {targets.add(visual.name);}
    }
  }
  return { defaults, targets, updates };
}
