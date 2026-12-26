import type {
  CanonicalDataBinding,
  CanonicalThemeConfig,
  CanonicalVisualPresentation,
  PresentationFieldRole,
  PresentationIR,
  PresentationSnapshot,
  PresentationVisualIntent,
  VisualFormatSettings,
  VisualLayoutSpec,
} from './types';
import { FIGURE_FORMS } from '../runtime/types';
import type { FigureSpec } from '../runtime/types';
import { parseCustomVisualSpec } from '../visuals/custom/spec';
import { ANALYSIS_PBIR_TYPES, analysisKindForPbirType } from './analysisRoles';
import type { CustomVisualSpec } from '../visuals/custom/spec';

const PRESENTATION_IR_SCHEMA_VERSION = '1.0.0' as const;

const DEFAULT_PALETTE = ['#2563EB', '#10B981', '#F59E0B', '#EF4444', '#8B5CF6'];
const KIND_TO_INTENT: Record<string, PresentationVisualIntent> = {
  area: 'area',
  bar: 'bar',
  box_plot: 'box_plot',
  bullet: 'bullet',
  card: 'kpi_card',
  column: 'column',
  combo: 'combo',
  custom_visual: 'custom_visual',
  donut: 'donut',
  funnel: 'funnel',
  gantt: 'gantt',
  gauge: 'gauge',
  heatmap: 'heatmap',
  histogram: 'histogram',
  image: 'image',
  kpi: 'kpi_card',
  line: 'line',
  lollipop: 'lollipop',
  map: 'map',
  matrix: 'pivot_matrix',
  packed_bubbles: 'packed_bubbles',
  pareto: 'pareto',
  percent_stacked_bar: 'percent_stacked_bar',
  percent_stacked_column: 'percent_stacked_column',
  ribbon: 'ribbon',
  pie: 'pie',
  scatter: 'scatter',
  slicer: 'slicer_filter',
  stacked_area: 'stacked_area',
  stacked_bar: 'stacked_bar',
  stacked_column: 'stacked_column',
  table: 'table',
  text_box: 'text_box',
  treemap: 'treemap',
  waterfall: 'waterfall',
  circle_view: 'circle_view',
  density: 'density',
  multi_row_card: 'multi_row_card',
  percent_stacked_area: 'percent_stacked_area',
  polygon: 'polygon',
  radar: 'radar',
  sankey: 'sankey',
  shape: 'shape',
  sunburst: 'sunburst',
  word_cloud: 'word_cloud',
};
const QUERY_METADATA_KEYS = ['query_limit', 'data_reduction', 'sort_by_columns', 'query_unavailable_reason'] as const;

const EDITOR_ROLE_TO_CANONICAL: Record<string, PresentationFieldRole> = {
  category: 'x_axis',
  color: 'color',
  column: 'column',
  comparison_metric: 'comparison_metric',
  filter_target: 'filter_target',
  label: 'label',
  row: 'row',
  series: 'series',
  size: 'size',
  target_metric: 'target_metric',
  tooltip: 'tooltip',
  value: 'value',
  x_axis: 'x_axis',
  y_axis: 'y_axis',
  detail: 'detail',
  max: 'max',
  min: 'min',
  path: 'path',
  play: 'play',
  small_multiple: 'small_multiple',
};

function theme(overrides: Partial<CanonicalThemeConfig> = {}): CanonicalThemeConfig {
  return {
    background_color: '#FFFFFF',
    border_color: '#E5E7EB',
    border_radius_px: 0,
    border_width_px: 0,
    card_background_color: '#FFFFFF',
    color_palette: [...DEFAULT_PALETTE],
    font_family: 'Segoe UI, sans-serif',
    font_size_pt: 10,
    primary_color: '#111827',
    shadow_enabled: false,
    text_color: '#1F2937',
    ...overrides,
  };
}

const accessibility = () => ({
  alt_text: '',
  aria_label: '',
  high_contrast_aware: true,
  screen_reader_summary: '',
  tab_index: 0,
});

