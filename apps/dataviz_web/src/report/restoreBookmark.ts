import { tr } from '../uiText';
import { missingPage, missingVisual, visualCaption } from './bookmarkLabels';
import { isValidActiveSelection } from './bookmarks';
import { filterTarget, usableFilter, validateField } from '../interactions/filterRules';
import { navigationContracts } from '../interactions/navigation';
import { hasInteractionsOff, interactionPages, isObject } from '../interactions/slicerDefaults';
import { navigatorFromContract } from '../visuals/advanced/navigatorContract';
import type { RenderPlan, VisualSpec } from '../runtime/types';
import { slicerShown } from '../interactions/filterLabels';
import { activeInteractionTargets, parameterTargets } from '../interactions/planTargets';
import type { InteractionEngine } from '../interactions/engine';
import type { ActiveDrill, ActiveSelection, FilterCondition, InteractionState } from '../interactions/types';
import type { RuntimePayload } from '../runtime/client';
import type { BookmarkSnapshot } from '../visuals/advanced/types';

type SavedInteractions = Pick<BookmarkSnapshot, 'activeDrills' | 'targetPageId'>
  & Partial<Pick<BookmarkSnapshot, 'activeFilters' | 'activeSelections'>>;

function restoredFilters(saved: SavedInteractions['activeFilters']): Record<string, FilterCondition> {
  return Object.fromEntries(Object.entries(saved ?? {}).map(([id, filter]) => [
    id, { ...structuredClone(filter), scope: filter.scope ?? 'page' },
  ]));
}

function restoredSelections(saved: SavedInteractions['activeSelections']): Record<string, ActiveSelection> {
  const selections: Record<string, ActiveSelection> = {};
  for (const [sourceVisualId, selection] of Object.entries(saved ?? {})) {
    if (!isValidActiveSelection(selection) || !selection.selected_values.length) {continue;}
    selections[sourceVisualId] = {
      is_cleared_on_deselect: selection.is_cleared_on_deselect ?? true,
      mode: selection.mode ?? 'single',
      selected_values: [...selection.selected_values],
      selection_id: selection.selection_id,
      source_visual_id: selection.source_visual_id,
      ...(selection.target_entity && { target_entity: selection.target_entity }),
      target_field: selection.target_field,
    };
  }
  return selections;
}

function restoredDrills(saved: SavedInteractions['activeDrills'], declared: Record<string, ActiveDrill>): Record<string, ActiveDrill> {
  const drills: Record<string, ActiveDrill> = {};
  for (const [visualId, drill] of Object.entries(saved ?? {})) {
    if (!drill || typeof drill !== 'object') {continue;}
    const existing = declared[visualId];
    const levels = existing?.hierarchy_levels?.length
      ? existing.hierarchy_levels
      : (Array.isArray(drill.hierarchy_levels) ? [...drill.hierarchy_levels] : []);
    levels.forEach(validateField);
    drills[visualId] = {
      allow_drill_down: existing?.allow_drill_down ?? drill.allow_drill_down ?? true,
      allow_drill_up: existing?.allow_drill_up ?? drill.allow_drill_up ?? true,
      current_level_index: Math.max(0, Math.min(Number(drill.current_level_index ?? 0), levels.length - 1)),
      drill_id: existing?.drill_id ?? drill.drill_id ?? `drill_${visualId}`,
      drill_through_page_id: existing?.drill_through_page_id ?? drill.drill_through_page_id ?? null,
      hierarchy_levels: levels,
      target_visual_id: visualId,
    };
  }
  return drills;
}

export function restoreInteractions(engine: InteractionEngine, saved: SavedInteractions): InteractionState {
  return engine.restore(
    saved.targetPageId,
    restoredFilters(saved.activeFilters),
    restoredSelections(saved.activeSelections),
    (declared) => restoredDrills(saved.activeDrills, declared),
  );
}

interface ShownReport {
  readonly engine: InteractionEngine;
  readonly pageId: string;
  readonly parameterDefaults: Readonly<Record<string, unknown>>;
  readonly parameters: Readonly<Record<string, unknown>>;
  readonly payload: RuntimePayload;
}

function binds(visual: VisualSpec, target: Pick<FilterCondition, 'target_field' | 'target_entity'>): boolean {
  let resolved;
  try {resolved = filterTarget(target);} catch {return false;}
  const { field, entity } = resolved;
  const select = visual.query?.select;
  if (Array.isArray(select) && select.some((item) => item?.expression?.kind === 'field_ref'
    && item.expression.name === field && (!entity || item.expression.entity === entity))) {return true;}
  return Object.values(visual.data_roles ?? {}).some((ref) => ref === `field:${target.target_field}`
    && (!entity || target.target_field.startsWith(`${entity}.`) || visual.query?.from_datasource === entity));
}

type Visuals = ReadonlyMap<string, VisualSpec>;
type Navigators = ReturnType<typeof restoreNavigators>;

