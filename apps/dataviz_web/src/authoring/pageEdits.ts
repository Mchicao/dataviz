import type { FilterCondition, InteractionIR, PageInteractionSpec } from '../interactions/types';
import { jsonEqual } from './jsonEqual';
import { addFilter, removeFilter, updateFilter } from './operations';
import type {
  Operation,
  PresentationIR,
  RemoteInteractionOperation,
  RemotePresentationOperation,
  SemanticModel,
} from './types';

export function newVisualIds(ir: PresentationIR, start: number, count: number): string[] {
  const taken = new Set(ir.pages.flatMap((page) => page.visuals.map((visual) => visual.visual_id)));
  const ids: string[] = [];
  for (let index = start; ids.length < count; index += 1) {
    if (!taken.has(`visual-${index}`)) {ids.push(`visual-${index}`);}
  }
  return ids;
}

export function removeScopes(model: SemanticModel, targets: string[]): Operation[] {
  const removed = new Set(targets.map((id) => id.toLowerCase()));
  return model.filters.flatMap((filter) => {
    const scopes = filter.applies_to ?? [];
    const kept = scopes.filter((scope) => !removed.has(scope.trim().toLowerCase().replace(/^(page|visual):\s*/, '$1:')));
    if (kept.length === scopes.length) {return [];}
    return [kept.length ? updateFilter({ ...filter, applies_to: kept }) : removeFilter(filter.name)];
  });
}

export function pruneInteractions(interaction: InteractionIR, presentation: PresentationIR, before?: PresentationIR): InteractionIR {
  const pages = new Map(presentation.pages.map((page) => [page.page_id, new Set(page.visuals.map((visual) => visual.visual_id))]));
  const everywhere = new Set([...pages.values()].flatMap((ids) => [...ids]));
  const removed = new Set(before?.pages.flatMap((page) => page.visuals
    .filter((item) => item.intent === 'slicer_filter' && !everywhere.has(item.visual_id)).map((item) => item.visual_id)));
  const keep = (item: FilterCondition) => !item.is_interactive_slicer
    || (!removed.has(item.filter_id) && !removed.has(item.filter_id.replace(/::\d+$/, '')));
  const retarget = <T extends { target_visual_ids?: string[] }>(items: readonly T[] | undefined, present: ReadonlySet<string>): T[] => (
    (items ?? []).flatMap((item) => {
      if (!item.target_visual_ids?.length) {return [item];}
      const targets = item.target_visual_ids.filter((id) => present.has(id));
      return targets.length > 0 ? [{ ...item, target_visual_ids: targets }] : [];
    })
  );
  const missingPage = (id: string | null | undefined) => Boolean(id) && !pages.has(id!);
  return {
    ...interaction,
    global_filters: retarget(interaction.global_filters?.filter(keep), everywhere),
    pages: (interaction.pages ?? []).flatMap((page): PageInteractionSpec[] => {
      const present = pages.get(page.page_id);
      if (!present) {return [];}
      return [{
        ...page,
        cross_filters: retarget(page.cross_filters?.filter((rule) => present.has(rule.source_visual_id)), present),
        drills: (page.drills ?? []).filter((drill) => present.has(drill.target_visual_id))
          .map((drill) => missingPage(drill.drill_through_page_id) ? { ...drill, drill_through_page_id: null } : drill),
        filters: retarget(page.filters?.filter(keep), present),
        navigations: (page.navigations ?? []).filter((action) => action.kind === 'bookmark' || !missingPage(action.target_page_id)),
        selections: (page.selections ?? []).filter((selection) => present.has(selection.source_visual_id)),
        tooltips: (page.tooltips ?? []).filter((tooltip) => present.has(tooltip.source_visual_id) && !missingPage(tooltip.target_page_id)),
      }];
    }),
  };
}

const VISUAL_KEYS = new Set(['source_visual_id', 'target_visual_id', 'target_visual_ids', 'trigger_source_id']);
const IDENTITY_KEYS = new Set(['action_id', 'drill_id', 'filter_id', 'rule_id', 'selection_id', 'tooltip_id']);

type Page = PresentationIR['pages'][number];
type Visual = Page['visuals'][number];
interface Head { model: SemanticModel; presentation_ir: PresentationIR; interaction_ir: InteractionIR }
interface Copied { presentation: PresentationIR; interaction: InteractionIR; semanticOps: Operation[] }

function renamer(ids: ReadonlyMap<string, string>, suffix: string) {
  const identity = (value: string): string => {
    const owner = [...ids.keys()].filter((id) => value === id || value.startsWith(`${id}::`)).sort((a, b) => b.length - a.length)[0];
    return owner === undefined ? `${value}::${suffix}` : `${ids.get(owner)}${value.slice(owner.length)}`;
  };
  return <T>(item: T): T => JSON.parse(JSON.stringify(item), (key: string, value: unknown) => {
    if (Array.isArray(value) && VISUAL_KEYS.has(key)) {return value.map((id: string) => ids.get(id) ?? id);}
    if (typeof value !== 'string') {return value;}
    return VISUAL_KEYS.has(key) ? ids.get(value) ?? value : IDENTITY_KEYS.has(key) ? identity(value) : value;
  }) as T;
}