function editorRoleBase(role: string): string {
  return role.replace(/_\d+$/, '');
}

function bindingFor(ref: string, role: string, visualId: string, index: number): CanonicalDataBinding | null {
  const canonicalRole = EDITOR_ROLE_TO_CANONICAL[role] ?? EDITOR_ROLE_TO_CANONICAL[editorRoleBase(role)];
  if (!canonicalRole) {return null;}
  const separator = ref.indexOf(':');
  const fieldName = separator === -1 ? ref : ref.slice(separator + 1);
  if (!fieldName) {return null;}
  return {
    aggregation: null,
    binding_id: `${visualId}::${role}_${index}`,
    display_name: fieldName,
    field_name: fieldName,
    format_string: null,
    role: canonicalRole,
    sort_order: null,
  };
}

function reuseBindings(
  fresh: readonly CanonicalDataBinding[],
  base: CanonicalVisualPresentation | undefined,
): { bindings: CanonicalDataBinding[]; unchanged: boolean } {
  const previous = base?.bindings ?? [];
  const same = (left: CanonicalDataBinding, right: CanonicalDataBinding) => (
    left.role === right.role && left.field_name === right.field_name
  );
  if (base && previous.length === fresh.length && fresh.every((binding, index) => same(binding, previous[index]))) {
    return { bindings: [...previous], unchanged: true };
  }
  const pool = [...previous];
  const bindings = fresh.map((binding) => {
    const index = pool.findIndex((candidate) => same(candidate, binding));
    if (index === -1) {return binding;}
    const [match] = pool.splice(index, 1);
    return {
      ...binding,
      aggregation: match.aggregation,
      display_name: match.display_name,
      format_string: match.format_string,
      sort_order: match.sort_order,
    };
  });
  return { bindings, unchanged: false };
}

const EDITOR_OWNED_PROPERTIES = ['custom_visual_spec', 'map_style', 'shape', 'show_data_labels', 'show_category_labels'] as const;

function carriedProperties(
  base: CanonicalVisualPresentation | undefined,
  sameKind: boolean,
  unchangedBindings: boolean,
): Record<string, unknown> {
  const carried: Record<string, unknown> = { ...base?.properties };
  for (const key of EDITOR_OWNED_PROPERTIES) {delete carried[key];}
  if (!unchangedBindings) {for (const key of QUERY_METADATA_KEYS) {delete carried[key];}}
  if (!sameKind) {delete carried.pbir_visual_type;}
  return carried;
}

export function visualToIR(visual: VisualLayoutSpec, base?: CanonicalVisualPresentation): CanonicalVisualPresentation {
  const sameKind = base !== undefined && visualFromIR(base).kind === visual.kind;
  const fresh = Object.entries(visual.data_roles)
    .map(([role, ref], index) => bindingFor(ref, role, visual.id, index))
    .filter((binding): binding is CanonicalDataBinding => binding !== null);
  const { bindings, unchanged } = reuseBindings(fresh, sameKind ? base : undefined);
  const carried = carriedProperties(base, sameKind, unchanged);
  const analysisTag = ANALYSIS_PBIR_TYPES[visual.kind];
  const baseStyle = base?.style;
  return {
    accessibility: base ? { ...base.accessibility } : accessibility(),
    bindings,
    geometry: {
      layout_mode: base?.geometry.layout_mode ?? 'floating',
      padding: base?.geometry.padding ?? [0, 0, 0, 0],
      z_index: base?.geometry.z_index ?? 0,
      ...visual.geometry,
    },
    intent: KIND_TO_INTENT[visual.kind] ?? 'custom_visual',
    is_visible: base?.is_visible ?? true,
    properties: {
      ...carried,
      editor_data_roles: { ...visual.data_roles },
      editor_kind: visual.kind,
      editor_name: visual.name,
      editor_show_title: visual.format_settings.show_title,
      editor_show_data_labels: visual.format_settings.show_data_labels ?? true,
      editor_show_category_labels: visual.format_settings.show_category_labels ?? true,
      ...(analysisTag ? { pbir_visual_type: analysisTag } : {}),
      ...(visual.custom_spec ? { custom_visual_spec: visual.custom_spec } : {}),
      ...(visual.kind === 'shape' && visual.figure ? { 'shape': visual.figure } : {}),
      ...(visual.kind === 'map' && visual.map_style ? { map_style: visual.map_style } : {}),
    },
    style: theme({
      ...(baseStyle ? { ...baseStyle, color_palette: [...baseStyle.color_palette] } : {}),
      primary_color: visual.format_settings.accent_color,
      background_color: visual.format_settings.background_color,
      card_background_color: baseStyle && baseStyle.background_color === visual.format_settings.background_color
        ? baseStyle.card_background_color
        : visual.format_settings.background_color,
      text_color: visual.format_settings.text_color,
    }),
    subtitle: base?.subtitle ?? '',
    title: visual.title,
    visual_id: visual.id,
  };
}

