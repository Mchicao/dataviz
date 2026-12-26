import type { InterpretedVisual, RenderPlan, Scalar } from '../runtime/types';
import { columnForRef } from '../visuals/base/data';

export interface MarkSelection {
  fieldRef: string;
  rowIndex?: number;
  value: string | number;
}

export type MarkEffect =
  | { kind: 'page'; page: string }
  | { kind: 'parameter'; name: string; value: Scalar }
  | { change: (members: readonly Scalar[]) => Scalar[]; kind: 'set'; name: string }
  | { kind: 'url'; url: string };

export interface MarkAction {
  clear?: MarkEffect;
  effect: MarkEffect;
  label: string;
  name: string;
  runsOnSelect: boolean;
}

type PlanRule = NonNullable<RenderPlan['interactions']>[number];

const MARK_KINDS = new Set(['open_url', 'page_navigation', 'set_members', 'set_parameter']);

export function isMarkRule(rule: PlanRule): boolean {
  return MARK_KINDS.has(rule.kind) && (rule.values?.length ?? 0) > 1;
}

function isFieldHighlight(rule: PlanRule): boolean {
  return rule.kind === 'highlight' && rule.data_role?.startsWith('field:') === true;
}

export function hasMarkRules(plan: RenderPlan, source: string): boolean {
  return (plan.interactions ?? []).some((rule) => rule.source === source && (isMarkRule(rule) || isFieldHighlight(rule)));
}

export function isSameMark(left: MarkSelection, right: MarkSelection): boolean {
  return left.fieldRef === right.fieldRef && left.rowIndex === right.rowIndex && String(left.value) === String(right.value);
}

function markValue(visual: InterpretedVisual, selection: MarkSelection, wanted: string): Scalar | undefined {
  const column = (ref: string) => {
    const role = Object.values(visual.roles).find((item) => item.ref === ref);
    return role && columnForRef(ref, role.data);
  };
  const clicked = column(selection.fieldRef);
  const values = column(wanted);
  if (!clicked || !values) {return undefined;}
  const isClicked = (index: number) => String(clicked[index]) === String(selection.value);
  if (selection.rowIndex !== undefined && isClicked(selection.rowIndex)) {return values[selection.rowIndex];}
  const found = new Set(values.filter((_, index) => isClicked(index)));
  return found.size === 1 ? [...found][0] : undefined;
}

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
