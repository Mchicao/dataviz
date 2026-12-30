import type { RenderPlan, VisualSpec } from '../runtime/types';
import { isMarkRule } from './markActions';
import { querySources } from './slicerDefaults';
import type { InteractionState } from './types';

export function readsSource(visual: VisualSpec, source: string): boolean {
  return querySources(visual).includes(source) || Boolean(visual.blended_sources?.includes(source));
}

export function parameterTargets(plan: RenderPlan, parameter: string): Set<string> {
  const targets = new Set((plan.interactions ?? [])
    .filter((rule) => rule.data_role === `parameter:${parameter}` && !isMarkRule(rule)).map((rule) => rule.target));
  for (const { name, query } of plan.visuals) {
    const defaults = query?.parameters;
    if (defaults && typeof defaults === 'object' && parameter in defaults) {targets.add(name);}
  }
  return targets;
}

export function activeInteractionTargets(plan: RenderPlan, state: InteractionState | undefined): Set<string> {
  const targets = new Set(Object.keys(state?.activeSorts ?? {}));
  for (const filter of Object.values(state?.activeFilters ?? {})) {
    const visualNames = filter.scope !== 'workbook' && filter.target_visual_ids?.length
      ? filter.target_visual_ids
      : plan.visuals.filter((visual) => filter.scope === 'workbook' || (visual.page || 'Overview') === state?.currentPageId)
        .map((visual) => visual.name);
    for (const name of visualNames) {targets.add(name);}
  }
  for (const rule of plan.interactions ?? []) {
    if (rule.kind === 'filter' && state?.activeSelections[rule.source]?.selected_values.length) {
      targets.add(rule.target);
    }
  }
  return targets;
}

export function changedTargets(plan: RenderPlan, before: InteractionState, after: InteractionState): Set<string> {
  const differing = <T>(from: Record<string, T>, to: Record<string, T>) => Object.fromEntries(
    Object.entries(from).filter(([id, value]) => JSON.stringify(value) !== JSON.stringify(to[id])),
  );
  return new Set([[before, after], [after, before]].flatMap(([from, to]) => [...activeInteractionTargets(plan, {
    ...from,
    activeFilters: differing(from.activeFilters, to.activeFilters),
    activeSelections: differing(from.activeSelections, to.activeSelections),
    activeSorts: differing(from.activeSorts ?? {}, to.activeSorts ?? {}),
  })]));
}
