
import type { SelectionMode } from '../runtime/types';

export const INTERACTION_IR_SCHEMA_VERSION = '1.1.0';

export type FilterOperator =
  | 'equals'
  | 'not_equals'
  | 'in'
  | 'not_in'
  | 'greater_than'
  | 'less_than'
  | 'greater_than_or_equals'
  | 'less_than_or_equals'
  | 'between'
  | 'is_not_null'
  | 'relative_date'
  | 'contains'
  | 'not_contains'
  | 'starts_with'
  | 'not_starts_with'
  | 'ends_with'
  | 'not_ends_with'
  | 'top_n';

type FilterScope = 'visual' | 'page' | 'workbook';

export function validateInteractionValues(operator: unknown, values: unknown = []): void {
  if (operator === 'is_not_null' && (!Array.isArray(values) || values.length !== 0)) {
    throw new Error('is_not_null takes no values');
  }
  if (operator !== 'relative_date') {return;}
  if (!Array.isArray(values) || values.length !== 4) {throw new Error('relative_date requires four values');}
  const [direction, count, unit, today] = values;
  const calendar = ['calendar_week', 'calendar_week_monday', 'calendar_month', 'calendar_quarter', 'calendar_year'].includes(unit);
  if (direction === 'periods') {
    if ((unit === 'day' || calendar) && Number.isInteger(count) && Number.isInteger(today) &&
      count >= -1000 && count <= today && today <= 1000) {return;}
    throw new Error('Invalid relative_date range');
  }
  if (!['last', 'this', 'next'].includes(direction) ||
    !Number.isInteger(count) || count < 1 || count > 1000 ||
    (!calendar && !['day', 'week', 'month', 'year'].includes(unit)) ||
    typeof today !== 'boolean' || (direction === 'this'
      ? count !== 1 || !today || (unit !== 'day' && !calendar)
      : calendar && today)) {
    throw new Error('Invalid relative_date range');
  }
}

type CrossFilterBehavior = 'filter' | 'highlight' | 'none';

export type TooltipKind = 'default' | 'custom_fields' | 'report_page';

type NavigationKind =
  | 'page_nav'
  | 'url_nav'
  | 'back'
  | 'bookmark'
  | 'clear_filters'
  | 'apply_filters';

interface SelectionContract {
  selection_id: string;
  source_visual_id: string;
  target_field: string;
  mode?: SelectionMode;
  selected_values?: unknown[];
  is_cleared_on_deselect?: boolean;
}

export interface FilterCondition {
  filter_id: string;
  name?: string;
  target_field: string;
  target_entity?: string;
  operator: FilterOperator;
  values?: unknown[];
  scope?: FilterScope;
  target_visual_ids?: string[];
  is_interactive_slicer?: boolean;
}

interface CrossFilterRule {
  rule_id: string;
  source_visual_id: string;
  target_visual_ids?: string[];
  behavior?: CrossFilterBehavior;
  bidirectional?: boolean;
}

export interface DrillSpec {
  drill_id: string;
  target_visual_id: string;
  hierarchy_levels?: string[];
  current_level_index?: number;
  allow_drill_down?: boolean;
  allow_drill_up?: boolean;
  drill_through_page_id?: string | null;
}

export interface TooltipSpec {
  tooltip_id: string;
  source_visual_id: string;
  kind?: TooltipKind;
  fields?: string[];
  target_page_id?: string | null;
  trigger?: string;
}

export interface NavigationAction {
  action_id: string;
  trigger_source_id: string;
  kind: NavigationKind;
  target_page_id?: string | null;
  target_url?: string | null;
  parameters?: Record<string, unknown>;
}

export interface PageInteractionSpec {
  page_id: string;
  selections?: SelectionContract[];
  filters?: FilterCondition[];
  cross_filters?: CrossFilterRule[];
  drills?: DrillSpec[];
  tooltips?: TooltipSpec[];
  navigations?: NavigationAction[];
}

export interface InteractionIR {
  schema_version: string;
  doc_id?: string;
  global_filters?: FilterCondition[];
  pages?: PageInteractionSpec[];
  metadata?: Record<string, unknown>;
}

export interface ActiveSelection {
  selection_id: string;
  source_visual_id: string;
  target_entity?: string;
  target_field: string;
  mode: SelectionMode;
  selected_values: unknown[];
  is_cleared_on_deselect: boolean;
}

export interface SelectedField {
  readonly target_entity?: string;
  readonly target_field: string;
  readonly value: unknown;
}

export interface ActiveDrill {
  drill_id: string;
  target_visual_id: string;
  hierarchy_levels: string[];
  current_level_index: number;
  allow_drill_down: boolean;
  allow_drill_up: boolean;
  drill_through_page_id: string | null;
}

interface ActiveTooltip {
  tooltip_id: string;
  source_visual_id: string;
  kind: TooltipKind;
  fields: string[];
  target_page_id: string | null;
}

export interface AllowlistedQueryPredicate {
  field: string;
  entity?: string;
  operator: FilterOperator;
  values: unknown[];
  source: 'filter' | 'cross_filter';
}

export interface InteractionState {
  currentPageId: string;
  activeSelections: Record<string, ActiveSelection>;
  activeFilters: Record<string, FilterCondition>;
  activeDrills: Record<string, ActiveDrill>;
  activeTooltip: ActiveTooltip | null;
  navigationHistory: string[];
  activeSorts?: Record<string, readonly unknown[]>;
}

export interface SavedSort {
  readonly visual_id: string;
  readonly sort_by: readonly unknown[];
}