function keepVisual(visuals: Visuals, name: string, skipped: Set<string>) {
  if (visuals.has(name)) {return true;}
  skipped.add(missingVisual());
  return false;
}

function restoreDrills(restored: BookmarkSnapshot, { engine, pageId }: ShownReport, visuals: Visuals, skipped: Set<string>) {
  for (const [name, drill] of Object.entries(restored.activeDrills ?? {})) {
    const spec = visuals.get(name);
    const declared = engine.drillForVisual(name, pageId);
    const level = drill.hierarchy_levels[drill.current_level_index];
    if (!spec || !declared || (level !== undefined && !declared.hierarchy_levels.includes(level))) {
      skipped.add(spec ? visualCaption(spec) || tr('una jerarquía que ya no existe', 'a hierarchy that no longer exists') : missingVisual());
      delete restored.activeDrills?.[name];
    } else if (level !== undefined) {drill.current_level_index = declared.hierarchy_levels.indexOf(level);}
  }
}

function restoreAnalysis(restored: BookmarkSnapshot, visuals: Visuals, skipped: Set<string>) {
  for (const [name, analysis] of Object.entries(restored.analysis ?? {})) {
    const spec = visuals.get(name);
    if (spec?.kind !== 'decomposition_tree' || !analysis.tree) {continue;}
    const aliases = new Set(spec.explain_by?.map((field) => field.alias));
    const removed = new Set<string>();
    analysis.tree = analysis.tree.filter((node) => {
      if (aliases.has(node.alias) && (!node.parent || !removed.has(node.parent))) {return true;}
      removed.add(node.key);
      skipped.add(visualCaption(spec) || tr('un campo que ya no existe', 'a field that no longer exists'));
      return false;
    });
    if (removed.size) {delete analysis.path;}
  }
}

function restoreNavigators(restored: BookmarkSnapshot, { payload: { plan } }: ShownReport, visuals: Visuals, skipped: Set<string>) {
  const navigators = navigationContracts(plan.metadata).map(navigatorFromContract)
    .filter((nav) => nav !== undefined).filter((nav) => visuals.has(nav.sourceVisualId));
  for (const id of Object.keys(restored.navigatorSelections ?? {})) {
    if (!navigators.some((nav) => nav.navigationId === id)) {
      skipped.add(tr('un navegador que ya no existe', 'a navigator that no longer exists'));
      delete restored.navigatorSelections?.[id];
    }
  }
  return navigators;
}

function isSavedByReport(plan: RenderPlan, { filter_id: id, target_field: field }: FilterCondition) {
  const holds = (value: unknown): boolean => isObject(value) && (('filter_id' in value && value.filter_id === id && 'target_field' in value && value.target_field === field)
    || Object.values(value).some(holds));
  return interactionPages(plan.metadata).some(({ navigations }) => holds(navigations));
}

function restoreFilters(restored: BookmarkSnapshot, { payload: { plan, results }, pageId }: ShownReport, visuals: Visuals, navigators: Navigators, skipped: Set<string>) {
  for (const [id, filter] of Object.entries(restored.activeFilters)) {
    const source = filter.is_interactive_slicer ? visuals.get(filter.filter_id) : undefined;
    const navigator = navigators.find((nav) => `hierarchy-navigator:${nav.navigationId}` === filter.filter_id);
    const ref = source?.data_roles?.filter_target ?? source?.data_roles?.value;
    const label = source && visualCaption(source, ref);
    const targets = filter.target_visual_ids?.filter((name) => keepVisual(visuals, name, skipped));
    const drop = () => {
      delete restored.activeFilters[id];
      delete restored.slicerValues?.[filter.filter_id];
    };
    const validSource = navigator ? navigator.filter?.targetField === filter.target_field
      : filter.is_interactive_slicer ? source?.kind === 'slicer' && !hasInteractionsOff(plan, source) && binds(source, filter)
      : plan.visuals.some((visual) => binds(visual, filter)) || isSavedByReport(plan, filter);
    if (restored.targetPageId !== pageId && filter.scope !== 'workbook') {
      skipped.add(label || tr('un filtro de esa página', 'a filter on that page'));
      drop();
      continue;
    }
    if (!usableFilter(filter) || !validSource || (filter.target_visual_ids?.length && !targets?.length)) {
      skipped.add(label || tr('un filtro que ya no existe', 'a filter that no longer exists'));
      drop();
      continue;
    }
    if (targets) {filter.target_visual_ids = targets;}
    const options = source && ref && results.visuals[source.name]?.[ref];
    if (source && Array.isArray(options) && !results.row_limited?.includes(source.name)
      && !source.query?.offset
      && !(typeof source.query?.limit === 'number' && options.length >= source.query.limit)
      && options.every((item) => item === null || typeof item !== 'object')
      && source.selection_mode !== 'range' && source.slicer_style !== 'range' && source.selection_mode !== 'literal_list'
      && (filter.operator === 'equals' || filter.operator === 'in')) {
      const domain = new Set<unknown>(options);
      filter.values = filter.values?.filter((value) => {
        if (domain.has(value)) {return true;}
        skipped.add(`${label || tr('Filtro', 'Filter')} (${String(value)})`);
        return false;
      });
      if (!filter.values?.length) {drop();}
    }
  }
}

