import { INTERACTION_IR_SCHEMA_VERSION, validateInteractionValues } from './types';
import type {
  ActiveDrill,
  ActiveSelection,
  AllowlistedQueryPredicate,
  DrillSpec,
  FilterCondition,
  FilterOperator,
  InteractionIR,
  InteractionState,
  NavigationAction,
  PageInteractionSpec,
  QueryAllowlistPolicy,
  SelectionMode,
} from './types';

const MAX_NAVIGATION_HISTORY = 100;

function filterTarget(filter: FilterCondition): Pick<AllowlistedQueryPredicate, 'entity' | 'field'> {
  const field = filter.target_field;
  if (filter.target_entity) {
    const entity = filter.target_entity;
    return { entity, field: field.startsWith(`${entity}.`) ? field.slice(entity.length + 1) : field };
  }
  const dot = field.indexOf('.');
  if (dot === -1) {return { field };}
  if (!dot || dot !== field.lastIndexOf('.') || dot === field.length - 1) {
    throw new Error('Ambiguous qualified filter target');
  }
  return { entity: field.slice(0, dot), field: field.slice(dot + 1) };
}

export const ALLOWED_FILTER_OPERATORS: readonly FilterOperator[] = [
  'equals',
  'not_equals',
  'in',
  'not_in',
  'greater_than',
  'less_than',
  'between',
  'is_not_null',
  'relative_date',
  'contains',
  'not_contains',
  'starts_with',
  'not_starts_with',
  'ends_with',
  'not_ends_with',
  'top_n',
] as const;

export interface RestorableInteractionSnapshot {
  readonly targetPageId: string;
  readonly activeFilters?: Record<string, FilterCondition>;
  readonly activeSelections?: Record<string, unknown>;
  readonly activeDrills?: Record<string, ActiveDrill>;
}