function copyVisual(visual: Visual, id: string): Visual {
  return { ...visual, properties: { ...visual.properties, copied_from: visual.visual_id }, visual_id: id };
}

function copyFilters({ model, presentation_ir: ir }: Head, source: Page, ids: ReadonlyMap<string, string>, pageId?: string): Operation[] {
  const aliases = new Set([source.page_id, source.name, source.display_name, String(ir.pages.indexOf(source) + 1)].map((alias) => alias.toLowerCase()));
  const visuals = new Map([...ids].map(([from, to]) => [from.toLowerCase(), to]));
  const names = new Set(model.filters.map((filter) => filter.name));
  return model.filters.flatMap((filter) => {
    const scopes = (filter.applies_to ?? []).map((scope) => scope.trim().toLowerCase());
    if (scopes.includes('report') || scopes.includes('workbook')) {return [];}
    const onPage = scopes.some((scope) => aliases.has(scope.replace(/^page:\s*/, '')));
    const copied = onPage
      ? pageId ? [`page:${pageId}`] : []
      : scopes.flatMap((scope) => {
        const id = scope.startsWith('visual:') ? visuals.get(scope.slice('visual:'.length).trim()) : undefined;
        return id ? [`visual:${id}`] : [];
      });
    if (copied.length === 0) {return [];}
    let index = 2;
    while (names.has(`${filter.name}_${index}`)) {index += 1;}
    const name = `${filter.name}_${index}`;
    names.add(name);
    return [addFilter({ ...filter, applies_to: copied, name })];
  });
}

function extendTargets<T extends { target_visual_ids?: string[] }>(item: T, ids: ReadonlyMap<string, string>): T {
  const added = (item.target_visual_ids ?? []).flatMap((id) => ids.get(id) ?? []);
  return added.length > 0 ? { ...item, target_visual_ids: [...item.target_visual_ids!, ...added] } : item;
}

function filterForPage(filter: FilterCondition, rename: ReturnType<typeof renamer>): FilterCondition[] {
  if (filter.scope !== 'workbook' || filter.target_visual_ids?.length) {return [rename(filter)];}
  return filter.is_interactive_slicer ? [{ ...rename(filter), scope: 'page' }] : [];
}

const ownsFilter = (id: string, filter: FilterCondition) => filter.filter_id === id || filter.filter_id.startsWith(`${id}::`);

export function duplicatePage(head: Head, source: Page, pageId: string, displayName: string): Copied {
  const { presentation_ir: presentation, interaction_ir: interaction } = head;
  const fresh = newVisualIds(presentation, 1, source.visuals.length);
  const ids = new Map(source.visuals.map((visual, index) => [visual.visual_id, fresh[index]]));
  const rename = renamer(ids, pageId);
  const copied = (interaction.pages ?? []).filter((page) => page.page_id === source.page_id).map((page) => ({
    ...rename(page),
    filters: (page.filters ?? []).flatMap((filter) => filterForPage(filter, rename)),
    page_id: pageId,
  }));
  const page = {
    ...source,
    display_name: displayName,
    name: pageId,
    page_id: pageId,
    properties: { ...source.properties },
    visuals: source.visuals.map((visual) => copyVisual(visual, ids.get(visual.visual_id)!)),
  };
  return {
    interaction: {
      ...interaction,
      global_filters: (interaction.global_filters ?? []).map((filter) => extendTargets(filter, ids)),
      pages: [...(interaction.pages ?? []), ...copied],
    },
    presentation: { ...presentation, pages: [...presentation.pages, page] },
    semanticOps: copyFilters(head, source, ids, pageId),
  };
}

function pasteInteractions(
  interaction: InteractionIR,
  presentation: PresentationIR,
  [source, target]: readonly [Page, Page],
  [from, to]: readonly [string, string],
): PageInteractionSpec[] {
  const pages = interaction.pages ?? [];
  const page = pages.find((item) => item.page_id === source.page_id);
  if (!page) {return pages;}
  const rename = renamer(new Map([[from, to]]), to);
  const copied = {
    cross_filters: (page.cross_filters ?? []).filter((rule) => rule.source_visual_id === from).map((rule) => rename(rule)),
    drills: (page.drills ?? []).filter((drill) => drill.target_visual_id === from).map((drill) => rename(drill)),
    filters: (page.filters ?? []).flatMap((filter) => {
      if (ownsFilter(from, filter)) {return filterForPage(filter, rename);}
      return !filter.is_interactive_slicer && filter.target_visual_ids?.includes(from) ? [{ ...rename(filter), target_visual_ids: [to] }] : [];
    }),
    navigations: (page.navigations ?? []).filter((action) => action.trigger_source_id === from).map((action) => rename(action)),
    selections: (page.selections ?? []).filter((selection) => selection.source_visual_id === from).map((selection) => rename(selection)),
    tooltips: (page.tooltips ?? []).filter((tooltip) => tooltip.source_visual_id === from).map((tooltip) => rename(tooltip)),
  };
  const [added] = pruneInteractions({ pages: [{ ...copied, page_id: target.page_id }], schema_version: interaction.schema_version }, presentation).pages!;
  const keys = Object.keys(copied) as (keyof typeof copied)[];
  if (keys.every((key) => !added[key]?.length)) {return pages;}
  const current = pages.find((item) => item.page_id === target.page_id);
  if (!current) {return [...pages, added];}
  const joined = Object.fromEntries(keys.map((key) => [key, [...current[key] ?? [], ...added[key] ?? []]]));
  return pages.map((item) => item === current ? { ...current, ...joined } : item);
}