function readStringRecord(value: unknown): Record<string, string> | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) {return null;}
  const entries = Object.entries(value);
  if (!entries.every(([key, item]) => key && typeof item === 'string')) {return null;}
  return Object.fromEntries(entries) as Record<string, string>;
}

function isFigure(value: unknown): value is FigureSpec {
  return typeof value === 'object' && value !== null && 'form' in value && FIGURE_FORMS.some((form) => form === value.form);
}

export function visualFromIR(visual: CanonicalVisualPresentation): VisualLayoutSpec {
  const properties = visual.properties ?? {};
  const kind = typeof properties.editor_kind === 'string'
    ? properties.editor_kind
    : visual.intent === 'kpi_card'
      ? 'kpi'
      : visual.intent === 'pivot_matrix'
        ? 'matrix'
        : visual.intent === 'slicer_filter'
          ? 'slicer'
          : visual.intent === 'custom_visual'
            ? analysisKindForPbirType(properties.pbir_visual_type) ?? 'custom_visual'
            : visual.intent;
  const storedRoles = readStringRecord(properties.editor_data_roles);
  const dataRoles = storedRoles ?? visual.bindings.reduce<Record<string, string>>((roles, binding) => {
    const role = binding.role === 'x_axis' && !['custom_visual', 'density', 'polygon'].includes(kind) ? 'category' : binding.role;
    let key = role;
    for (let index = 2; key in roles; index += 1) {key = `${role}_${index}`;}
    roles[key] = `field:${binding.field_name}`;
    return roles;
  }, {});
  const format: VisualFormatSettings = {
    accent_color: visual.style.primary_color,
    background_color: visual.style.background_color,
    show_title: typeof properties.editor_show_title === 'boolean'
      ? properties.editor_show_title
      : true,
    show_data_labels: typeof properties.editor_show_data_labels === 'boolean'
      ? properties.editor_show_data_labels
      : true,
    show_category_labels: typeof properties.editor_show_category_labels === 'boolean'
      ? properties.editor_show_category_labels
      : true,
    text_color: visual.style.text_color,
  };
  let custom_spec: CustomVisualSpec | undefined;
  if (properties.custom_visual_spec !== undefined && properties.custom_visual_spec !== null) {
    try {
      custom_spec = parseCustomVisualSpec(properties.custom_visual_spec);
    } catch {
      custom_spec = undefined;
    }
  }
  return {
    data_roles: dataRoles,
    format_settings: format,
    geometry: {
      height: visual.geometry.height,
      width: visual.geometry.width,
      x: visual.geometry.x,
      y: visual.geometry.y,
    },
    id: visual.visual_id,
    kind,
    name: typeof properties.editor_name === 'string' ? properties.editor_name : visual.visual_id,
    title: visual.title,
    ...(custom_spec ? { custom_spec } : {}),
    ...(isFigure(properties.shape) ? { figure: properties.shape } : {}),
    ...(properties.map_style === 'density' ? { map_style: properties.map_style } : {}),
    ...(visual.is_visible === false ? { hidden: true as const } : {}),
    ...(visual.geometry.z_index ? { layer: visual.geometry.z_index } : {}),
  };
}