type PageState = Pick<InteractionState, 'activeFilters' | 'activeSelections' | 'activeDrills'>;
type IndexedPage = Omit<PageInteractionSpec, 'drills'> & { drills: ReadonlyMap<string, DrillSpec> };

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
  private policy: QueryAllowlistPolicy;
  private state: InteractionState;
  private pageStates = new Map<string, PageState>();

  constructor(
    ir: InteractionIR,
    initialPageId?: string,
    policy: QueryAllowlistPolicy = {},
  ) {
    if (!ir || ir.schema_version !== INTERACTION_IR_SCHEMA_VERSION) {
      const received = ir?.schema_version;
      throw new Error(
        `Incompatible Interaction IR schema_version: expected "${INTERACTION_IR_SCHEMA_VERSION}", got "${received}"`,
      );
    }

    this.policy = policy;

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

    this.initializeGlobalFilters(ir.global_filters ?? []);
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

  private rememberPage(pageId: string): void {
    const history = this.state.navigationHistory;
    history.push(pageId);
    if (history.length > MAX_NAVIGATION_HISTORY) {history.shift();}
  }

  private initializeGlobalFilters(filters: FilterCondition[]): void {
    for (const filter of filters) {
      this.validateFilterPolicy(filter);
      this.state.activeFilters[filter.filter_id] = {
        ...filter,
        scope: filter.scope ?? 'workbook',
      };
    }
  }

  private initializePageInteractions(pageId: string): void {
    const page = this.pages.get(pageId);
    if (!page) {return;}

    if (page.filters) {
      for (const filter of page.filters) {
        this.validateFilterPolicy(filter);
        this.state.activeFilters[filter.filter_id] = {
          ...filter,
          scope: filter.scope ?? 'page',
        };
      }
    }

    if (page.selections) {
      for (const sel of page.selections) {
        this.state.activeSelections[sel.source_visual_id] = {
          is_cleared_on_deselect: sel.is_cleared_on_deselect ?? true,
          mode: sel.mode ?? 'single',
          selected_values: sel.selected_values ? [...sel.selected_values] : [],
          selection_id: sel.selection_id,
          source_visual_id: sel.source_visual_id,
          target_field: sel.target_field,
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
    });

    const saved = this.pageStates.get(pageId);
    this.state.currentPageId = pageId;
    this.state.activeFilters = { ...workbookFilters, ...saved?.activeFilters };
    this.state.activeSelections = saved?.activeSelections ?? {};
    this.state.activeDrills = saved?.activeDrills ?? {};
    this.state.activeTooltip = null;
    if (!saved) {this.initializePageInteractions(pageId);}
  }

  private validateFilterPolicy(filter: FilterCondition): void {
    this.validateField(filter.target_field);
    this.validateOperator(filter.operator);
    validateInteractionValues(filter.operator, filter.values);
    const { entity, field } = filterTarget(filter);
    if (!field) {throw new Error('Filter field is required');}
    if (entity && (this.policy.deniedFields?.includes(field) ||
      this.policy.deniedFields?.includes(`${entity}.${field}`))) {
      throw new Error('Filter target is explicitly denied by policy');
    }
    if (entity && this.policy.allowedDatasources?.length && !this.policy.allowedDatasources.includes(entity)) {
      throw new Error('Filter datasource is not in the allowlist policy');
    }
  }

  private validateField(field: string): void {
    if (!field || typeof field !== 'string') {
      throw new Error('Field name must be a non-empty string');
    }

    if (
      this.policy.deniedFields &&
      this.policy.deniedFields.includes(field)
    ) {
      throw new Error(`Field '${field}' is explicitly denied by policy`);
    }

    if (
      this.policy.allowedFields &&
      this.policy.allowedFields.length > 0 &&
      !this.policy.allowedFields.includes(field)
    ) {
      throw new Error(`Field '${field}' is not in the allowlist policy`);
    }
  }

  private validateOperator(operator: FilterOperator): void {
    if (!ALLOWED_FILTER_OPERATORS.includes(operator)) {
      throw new Error(`Filter operator '${operator}' is not allowed`);
    }

    if (
      this.policy.allowedOperators &&
      this.policy.allowedOperators.length > 0 &&
      !this.policy.allowedOperators.includes(operator)
    ) {
      throw new Error(`Operator '${operator}' is not permitted by policy`);
    }
  }

  public select(
    sourceVisualId: string,
    targetField: string,
    values: unknown[],
    mode: SelectionMode = 'single',
    selectionId = `sel_${sourceVisualId}`,
  ): InteractionState {
    this.validateField(targetField);

    const existing = this.state.activeSelections[sourceVisualId];
    const isClearedOnDeselect = existing?.is_cleared_on_deselect ?? true;
    let nextValues: unknown[] = [];

    switch (mode) {
      case 'single': {
        const val = values[0];
        if (
          isClearedOnDeselect &&
          existing &&
          existing.selected_values.length === 1 &&
          existing.selected_values[0] === val
        ) {
          nextValues = [];
        } else {
          nextValues = val === undefined ? [] : [val];
        }
        break;
      }
      case 'multi': {
        const currentSet = new Set(existing ? existing.selected_values : []);
        for (const val of values) {
          if (currentSet.has(val)) {
            currentSet.delete(val);
          } else {
            currentSet.add(val);
          }
        }
        nextValues = [...currentSet];
        break;
      }
      case 'range': {
        if (values.length !== 2) {
          throw new Error('Range selection mode requires exactly 2 values [min, max]');
        }
        nextValues = [...values];
        break;
      }
      case 'literal_list': {
        nextValues = [...values];
        break;
      }
      default: {
        throw new Error(`Unsupported selection mode '${mode}'`);
      }
    }

    this.state.activeSelections[sourceVisualId] = {
      is_cleared_on_deselect: isClearedOnDeselect,
      mode,
      selected_values: nextValues,
      selection_id: selectionId,
      source_visual_id: sourceVisualId,
      target_field: targetField,
    };

    return this.getState();
  }

  public clearSelection(sourceVisualId: string): InteractionState {
    if (this.state.activeSelections[sourceVisualId]) {
      this.state.activeSelections[sourceVisualId].selected_values = [];
    }
    return this.getState();
  }

  public applyFilter(filter: FilterCondition): InteractionState {
    this.validateFilterPolicy(filter);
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

  public drillDown(targetVisualId: string): InteractionState {
    const drill = this.state.activeDrills[targetVisualId];
    if (!drill) {
      throw new Error(`No drill specification found for visual '${targetVisualId}'`);
    }
    if (!drill.allow_drill_down) {
      throw new Error(`Drill down is disabled for visual '${targetVisualId}'`);
    }
    if (drill.current_level_index >= drill.hierarchy_levels.length - 1) {
      return this.getState();
    }

    drill.current_level_index += 1;
    return this.getState();
  }

  public drillUp(targetVisualId: string): InteractionState {
    const drill = this.state.activeDrills[targetVisualId];
    if (!drill) {
      throw new Error(`No drill specification found for visual '${targetVisualId}'`);
    }
    if (!drill.allow_drill_up) {
      throw new Error(`Drill up is disabled for visual '${targetVisualId}'`);
    }
    if (drill.current_level_index <= 0) {
      return this.getState();
    }

    drill.current_level_index -= 1;
    return this.getState();
  }

  public drillThrough(
    sourceVisualId: string,
    targetPageId?: string,
  ): InteractionState {
    const drill = this.state.activeDrills[sourceVisualId];
    const pageId = targetPageId ?? drill?.drill_through_page_id;
    if (!pageId) {
      throw new Error(`Drill-through target page not specified for visual '${sourceVisualId}'`);
    }
    return this.navigate({
      action_id: `nav_drill_${sourceVisualId}`,
      kind: 'page_nav',
      target_page_id: pageId,
      trigger_source_id: sourceVisualId,
    });
  }

  public showTooltip(
    sourceVisualId: string,
    dataPoint?: Record<string, unknown>,
  ): InteractionState {
    const page = this.pages.get(this.state.currentPageId);
    const spec = page?.tooltips?.find((t) => t.source_visual_id === sourceVisualId);

    this.state.activeTooltip = {
      dataPoint,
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

  public restoreSnapshot(snapshot: RestorableInteractionSnapshot): InteractionState {
    const targetPage = snapshot.targetPageId || this.state.currentPageId;

    const validatedFilters: Record<string, FilterCondition> = {};
    if (snapshot.activeFilters) {
      for (const [filterId, filter] of Object.entries(snapshot.activeFilters)) {
        this.validateFilterPolicy(filter);
        validatedFilters[filterId] = {
          ...structuredClone(filter),
          scope: filter.scope ?? 'page',
        };
      }
    }

    const validatedSelections: Record<string, ActiveSelection> = {};
    if (snapshot.activeSelections) {
      for (const [sourceVisualId, rawSel] of Object.entries(snapshot.activeSelections)) {
        if (!rawSel || typeof rawSel !== 'object') {continue;}
        const sel = rawSel as Partial<ActiveSelection>;
        if (typeof sel.target_field !== 'string' || !Array.isArray(sel.selected_values)) {continue;}
        this.validateField(sel.target_field);
        validatedSelections[sourceVisualId] = {
          is_cleared_on_deselect: sel.is_cleared_on_deselect ?? true,
          mode: sel.mode ?? 'single',
          selected_values: [...sel.selected_values],
          selection_id: sel.selection_id ?? `sel_${sourceVisualId}`,
          source_visual_id: sel.source_visual_id ?? sourceVisualId,
          target_field: sel.target_field,
        };
      }
    }

    if (targetPage === this.state.currentPageId) {
      this.state.activeTooltip = null;
    } else {
      this.activatePage(targetPage);
      this.rememberPage(targetPage);
    }

    this.state.activeSelections = {};
    this.state.activeDrills = {};
    this.initializePageInteractions(targetPage);

    this.state.activeFilters = validatedFilters;
    for (const [sourceVisualId, sel] of Object.entries(validatedSelections)) {
      this.state.activeSelections[sourceVisualId] = sel;
    }

    if (snapshot.activeDrills) {
      for (const [visualId, savedDrill] of Object.entries(snapshot.activeDrills)) {
        if (!savedDrill || typeof savedDrill !== 'object') {continue;}
        const existing = this.state.activeDrills[visualId];
        const levels = existing?.hierarchy_levels?.length
          ? existing.hierarchy_levels
          : (Array.isArray(savedDrill.hierarchy_levels) ? [...savedDrill.hierarchy_levels] : []);
        for (const field of levels) {
          this.validateField(field);
        }
        const maxIndex = Math.max(0, levels.length - 1);
        const clampedIndex = Math.max(0, Math.min(Number(savedDrill.current_level_index ?? 0), maxIndex));
        this.state.activeDrills[visualId] = {
          allow_drill_down: existing?.allow_drill_down ?? savedDrill.allow_drill_down ?? true,
          allow_drill_up: existing?.allow_drill_up ?? savedDrill.allow_drill_up ?? true,
          current_level_index: clampedIndex,
          drill_id: existing?.drill_id ?? savedDrill.drill_id ?? `drill_${visualId}`,
          drill_through_page_id: existing?.drill_through_page_id ?? savedDrill.drill_through_page_id ?? null,
          hierarchy_levels: levels,
          target_visual_id: visualId,
        };
      }
    }

    return this.getState();
  }

  public navigate(action: NavigationAction): InteractionState {
    if (!action || !action.kind) {
      throw new Error('NavigationAction must have a valid kind');
    }

    switch (action.kind) {
      case 'page_nav': {
        const targetPage = action.target_page_id;
        if (!targetPage) {
          throw new Error('page_nav requires target_page_id');
        }
        if (targetPage !== this.state.currentPageId) {
          this.activatePage(targetPage);
          this.rememberPage(targetPage);
        }
        break;
      }
      case 'url_nav': {
        const url = action.target_url;
        if (!url || typeof url !== 'string') {
          throw new Error('url_nav requires target_url string');
        }
        const lowerUrl = url.trim().toLowerCase();
        if (
          lowerUrl.startsWith('javascript:') ||
          lowerUrl.startsWith('data:') ||
          lowerUrl.startsWith('vbscript:')
        ) {
          throw new Error(`Unsafe URL target scheme rejected: ${url}`);
        }
        break;
      }
      case 'back': {
        if (this.state.navigationHistory.length > 1) {
          this.state.navigationHistory.pop();
          const previousPage =
            this.state.navigationHistory[this.state.navigationHistory.length - 1];
          this.activatePage(previousPage);
        }
        break;
      }
      case 'clear_filters': {
        const activeFilters: Record<string, FilterCondition> = {};
        for (const [id, filter] of Object.entries(this.state.activeFilters)) {
          if (filter.scope === 'workbook') {
            activeFilters[id] = filter;
          }
        }
        this.state.activeFilters = activeFilters;
        for (const selKey of Object.keys(this.state.activeSelections)) {
          this.state.activeSelections[selKey].selected_values = [];
        }
        break;
      }
      case 'bookmark': {
        const snapshotParam = action.parameters?.snapshot;
        if (snapshotParam && typeof snapshotParam === 'object') {
          const snap = snapshotParam as Partial<RestorableInteractionSnapshot>;
          return this.restoreSnapshot({
            activeDrills: snap.activeDrills,
            activeFilters: snap.activeFilters,
            activeSelections: snap.activeSelections,
            targetPageId: String(snap.targetPageId ?? action.parameters?.page_id ?? this.state.currentPageId),
          });
        }
        if (action.parameters?.page_id) {
          const pageId = String(action.parameters.page_id);
          if (pageId !== this.state.currentPageId) {
            this.activatePage(pageId);
            this.rememberPage(pageId);
          }
        }
        break;
      }
      default: {
        throw new Error(`Unsupported navigation kind '${(action as NavigationAction).kind}'`);
      }
    }

    return this.getState();
  }

  private appendPredicates(
    predicates: AllowlistedQueryPredicate[],
    targetVisualId: string,
    targetPageId: string,
    pageId: string,
    state: PageState,
  ): void {
    const local = pageId === targetPageId;
    for (const filter of Object.values(state.activeFilters)) {
      const applies = filter.target_visual_ids?.length
        ? filter.target_visual_ids.includes(targetVisualId)
        : filter.scope === 'workbook' || local;
      if (applies) {
        this.validateFilterPolicy(filter);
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
        const crossFilterRules = this.pages.get(pageId)?.cross_filters ?? [];
        const rules = crossFilterRules.filter((rule) => rule.source_visual_id === selection.source_visual_id);
        const matchingRule = rules.find((rule) => rule.target_visual_ids?.includes(targetVisualId))
          ?? (local ? rules.find((rule) => !rule.target_visual_ids?.length) : undefined);
        if (!local && !matchingRule) {continue;}
        const behavior = matchingRule ? matchingRule.behavior ?? 'filter' : rules.length ? 'none' : 'filter';
        if (behavior === 'filter') {
          this.validateField(selection.target_field);
          predicates.push({
            field: selection.target_field,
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
  ): AllowlistedQueryPredicate[] {
    const predicates: AllowlistedQueryPredicate[] = [];
    this.appendPredicates(predicates, targetVisualId, targetPageId, this.state.currentPageId, this.state);
    for (const [pageId, saved] of this.pageStates) {
      if (pageId !== this.state.currentPageId) {
        this.appendPredicates(predicates, targetVisualId, targetPageId, pageId, saved);
      }
    }

    const drill = this.drillForVisual(targetVisualId, targetPageId);
    if (drill && drill.current_level_index > 0) {
      const activeLevelField = drill.hierarchy_levels[drill.current_level_index];
      if (activeLevelField) {
        this.validateField(activeLevelField);
        predicates.push({
          field: activeLevelField,
          operator: 'equals',
          source: 'drill',
          values: [activeLevelField],
        });
      }
    }

    return predicates.sort((a, b) => {
      const fieldCmp = a.field.localeCompare(b.field);
      if (fieldCmp !== 0) {return fieldCmp;}
      return a.operator.localeCompare(b.operator);
    });
  }
}
