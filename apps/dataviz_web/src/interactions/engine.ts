import { filterTarget, validateField, validateFilter } from './filterRules';
import { INTERACTION_IR_SCHEMA_VERSION } from './types';
import type {
  ActiveDrill,
  AllowlistedQueryPredicate,
  DrillSpec,
  FilterCondition,
  InteractionIR,
  InteractionState,
  PageInteractionSpec,
  SavedSort,
  SelectedField,
} from './types';

const MAX_NAVIGATION_HISTORY = 100;

type PageState = Pick<InteractionState, 'activeFilters' | 'activeSelections' | 'activeDrills' | 'activeSorts'>;
type CrossFilterRules = NonNullable<PageInteractionSpec['cross_filters']>;
type IndexedPage = Omit<PageInteractionSpec, 'drills'> & { drills: ReadonlyMap<string, DrillSpec> };

const filterOwner = ({ filter_id: id, scope, target_visual_ids: targets }: FilterCondition): string => (scope === 'visual' ? targets?.[0] : undefined) ?? id;

const filters = (rule: CrossFilterRules[number]): boolean => (rule.behavior ?? 'filter') === 'filter';

function isSwitchedOff(filter: FilterCondition, rules: CrossFilterRules): boolean {
  if (!filter.is_interactive_slicer || filter.target_visual_ids?.length) {return false;}
  const owner = filter.filter_id.replace(/::\d+$/, '');
  const own = rules.filter(({ source_visual_id: source }) => source === filter.filter_id || source === owner);
  return own.length > 0 && !own.some(filters);
}

function activeDrill(drill: DrillSpec): ActiveDrill {
  return {
    allow_drill_down: drill.allow_drill_down ?? true,
    allow_drill_up: drill.allow_drill_up ?? true,
    current_level_index: drill.current_level_index ?? 0,
    drill_id: drill.drill_id,
    drill_through_page_id: drill.drill_through_page_id ?? null,
    hierarchy_levels: [...(drill.hierarchy_levels ?? [])],
    target_visual_id: drill.target_visual_id,
  };
}

export class InteractionEngine {
  private readonly pages: ReadonlyMap<string, IndexedPage>;
  private state: InteractionState;
  private pageStates = new Map<string, PageState>();

  constructor(ir: InteractionIR, initialPageId?: string) {
    if (!ir || ir.schema_version !== INTERACTION_IR_SCHEMA_VERSION) {
      const received = ir?.schema_version;
      throw new Error(
        `Incompatible Interaction IR schema_version: expected "${INTERACTION_IR_SCHEMA_VERSION}", got "${received}"`,
      );
    }

    const pages = ir.pages ?? [];
    this.pages = new Map(pages.map((page) => [page.page_id, {
      ...page, drills: new Map(page.drills?.map((drill) => [drill.target_visual_id, drill])),
    }]));
    const currentPageId = initialPageId ?? pages[0]?.page_id ?? 'default';

    this.state = {
      activeDrills: {},
      activeFilters: {},
      activeSelections: {},
      activeTooltip: null,
      currentPageId,
      navigationHistory: [currentPageId],
    };

    this.initializePageInteractions(currentPageId);
  }

  public getState(): InteractionState {
    return structuredClone(this.state);
  }

  public drillForVisual(visualId: string, pageId: string): ActiveDrill | undefined {
    const drills = pageId === this.state.currentPageId ? this.state.activeDrills : this.pageStates.get(pageId)?.activeDrills;
    const drill = drills ? drills[visualId] : this.pages.get(pageId)?.drills.get(visualId);
    return drill && activeDrill(drill);
  }

  public sortForVisual(visualId: string, pageId: string): readonly unknown[] | undefined {
    return (pageId === this.state.currentPageId ? this.state : this.pageStates.get(pageId))?.activeSorts?.[visualId];
  }

  public applySort({ visual_id: id, sort_by: sort }: SavedSort): void {
    this.state.activeSorts = { ...this.state.activeSorts, [id]: sort };
  }

  public pageFilter(filterId: string, pageId: string): FilterCondition | null | undefined {
    const page = pageId === this.state.currentPageId ? this.state : this.pageStates.get(pageId);
    return page && (page.activeFilters[filterId] ?? null);
  }

  private initializePageInteractions(pageId: string): void {
    const page = this.pages.get(pageId);
    if (!page) {return;}

    if (page.filters) {
      for (const filter of page.filters) {
        validateFilter(filter);
        this.state.activeFilters[filter.filter_id] = {
          ...filter,
          scope: filter.scope ?? 'page',
        };
      }
    }

    for (const [visualId, drill] of page.drills) {
      this.state.activeDrills[visualId] = activeDrill(drill);
    }
  }

