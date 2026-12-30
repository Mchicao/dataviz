import type { InterpretedVisual, RenderPlan, Scalar, VisualSpec } from '../runtime/types';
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

export type SelectedMark = MarkSelection & { actions: MarkAction[]; ran: string[] };

export type PlanRule = NonNullable<RenderPlan['interactions']>[number];

const MARK_KINDS = new Set(['open_url', 'page_navigation', 'set_members', 'set_parameter']);

export function isMarkRule(rule: PlanRule): boolean {
  return MARK_KINDS.has(rule.kind) && (rule.values?.length ?? 0) > 1;
}

export function isFieldHighlight(rule: PlanRule): boolean {
  return rule.kind === 'highlight' && rule.data_role?.startsWith('field:') === true;
}

export function hasMarkRules(plan: RenderPlan, source: string): boolean {
  return (plan.interactions ?? []).some((rule) => rule.source === source && (isMarkRule(rule) || isFieldHighlight(rule)));
}

export function markValue(visual: InterpretedVisual, selection: MarkSelection, wanted: string): Scalar | undefined {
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

interface PlainField {
  readonly entity?: string;
  readonly name: string;
}

interface MarkField extends PlainField {
  readonly alias: string;
  readonly value: Scalar;
}

function plainField(expression: unknown): PlainField | undefined {
  if (!expression || typeof expression !== 'object' || !('kind' in expression) || expression.kind !== 'field_ref'
    || !('name' in expression) || typeof expression.name !== 'string' || !expression.name) {return undefined;}
  const entity = 'entity' in expression && typeof expression.entity === 'string' && expression.entity ? expression.entity : undefined;
  return { entity, name: expression.name };
}

const fieldKey = ({ entity, name }: PlainField): string => JSON.stringify([entity, name]);

export function otherMarkFields(visual: InterpretedVisual, query: VisualSpec['query'], selection: MarkSelection): MarkField[] {
  if (selection.rowIndex === undefined || !Array.isArray(query?.select) || !Array.isArray(query.group_by)) {return [];}
  const pending = new Set((query.group_by as unknown[]).map(plainField).flatMap((field) => (field ? [fieldKey(field)] : [])));
  const fields = (query.select as ({ alias?: unknown; expression?: unknown } | null)[]).flatMap((item) => {
    const field = plainField(item?.expression);
    return field && typeof item?.alias === 'string' ? [{ ...field, alias: item.alias }] : [];
  });
  for (const field of fields) {
    if (`field:${field.alias}` === selection.fieldRef) {pending.delete(fieldKey(field));}
  }
  return fields.flatMap((field) => {
    if (!pending.has(fieldKey(field))) {return [];}
    const value = markValue(visual, selection, `field:${field.alias}`);
    if (value === undefined) {return [];}
    pending.delete(fieldKey(field));
    return [{ ...field, value }];
  });
}