export function presentationToIR(
  presentation: PresentationSnapshot,
  docId: string,
  title: string = '',
  baseIR?: PresentationIR | null,
): PresentationIR {
  if (!docId) {throw new Error('PresentationIR doc_id is required');}
  if (baseIR && baseIR.pages.length > 0) {
    return updatePresentationIRFromSnapshot(baseIR, presentation, docId);
  }
  return {
    doc_id: docId,
    metadata: { authoring_surface: 'studio' },
    pages: [{
      page_id: 'canvas',
      name: 'Canvas',
      display_name: 'Canvas',
      is_hidden: false,
      width: presentation.canvas.width,
      height: presentation.canvas.height,
      theme: theme({ background_color: presentation.canvas.background_color }),
      accessibility: accessibility(),
      visuals: presentation.visuals.map((visual) => visualToIR(visual)),
      properties: {},
    }],
    schema_version: PRESENTATION_IR_SCHEMA_VERSION,
    theme: theme({ background_color: presentation.canvas.background_color }),
    title: (title || baseIR?.title) ?? '',
  };
}

export function presentationFromIR(ir: PresentationIR, activePageId?: string | null): PresentationSnapshot {
  if (ir.schema_version !== PRESENTATION_IR_SCHEMA_VERSION) {
    throw new Error(`Incompatible PresentationIR schema_version: ${ir.schema_version}`);
  }
  if (!ir.pages || ir.pages.length === 0) {
    return {
      canvas: {
        background_color: '#FFFFFF',
        height: 760,
        width: 1200,
      },
      visuals: [],
    };
  }
  const page = (activePageId ? ir.pages.find((p) => p.page_id === activePageId) : null) ?? ir.pages[0];
  return {
    canvas: {
      background_color: page.theme?.background_color ?? ir.theme?.background_color ?? '#FFFFFF',
      height: page.height ?? 760,
      width: page.width ?? 1200,
    },
    visuals: page.visuals.map(visualFromIR),
  };
}

export function updatePresentationIRFromSnapshot(
  baseIR: PresentationIR | null | undefined,
  snapshot: PresentationSnapshot,
  docId: string,
  activePageId?: string | null,
): PresentationIR {
  if (!baseIR) {
    return presentationToIR(snapshot, docId);
  }
  const targetPageId = activePageId ?? (baseIR.pages.length > 0 ? baseIR.pages[0].page_id : 'canvas');
  const existingPageIndex = baseIR.pages.findIndex((p) => p.page_id === targetPageId);

  const existingPage = existingPageIndex === -1 ? null : baseIR.pages[existingPageIndex];
  const baseVisuals = new Map<string, CanonicalVisualPresentation>(existingPage?.visuals.map((visual) => [visual.visual_id, visual]));
  const updatedVisuals = snapshot.visuals.map((visual) => visualToIR(visual, baseVisuals.get(visual.id)));
  const updatedPage = {
    accessibility: existingPage ? existingPage.accessibility : accessibility(),
    display_name: existingPage ? existingPage.display_name : 'Canvas',
    height: snapshot.canvas.height,
    is_hidden: existingPage ? existingPage.is_hidden : false,
    name: existingPage ? existingPage.name : 'Canvas',
    page_id: targetPageId,
    properties: existingPage ? (existingPage.properties ?? {}) : {},
    theme: theme({
      ...(existingPage ? existingPage.theme : {}),
      background_color: snapshot.canvas.background_color,
    }),
    visuals: updatedVisuals,
    width: snapshot.canvas.width,
  };

  let newPages: typeof baseIR.pages;
  if (existingPageIndex !== -1) {
    newPages = baseIR.pages.map((p, idx) => (idx === existingPageIndex ? updatedPage : p));
  } else if (baseIR.pages.length === 0) {
    newPages = [updatedPage];
  } else {
    newPages = [...baseIR.pages, updatedPage];
  }

  return {
    ...baseIR,
    doc_id: baseIR.doc_id || docId,
    pages: newPages,
    title: baseIR.title ?? '',
  };
}
