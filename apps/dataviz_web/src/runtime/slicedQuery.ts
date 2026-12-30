import type { FilterCondition, FilterOperator } from '../interactions/types';
import type { InteractionEngine } from '../interactions/engine';
import { fieldFilters, isObject, queryFilters, SELECTION_OPERATORS, signature, slicerExpression } from '../interactions/slicerDefaults';
import type { SlicerDefault } from '../interactions/slicerDefaults';
import type { RuntimePayload } from './client';
import type { RenderPlan, VisualSpec } from './types';

const QUERY_OPERATORS = new Map<FilterOperator, string>(Object.entries(SELECTION_OPERATORS).map(([op, operator]) => [operator, op]));

function applySlicers(
  visual: VisualSpec,
  plan: RenderPlan,
  defaults: readonly SlicerDefault[],
  activeFilter: (slicer: string, page: string) => FilterCondition | null | undefined,
) {
  const handled = new Set<string>();
  const replacements = new Map<unknown, unknown[]>();
  for (const entry of defaults) {
    if (!entry.targets.includes(visual.name)) {continue;}
    const slicer = plan.visuals.find(({ name }) => name === entry.slicer);
    const source = slicer && slicerExpression(slicer, entry.field);
    const active = activeFilter(entry.slicer, slicer?.page || 'Overview');
    if (active === undefined) {continue;}
    const owned = fieldFilters(visual, entry.field, source).filter((filter) => entry.saved.includes(signature(filter)));
    const op = active && QUERY_OPERATORS.get(active.operator);
    if (owned.length === 0 || (active && !op)) {continue;}
    handled.add(entry.slicer);
    if (active?.operator === entry.operator && JSON.stringify(active.values) === JSON.stringify(entry.values)) {continue;}
    for (const filter of owned) {replacements.set(filter, replacements.get(filter) ?? []);}
    if (active && op) {replacements.get(owned[0])?.push({ ...owned[0], op, values: [...active.values ?? []] });}
  }
  const filters = queryFilters(visual).flatMap((filter) => replacements.get(filter) ?? [filter]);
  return { handled, query: handled.size ? { ...visual.query, filters } : visual.query };
}

export interface QueryContext {
  interactionEngine: InteractionEngine;
  pageByVisual: ReadonlyMap<string, string>;
  payload: RuntimePayload;
  savedSlicers: readonly SlicerDefault[];
  parameters: NonNullable<VisualSpec['query']>;
}

export function slicedVisual(visual: VisualSpec, context: QueryContext) {
  const { interactionEngine, pageByVisual, payload, savedSlicers } = context;
  const { handled, query } = applySlicers(visual, payload.plan, savedSlicers, (slicer, page) => interactionEngine.pageFilter(slicer, page));
  const defaults = visual.query?.parameters;
  const parameters = isObject(defaults) ? { ...defaults, ...context.parameters } : { ...context.parameters };
  return {
    predicates: interactionEngine.generateAllowlistedQueries(visual.name, pageByVisual.get(visual.name), handled),
    visual: { ...visual, ...(payload.results.visuals[visual.name]?.slicer_mode === 'range' && { selection_mode: 'range' as const }), query: { ...query, parameters } },
  };
}
