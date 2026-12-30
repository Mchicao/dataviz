import type { CustomVisualSpec } from '../visuals/custom/spec';

export type SelectionMode = 'single' | 'multi' | 'range' | 'literal_list';
export type ParameterValue = string | number | boolean;
export interface ParameterDomain {
  readonly options?: readonly { readonly label: string; readonly value: ParameterValue }[];
  readonly range?: { readonly max?: ParameterValue; readonly min?: ParameterValue; readonly step?: ParameterValue };
}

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
  'image',
  'slicer',
  'custom_visual',
  'percent_stacked_area',
  'multi_row_card',
  'shape',
  'circle_view',
  'density',
  'radar',
  'sankey',
  'word_cloud',
  'sunburst',
  'polygon',
] as const;

export type Scalar = number | string | boolean | null;

export type Row = Record<string, Scalar>;

export type QueryResult = Scalar | readonly Scalar[] | readonly Row[];

export type QueryResults = Record<string, QueryResult>;

export interface RuntimeResults {
  schema_version: typeof RUNTIME_RESULTS_SCHEMA_VERSION;
  visuals: Record<string, QueryResults>;
  forecast_models?: Record<string, Record<string, unknown>>;
  row_limited?: readonly string[];
}

interface ForecastSpec {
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

export const FIGURE_FORMS = [
  'rectangle', 'rounded_rectangle', 'ellipse', 'triangle', 'line', 'arrow', 'pentagon', 'hexagon', 'chevron', 'star', 'heart', 'speech_bubble',
] as const;

export interface FigureSpec {
  readonly form: (typeof FIGURE_FORMS)[number];
  readonly fill?: string | null;
  readonly fill_opacity?: number | null;
  readonly stroke?: string | null;
  readonly stroke_width?: number | null;
  readonly rotation?: number | null;
  readonly text?: string | null;
}

export type CellIconBound =
  | { readonly percent: number; readonly value?: never }
  | { readonly value: number; readonly percent?: never };

export interface CellIconRule {
  readonly icon: string;
  readonly gt?: CellIconBound;
  readonly gte?: CellIconBound;
  readonly lt?: CellIconBound;
  readonly lte?: CellIconBound;
}

export interface CellIcons {
  readonly layout: 'before' | 'after' | 'only';
  readonly rules: readonly CellIconRule[];
}

export interface CellFormat {
  readonly bars?: { readonly positive: string; readonly negative?: string; readonly reverse?: boolean };
  readonly icons?: CellIcons;
  readonly scale?: { readonly min: string; readonly max: string; readonly null_as_zero?: boolean };
}

export interface PlanStyle {
  readonly cell_formats?: Readonly<Record<string, CellFormat>>;
  readonly stacked?: boolean;
  readonly second_axis?: { readonly show?: boolean | null; readonly start?: number | null; readonly end?: number | null } | null;
  readonly slicer_style?: 'buttons' | 'dropdown' | 'list' | 'range';
  readonly connect_by?: string;
  readonly horizontal?: boolean;
  readonly totals?: { readonly columns: readonly number[]; readonly rows: readonly number[]; readonly row_position?: 'top' | 'bottom'; readonly unavailable?: boolean };
  readonly role_aggregations?: Readonly<Record<string, string>>;
}

export interface TextRun {
  readonly text: string;
  readonly measure_ref?: string;
  readonly value_ref?: string;
  readonly bold?: boolean;
  readonly color?: string;
  readonly font_family?: string;
  readonly font_size_pt?: number;
  readonly italic?: boolean;
  readonly underline?: boolean;
}

export interface TextParagraph {
  readonly align?: 'left' | 'center' | 'right';
  readonly runs: readonly TextRun[];
}

export interface AxisLook {
  readonly reversed?: boolean;
  readonly show?: boolean;
  readonly show_title?: boolean;
  readonly title?: string;
}

export interface AxisRangeLook {
  readonly end?: number;
  readonly include_zero?: boolean;
  readonly missing?: 'break' | 'connect' | 'count' | 'zero';
  readonly start?: number;
}

export interface ReferenceLineLook {
  readonly axis?: 'second' | 'value' | 'x';
  readonly axis_measure?: string;
  readonly color?: string;
  readonly compute: 'average' | 'constant' | 'max' | 'median' | 'min' | 'sum';
  readonly label?: string;
  readonly measure?: string;
  readonly scope?: 'cell' | 'pane' | 'table';
  readonly show_label?: boolean;
  readonly style?: string;
  readonly value?: number;
}

export interface VisualLook {
  readonly axes?: { readonly category?: AxisLook; readonly second?: AxisLook; readonly value?: AxisLook };
  readonly axis_ranges?: Readonly<Record<string, AxisRangeLook>>;
  readonly border?: { readonly color?: string; readonly width: number };
  readonly category_colors?: Readonly<Record<string, string>>;
  readonly color?: string;
  readonly color_palette?: readonly string[];
  readonly color_scale?: { readonly input?: string; readonly max_color: string; readonly mid_color?: string; readonly min_color: string; readonly null_as_zero?: boolean; readonly supplemental?: boolean };
  readonly font_family?: string;
  readonly label_color?: string;
  readonly line_type?: string;
  readonly paragraphs?: readonly TextParagraph[];
  readonly reference_lines?: readonly ReferenceLineLook[];
  readonly series_colors?: Readonly<Record<string, string>>;
  readonly shared_axis?: readonly string[];
  readonly title_background_color?: string;
  readonly underline?: boolean;
}

export interface VisualSpec extends PlanStyle {
  look?: VisualLook;
  tab_order?: number;
  'shape'?: FigureSpec | null;
  map_style?: string | null;
  image?: {
    readonly alt?: string;
    readonly content_type?: string;
    readonly fit?: 'contain' | 'cover' | 'fill' | 'none';
    readonly href?: string;
    readonly sha256?: string;
  };
  analysis_target?: string;
  blended_sources?: readonly string[];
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
  role_formats?: Readonly<Record<string, string>>;
  role_labels?: Readonly<Record<string, string>>;
  custom_spec?: CustomVisualSpec | null;
  format_string?: string | null;
  labels?: Readonly<Record<string, string>>;
  parameter_domain?: ParameterDomain;
  properties?: VisualRenderProperties;
  selection_mode?: SelectionMode;
}

export interface TextStyle {
  text_color?: string;
  font_size_pt?: number;
  bold?: boolean;
  italic?: boolean;
  text_align?: string;
  vertical_align?: string;
}

export interface VisualRenderProperties extends TextStyle {
  background_color?: string;
  show_title?: boolean;
  show_data_labels?: boolean;
  show_category_labels?: boolean;
}

interface InteractionSpec {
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

export type { RemoteBookmark as RemoteBookmarkRecord } from './client';

export interface RenderPlan {
  schema_version: string;
  visuals: readonly VisualSpec[];
  interactions?: readonly InteractionSpec[];
  bookmarks?: readonly AuthoredBookmarkSpec[];
  description?: string;
  metadata?: Record<string, unknown>;
}

export type LivenessPolicy = 'requires_marks' | 'allows_empty_state' | 'decorative';

export interface InterpretedRole {
  readonly tupleKeys?: readonly string[];
  ref: string;
  data: QueryResult | undefined;
}

export interface InterpretedVisual extends PlanStyle {
  look?: VisualLook;
  figure?: FigureSpec;
  clustered_measures?: boolean;
  line_range?: readonly [number, number];
  query?: VisualSpec['query'];
  value_range?: readonly [number, number];
  x_range?: readonly [number, number];
  map_style?: string;
  image?: VisualSpec['image'];
  name: string;
  kind: string;
  supported: boolean;
  title: string;
  geometry: Record<string, number | string>;
  roles: Record<string, InterpretedRole>;
  role_formats?: Readonly<Record<string, string>>;
  role_labels?: Readonly<Record<string, string>>;
  row_limited?: boolean;
  custom_spec?: CustomVisualSpec;
  forecast?: ForecastSpec | null;
  format_string?: string | null;
  labels?: Readonly<Record<string, string>>;
  parameter_domain?: ParameterDomain;
  properties?: VisualRenderProperties;
  selection_mode?: SelectionMode;
}

export function shownPageIds(plan: RenderPlan, pages: string[]): string[] {
  const hidden = plan.metadata?.hidden_pages;
  const shown = Array.isArray(hidden) ? pages.filter((page) => !hidden.includes(page)) : pages;
  return shown.length ? shown : pages;
}