export function duplicateVisual(
  head: Head,
  source: Page,
  visual: Visual,
  changes: { geometry: Pick<Visual['geometry'], 'height' | 'width' | 'x' | 'y'>; name: string; title: string },
  target = source,
): Copied & { visualId: string } {
  const { presentation_ir: presentation, interaction_ir: interaction } = head;
  const from = visual.visual_id;
  const [visualId] = newVisualIds(presentation, target.visuals.length + 1, 1);
  const ids = new Map([[from, visualId]]);
  const rename = renamer(ids, visualId);
  const withCopies = <T>(items: readonly T[] | undefined, belongs: (item: T) => boolean): T[] => (
    (items ?? []).flatMap((item) => belongs(item) ? [item, rename(item)] : [item])
  );
  const base = copyVisual(visual, visualId);
  const copy: Visual = {
    ...base,
    geometry: { ...base.geometry, ...changes.geometry },
    properties: { ...base.properties, editor_name: changes.name },
    title: changes.title,
  };
  const pasted = {
    ...presentation,
    pages: presentation.pages.map((page) => page === target ? { ...page, visuals: [...page.visuals, copy] } : page),
  };
  return {
    interaction: {
      ...interaction,
      global_filters: (interaction.global_filters ?? []).map((filter) => extendTargets(filter, ids)),
      pages: source === target ? interaction.pages?.map((page) => page.page_id === source.page_id ? {
        ...page,
        cross_filters: (page.cross_filters ?? []).flatMap((rule) => (
          rule.source_visual_id === from ? [rule, rename(rule)] : [extendTargets(rule, ids)]
        )),
        drills: withCopies(page.drills, (drill) => drill.target_visual_id === from),
        filters: (page.filters ?? []).flatMap((filter) => {
          if (filter.scope === 'visual' && filter.target_visual_ids?.includes(from)) {return [filter, { ...rename(filter), target_visual_ids: [visualId] }];}
          return ownsFilter(from, filter) ? [filter, rename(filter)] : [extendTargets(filter, ids)];
        }),
        navigations: withCopies(page.navigations, (action) => action.trigger_source_id === from),
        selections: withCopies(page.selections, (selection) => selection.source_visual_id === from),
        tooltips: withCopies(page.tooltips, (tooltip) => tooltip.source_visual_id === from),
      } : page) : pasteInteractions(interaction, pasted, [source, target], [from, visualId]),
    },
    presentation: pasted,
    semanticOps: copyFilters(head, target, ids),
    visualId,
  };
}

function changesBetween<T>(before: readonly T[], after: readonly T[], idOf: (item: T) => string) {
  const previous = new Map(before.map((item) => [idOf(item), item]));
  const kept = new Set(after.map(idOf));
  return [
    ...[...previous.keys()].filter((name) => !kept.has(name)).map((name) => ({ kind: 'remove' as const, name, payload: null })),
    ...after.filter((item) => !jsonEqual(previous.get(idOf(item)), item))
      .map((item) => ({ kind: previous.has(idOf(item)) ? 'update' as const : 'add' as const, name: idOf(item), payload: item })),
  ];
}

export function pageOperations(before: PresentationIR, after: PresentationIR): RemotePresentationOperation[] {
  const order = before.pages.map((page) => page.page_id);
  const positions = after.pages.map((page) => order.indexOf(page.page_id));
  const moved = positions.findIndex((position, index) => position <= (index ? positions[index - 1] : -1));
  const kept = moved === -1 ? after.pages.length : moved;
  return [
    ...changesBetween(before.pages, after.pages.slice(0, kept), (page) => page.page_id),
    ...after.pages.slice(kept).map((page) => ({ kind: 'add' as const, name: page.page_id, payload: page })),
  ].map((change) => ({ ...change, target: 'page' }));
}

export function interactionOperations(before: InteractionIR, after: InteractionIR): RemoteInteractionOperation[] {
  return [
    ...changesBetween(before.global_filters ?? [], after.global_filters ?? [], (filter) => filter.filter_id)
      .map((change) => ({ ...change, target: 'global_filter' as const })),
    ...changesBetween(before.pages ?? [], after.pages ?? [], (page) => page.page_id)
      .map((change) => ({ ...change, target: 'page' as const })),
  ];
}
