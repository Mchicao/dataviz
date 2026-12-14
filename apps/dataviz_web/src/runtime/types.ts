import type { CustomVisualSpec } from '../visuals/custom/spec';

export const RENDER_PLAN_SCHEMA_VERSION = '2.1.0';

export const RUNTIME_RESULTS_SCHEMA_VERSION = '2.0.0';

export const SUPPORTED_VISUAL_KINDS = [
  'card',
  'kpi',
  'table',
  'matrix',
  'bar',
  'stacked_bar',
  'percent_stacked_bar',
  'column',
  'stacked_column',
  'percent_stacked_column',
  'line',
  'area',
  'stacked_area',
  'pie',
  'donut',
  'scatter',
  'treemap',
  'decomposition_tree',
  'key_influencers',
  'qna',
  'heatmap',
  'funnel',
  'histogram',
  'box_plot',
  'bullet',
  'pareto',
  'lollipop',
  'combo',
  'ribbon',
  'packed_bubbles',
  'gantt',
  'map',
  'waterfall',
  'gauge',
  'text_box',
  'slicer',
  'custom_visual',
] as const;

export type SupportedVisualKind = (typeof SUPPORTED_VISUAL_KINDS)[number];

export type Scalar = number | string | boolean | null;

export type Row = Record<string, Scalar>;

export type QueryResult = Scalar | readonly Scalar[] | readonly Row[];

export type QueryResults = Record<string, QueryResult>;

export interface RuntimeResults {
  schema_version: typeof RUNTIME_RESULTS_SCHEMA_VERSION;
  visuals: Record<string, QueryResults>;
  forecast_models?: Record<string, Record<string, unknown>>;
}

export interface ForecastSpec {
  time_field: string;
  value_field: string;
  period: 'day' | 'week' | 'month' | 'quarter' | 'year';
  horizon: number;
  confidence_level: number;
  ignore_last: number;
  fill_missing: boolean;
  seasonal: boolean;
  prediction_intervals: boolean;
}

export interface VisualSpec {
  explain_by?: readonly { alias: string; entity: string; name: string }[];
  name: string;
  kind: string;
  data_roles?: Record<string, string>;
  page?: string;
  title?: string;
  geometry?: Record<string, number | string>;
  query?: Record<string, unknown> | null;
  forecast?: ForecastSpec | null;
  liveness_policy?: LivenessPolicy;
  custom_spec?: CustomVisualSpec | null;
  format_string?: string | null;
  properties?: VisualRenderProperties;
}

export interface VisualRenderProperties {
  show_data_labels?: boolean;
  show_category_labels?: boolean;
}

export interface InteractionSpec {
  name: string;
  source: string;
  target: string;
  kind: string;
  data_role?: string;
  values?: readonly unknown[];
}

export interface AuthoredBookmarkSpec {
  id: string;
  name: string;
  description?: string;
  target_page_id: string;
  active_filters?: Record<string, unknown>;
  active_selections?: Record<string, unknown>;
  parameter_states?: Record<string, unknown>;
  active_drills?: Record<string, unknown>;
  slicer_values?: Record<string, string>;
  navigator_selections?: Record<string, string>;
  navigator_mark_selections?: Record<string, { fieldRef: string; value: string | number }>;
  analysis?: Record<string, unknown>;
  map_views?: Record<string, unknown>;
}

export interface RemoteBookmarkStatePayload {
  readonly schema_version: string;
  readonly target_page_id: string;
  readonly active_filters: Record<string, unknown>;
  readonly active_selections: Record<string, unknown>;
  readonly parameter_states: Record<string, unknown>;
  readonly active_drills: Record<string, unknown>;
  readonly slicer_values: Record<string, string>;
  readonly navigator_selections: Record<string, string>;
  readonly navigator_mark_selections: Record<string, { fieldRef: string; value: string | number }>;
  readonly analysis: Record<string, unknown>;
  readonly map_views: Record<string, unknown>;
}

export interface RemoteBookmarkRecord {
  readonly id: string;
  readonly version_id: string;
  readonly project_id: string;
  readonly owner_principal_id: string;
  readonly is_owner: boolean;
  readonly name: string;
  readonly description: string | null;
  readonly visibility: 'private' | 'shared' | 'version';
  readonly shared_with: readonly string[];
  readonly state: Readonly<Record<string, unknown>>;
  readonly created_at: string;
  readonly updated_at: string;
}

export interface RenderPlan {
  schema_version: string;
  visuals: readonly VisualSpec[];
  interactions?: readonly InteractionSpec[];
  bookmarks?: readonly AuthoredBookmarkSpec[];
  description?: string;
  metadata?: Record<string, unknown>;
}

export type LivenessPolicy = 'requires_marks' | 'allows_empty_state' | 'decorative';

export interface VisualLivenessRecord {
  visual_id: string;
  policy: LivenessPolicy;
  row_count: number;
  mark_count: number;
  error: string;
}

export interface InterpretedRole {
  ref: string;
  data: QueryResult | undefined;
}

export interface InterpretedVisual {
  name: string;
  kind: string;
  supported: boolean;
  title: string;
  geometry: Record<string, number | string>;
  roles: Record<string, InterpretedRole>;
  custom_spec?: CustomVisualSpec;
  format_string?: string | null;
  properties?: VisualRenderProperties;
}