function restoreSelections(restored: BookmarkSnapshot, visuals: Visuals, skipped: Set<string>) {
  for (const [id, selection] of Object.entries(restored.activeSelections)) {
    if (!isValidActiveSelection(selection)) {continue;}
    const source = visuals.get(selection.source_visual_id);
    if (source && binds(source, selection)) {continue;}
    skipped.add(source ? visualCaption(source) || tr('un campo que ya no existe', 'a field that no longer exists') : missingVisual());
    delete restored.activeSelections[id];
  }
}

function restoreParameters(restored: BookmarkSnapshot, { payload: { plan } }: ShownReport, navigators: Navigators, skipped: Set<string>) {
  for (const [name, value] of Object.entries(restored.parameterStates)) {
    const control = plan.visuals.find((visual) => Object.values(visual.data_roles ?? {}).includes(`parameter:${name}`));
    const options = control?.parameter_domain?.options;
    const bound = navigators.some((nav) => Object.values(nav.selectionParameters).flat().includes(name));
    if (!control && !bound && !parameterTargets(plan, name).size) {
      skipped.add(tr('un parámetro que ya no existe', 'a parameter that no longer exists'));
      delete restored.parameterStates[name];
    } else if (options?.length) {
      const kept = [value].flat().filter((item) => {
        if (options.some((option) => option.value === item)) {return true;}
        skipped.add(control && visualCaption(control, `parameter:${name}`) || tr('un valor de parámetro', 'a parameter value'));
        return false;
      });
      if (Array.isArray(value) && (!value.length || kept.length)) {restored.parameterStates[name] = kept;}
      else if (!kept.length) {delete restored.parameterStates[name];}
    }
  }
}

function applicable(snapshot: BookmarkSnapshot, report: ShownReport) {
  const { engine, payload: { plan }, pageId } = report;
  const restored = structuredClone(snapshot);
  const skipped = new Set<string>();
  const visuals = new Map(plan.visuals.map((visual) => [visual.name, visual]));
  for (const map of [restored.analysis, restored.mapViews, restored.navigatorMarkSelections, restored.slicerValues]) {
    if (map) {for (const name of Object.keys(map)) {if (!keepVisual(visuals, name, skipped)) {delete map[name];}}}
  }
  const navigators = restoreNavigators(restored, report, visuals, skipped);
  restoreFilters(restored, report, visuals, navigators, skipped);
  restoreParameters(restored, report, navigators, skipped);
  restoreAnalysis(restored, visuals, skipped);
  if (snapshot.targetPageId === pageId) {
    restoreSelections(restored, visuals, skipped);
    restoreDrills(restored, report, visuals, skipped);
  } else {
    skipped.add(missingPage(plan, snapshot.targetPageId));
    const current = engine.getState();
    for (const [id, filter] of Object.entries(current.activeFilters)) {
      if (filter.scope !== 'workbook') {restored.activeFilters[id] = filter;}
    }
    restored.activeSelections = current.activeSelections;
    restored.activeDrills = current.activeDrills;
  }
  return { restored, skipped: [...skipped] };
}

export function restoreBookmark(saved: BookmarkSnapshot, report: ShownReport) {
  const { engine, pageId, parameterDefaults, parameters, payload } = report;
  const { restored: snapshot, skipped } = applicable(saved, report);
  const { plan, results } = payload;
  const state = restoreInteractions(engine, { ...snapshot, targetPageId: pageId });
  const slicers: Record<string, string> = { ...snapshot.slicerValues };
  for (const [filterId, filter] of Object.entries(state.activeFilters)) {
    if (filter.is_interactive_slicer && filter.values?.length) {
      slicers[filterId] = slicerShown(filter.target_field, filter.operator, filter.values);
    }
  }
  const nextParameters: Record<string, unknown> = { ...snapshot.parameterStates };
  const defaults: Record<string, unknown> = { ...parameterDefaults };
  for (const visual of plan.visuals) {
    const ref = visual.kind === 'slicer' ? visual.data_roles?.filter_target : undefined;
    const name = ref?.startsWith('parameter:') ? ref.slice('parameter:'.length) : '';
    const shown = ref && results.visuals[visual.name]?.[ref];
    if (name in nextParameters && !(name in parameters) && !(name in defaults) && shown !== undefined) {defaults[name] = shown;}
  }
  const affected = activeInteractionTargets(plan, state);
  for (const parameter of Object.keys({ ...parameters, ...nextParameters })) {
    for (const name of parameterTargets(plan, parameter)) {affected.add(name);}
  }
  return { affected, defaults, parameters: nextParameters, restored: snapshot, skipped, slicers };
}