  private activatePage(pageId: string): void {
    const pageFilters: Record<string, FilterCondition> = {};
    const workbookFilters: Record<string, FilterCondition> = {};
    for (const [id, filter] of Object.entries(this.state.activeFilters)) {
      if (filter.scope === 'workbook') {
        workbookFilters[id] = filter;
      } else {
        pageFilters[id] = filter;
      }
    }
    this.pageStates.set(this.state.currentPageId, {
      activeDrills: this.state.activeDrills,
      activeFilters: pageFilters,
      activeSelections: this.state.activeSelections,
      activeSorts: this.state.activeSorts,
    });

    const saved = this.pageStates.get(pageId);
    this.state.currentPageId = pageId;
    this.state.activeFilters = { ...workbookFilters, ...saved?.activeFilters };
    this.state.activeSelections = saved?.activeSelections ?? {};
    this.state.activeDrills = saved?.activeDrills ?? {};
    this.state.activeSorts = saved?.activeSorts;
    this.state.activeTooltip = null;
    if (!saved) {this.initializePageInteractions(pageId);}
  }

  public select(
    sourceVisualId: string,
    targetField: string,
    value: unknown,
    targetEntity?: string,
    otherFields: readonly SelectedField[] = [],
  ): InteractionState {
    validateField(targetField);
    for (const { target_field: field } of otherFields) {validateField(field);}

    const { activeSelections } = this.state;
    const existing = activeSelections[sourceVisualId];
    const others = Object.entries(activeSelections)
      .filter(([key, selection]) => key !== sourceVisualId && selection.source_visual_id === sourceVisualId);
    const isSameMark = others.length === otherFields.length && otherFields.every((field) => others.some(([, selection]) => (
      selection.target_field === field.target_field && selection.target_entity === field.target_entity
      && selection.selected_values[0] === field.value
    )));
    const isClearedOnDeselect = existing?.is_cleared_on_deselect ?? true;
    const isCleared = isClearedOnDeselect && isSameMark && existing?.target_field === targetField && existing.target_entity === targetEntity
      && existing.selected_values.length === 1 && existing.selected_values[0] === value;

    for (const key of [sourceVisualId, ...others.map(([key]) => key)]) {delete activeSelections[key];}
    if (isCleared) {return this.getState();}
    const fields = [{ target_entity: targetEntity, target_field: targetField, value }, ...otherFields];
    for (const [index, { target_entity, target_field, value: selected }] of fields.entries()) {
      const suffix = index ? `::field:${index}` : '';
      activeSelections[`${sourceVisualId}${suffix}`] = {
        is_cleared_on_deselect: isClearedOnDeselect,
        mode: 'single',
        selected_values: [selected],
        selection_id: `sel_${sourceVisualId}${suffix}`,
        source_visual_id: sourceVisualId,
        ...(target_entity && { target_entity }),
        target_field,
      };
    }
    return this.getState();
  }

  public applyFilter(filter: FilterCondition): InteractionState {
    validateFilter(filter);
    this.state.activeFilters[filter.filter_id] = {
      ...filter,
      scope: filter.scope ?? 'page',
    };
    return this.getState();
  }

  public removeFilter(filterId: string): InteractionState {
    delete this.state.activeFilters[filterId];
    return this.getState();
  }

  public drill(targetVisualId: string, step: 1 | -1): void {
    const drill = this.state.activeDrills[targetVisualId];
    if (drill && (step > 0 ? drill.allow_drill_down : drill.allow_drill_up)) {
      drill.current_level_index = Math.max(0, Math.min(drill.current_level_index + step, drill.hierarchy_levels.length - 1));
    }
  }

  public showTooltip(sourceVisualId: string): InteractionState {
    const page = this.pages.get(this.state.currentPageId);
    const spec = page?.tooltips?.find((t) => t.source_visual_id === sourceVisualId);

    this.state.activeTooltip = {
      fields: spec?.fields ? [...spec.fields] : [],
      kind: spec?.kind ?? 'default',
      source_visual_id: sourceVisualId,
      target_page_id: spec?.target_page_id ?? null,
      tooltip_id: spec?.tooltip_id ?? `tt_${sourceVisualId}`,
    };

    return this.getState();
  }

  public hideTooltip(): InteractionState {
    this.state.activeTooltip = null;
    return this.getState();
  }

  public restore(
    pageId: string,
    activeFilters: InteractionState['activeFilters'],
    activeSelections: InteractionState['activeSelections'],
    restoredDrills: (declared: InteractionState['activeDrills']) => InteractionState['activeDrills'],
  ): InteractionState {
    this.goTo(pageId);
    this.state.activeTooltip = null;
    this.state.activeDrills = {};
    this.initializePageInteractions(pageId);
    this.state.activeFilters = activeFilters;
    this.state.activeSelections = activeSelections;
    this.state.activeSorts = undefined;
    Object.assign(this.state.activeDrills, restoredDrills(this.state.activeDrills));
    return this.getState();
  }

  public goTo(pageId: string): InteractionState {
    if (pageId !== this.state.currentPageId) {
      this.activatePage(pageId);
      const history = this.state.navigationHistory;
      history.push(pageId);
      if (history.length > MAX_NAVIGATION_HISTORY) {history.shift();}
    }
    return this.getState();
  }

  public goBack(): InteractionState {
    const history = this.state.navigationHistory;
    if (history.length > 1) {
      history.pop();
      this.activatePage(history[history.length - 1]);
    }
    return this.getState();
  }

  public clearFilters(restore?: true | readonly string[]): InteractionState {
    const includes = (id: string) => !restore || restore === true || restore.includes(id);
    this.state.activeFilters = Object.fromEntries(Object.entries(this.state.activeFilters).filter(([, filter]) =>
      filter.scope === 'workbook' || !includes(filterOwner(filter))));
    this.state.activeSelections = Object.fromEntries(Object.entries(this.state.activeSelections).filter(([, selection]) =>
      !includes(selection.source_visual_id)));
    this.state.activeSorts = Object.fromEntries(Object.entries(this.state.activeSorts ?? {}).filter(([id]) => !includes(id)));
    if (restore) {
      for (const filter of this.pages.get(this.state.currentPageId)?.filters ?? []) {
        if (filter.scope !== 'workbook' && includes(filter.filter_id)) {this.applyFilter(filter);}
      }
    }
    return this.getState();
  }

  public clearSlicers(): InteractionState {
    this.state.activeFilters = Object.fromEntries(Object.entries(this.state.activeFilters).filter(([, filter]) => !filter.is_interactive_slicer));
    return this.getState();
  }

  private appendPredicates(
    predicates: AllowlistedQueryPredicate[],
    targetVisualId: string,
    targetPageId: string,
    pageId: string,
    state: PageState,
    skippedFilters?: ReadonlySet<string>,
  ): void {
    const local = pageId === targetPageId;
    const crossFilterRules = this.pages.get(pageId)?.cross_filters ?? [];
    for (const filter of Object.values(state.activeFilters)) {
      if (skippedFilters?.has(filter.filter_id)) {continue;}
      const applies = filter.target_visual_ids?.length
        ? filter.target_visual_ids.includes(targetVisualId)
        : filter.scope === 'workbook' || (local && !isSwitchedOff(filter, crossFilterRules));
      if (applies) {
        predicates.push({
          ...filterTarget(filter),
          operator: filter.operator,
          source: 'filter',
          values: filter.values ? [...filter.values] : [],
        });
      }
    }

    for (const selection of Object.values(state.activeSelections)) {
      if (
        selection.source_visual_id !== targetVisualId &&
        selection.selected_values.length > 0
      ) {
        const rules = crossFilterRules.filter((rule) => rule.source_visual_id === selection.source_visual_id);
        const targeted = rules.filter((rule) => rule.target_visual_ids?.includes(targetVisualId));
        const matching = targeted.length || !local ? targeted : rules.filter((rule) => !rule.target_visual_ids?.length);
        if (matching.length ? matching.some(filters) : local && !rules.length) {
          predicates.push({
            ...(selection.target_entity ? filterTarget(selection) : { field: selection.target_field }),
            operator: selection.mode === 'range' ? 'between' : 'in',
            source: 'cross_filter',
            values: [...selection.selected_values],
          });
        }
      }
    }
  }

  public generateAllowlistedQueries(
    targetVisualId: string,
    targetPageId = this.state.currentPageId,
    skippedFilters?: ReadonlySet<string>,
  ): AllowlistedQueryPredicate[] {
    const predicates: AllowlistedQueryPredicate[] = [];
    this.appendPredicates(predicates, targetVisualId, targetPageId, this.state.currentPageId, this.state, skippedFilters);
    for (const [pageId, saved] of this.pageStates) {
      if (pageId !== this.state.currentPageId) {
        this.appendPredicates(predicates, targetVisualId, targetPageId, pageId, saved, skippedFilters);
      }
    }

    return predicates.sort((a, b) => {
      const fieldCmp = a.field.localeCompare(b.field);
      if (fieldCmp !== 0) {return fieldCmp;}
      return a.operator.localeCompare(b.operator);
    });
  }
}
