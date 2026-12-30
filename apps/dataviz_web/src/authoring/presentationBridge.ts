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
  VisualSort,
} from './types';
import { jsonEqual } from './jsonEqual';
import { isCellFormats } from '../runtime/cellFormats';
import { matrixTotals } from '../runtime/matrixTotals';
import type { InterpretedVisual } from '../runtime/types';
import { ANALYSIS_PBIR_TYPES } from './analysisRoles';
import { DEFAULT_PALETTE, PRESENTATION_IR_SCHEMA_VERSION, displayStyle, formatsOf, hiddenSort, readStringRecord, SHOWN_PARTS, sortOf, visualFromIR } from './presentationReader';
import type { Sorted } from './presentationReader';

export { chosenAccent, presentationFromIR, visualFromIR } from './presentationReader';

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
const QUERY_METADATA_KEYS = ['query_limit', 'data_reduction', 'sort_by_columns'] as const;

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

const HORIZONTAL_BAR_ROLE: Partial<Record<string, CanonicalDataBinding['role']>> = { value: 'x_axis', x_axis: 'y_axis' };

function reuseBindings(
  fresh: readonly CanonicalDataBinding[],
  base: CanonicalVisualPresentation | undefined,
  sameKind: boolean,
): { bindings: CanonicalDataBinding[]; sorts?: Record<string, string>; unchanged: boolean } {
  const previous = base?.bindings ?? [];
  const same = (left: CanonicalDataBinding, right: CanonicalDataBinding) => (
    left.role === right.role && left.field_name === right.field_name
  );
  if (base && previous.length === fresh.length && fresh.every((binding, index) => same(binding, previous[index]))) {
    return { bindings: [...previous], unchanged: true };
  }
  const pool = [...previous];
  const before = readStringRecord(base?.properties?.sort_by_columns) ?? {};
  const sorts: Record<string, string> = {};
  const bindings = fresh.map((binding) => {
    const exact = pool.findIndex((candidate) => same(candidate, binding));
    const turned = sameKind ? undefined : HORIZONTAL_BAR_ROLE[binding.role];
    const index = exact === -1 && turned ? pool.findIndex((candidate) => same(candidate, { ...binding, role: turned })) : exact;
    if (index === -1) {
      const twin = sameKind && binding.role === 'label' && previous.find(({ field_name }) => field_name === binding.field_name);
      return twin ? { ...binding, aggregation: twin.aggregation, display_name: twin.display_name } : binding;
    }
    const [match] = pool.splice(index, 1);
    if (match.binding_id in before) {sorts[binding.binding_id] = before[match.binding_id];}
    return {
      ...binding,
      aggregation: match.aggregation,
      display_name: match.display_name,
      format_string: match.format_string,
      sort_order: match.sort_order,
    };
  });
  return { bindings, sorts: Object.keys(sorts).length > 0 ? sorts : undefined, unchanged: false };
}

function withSort(visual: Sorted, sort: VisualSort | undefined): Sorted {
  if (jsonEqual(sortOf(visual), sort)) {return visual;}
  const { bindings } = visual;
  const hidden = bindings.findIndex((binding) => sort && hiddenSort(visual, binding) === sort.by);
  const target = hidden === -1 ? bindings.findIndex((binding) => binding.field_name === sort?.by) : hidden;
  const { sort_by_columns: columns, ...properties } = visual.properties;
  const kept = Object.entries(readStringRecord(columns) ?? {})
    .filter(([id]) => hidden !== -1 || id !== bindings[target]?.binding_id || !hiddenSort(visual, bindings[target]));
  return {
    bindings: bindings.map((binding, index) => ({
      ...binding,
      sort_order: index === target ? sort?.direction ?? null
        : index > target && (binding.role === 'series' || binding.role === 'color') ? binding.sort_order : null,
    })),
    properties: kept.length > 0 ? { ...properties, sort_by_columns: Object.fromEntries(kept) } : properties,
  };
}

function withFormats(bindings: CanonicalDataBinding[], formats: Readonly<Record<string, string>> = {}): CanonicalDataBinding[] {
  const current = formatsOf(bindings);
  return bindings.map((binding) => (formats[binding.field_name] === current[binding.field_name]
    ? binding : { ...binding, format_string: formats[binding.field_name] ?? null }));
}

function chosenStyle(format: VisualFormatSettings, base: CanonicalVisualPresentation | undefined, sameKind: boolean, tableau = false): Record<string, unknown> {
  const before = displayStyle(base);
  const { background_color: painted } = before;
  const style = sameKind ? before : painted === undefined ? {} : { background_color: painted };
  const hasLabel = Boolean(base?.bindings.some((binding) => /^label(?:_\d+)?$/.test(binding.role)));
  for (const key of SHOWN_PARTS) {
    const fallback = !(key === 'show_data_labels' && tableau && !hasLabel);
    const shown = format[key] ?? fallback;
    if (shown !== (style[key] ?? fallback)) {style[key] = shown;}
  }
  const background = format.background_color;
  if (background.toLowerCase() !== (base?.style.background_color ?? '#FFFFFF').toLowerCase()) {style.background_color = background;}
  return style;
}

const EDITOR_OWNED_PROPERTIES = ['custom_visual_spec', 'map_style', 'shape', 'show_data_labels', 'show_category_labels', 'display_style'] as const;

function carriedProperties(
  base: CanonicalVisualPresentation | undefined,
  sameKind: boolean,
  sameTitle: boolean,
  unchangedBindings: boolean,
): Record<string, unknown> {
  const carried: Record<string, unknown> = { ...base?.properties };
  for (const key of EDITOR_OWNED_PROPERTIES) {delete carried[key];}
  if (!unchangedBindings) {for (const key of QUERY_METADATA_KEYS) {delete carried[key];}}
  if (!sameKind) {delete carried.pbir_visual_type;}
  if (!sameTitle) {delete carried.paragraphs;}
  if (!sameTitle || !sameKind || !unchangedBindings) {delete carried.inline_values;}
  return carried;
}

export function visualToIR(visual: VisualLayoutSpec, base?: CanonicalVisualPresentation, tableau = false): CanonicalVisualPresentation {
  const sameKind = base !== undefined && visualFromIR(base).kind === visual.kind;
  const fresh = Object.entries(visual.data_roles)
    .map(([role, ref], index) => bindingFor(ref, role, visual.id, index))
    .filter((binding): binding is CanonicalDataBinding => binding !== null);
  const reused = reuseBindings(fresh, base, sameKind);
  const reason = base?.properties.query_unavailable_reason ?? visual.queryBlock;
  const missing = reason === 'the data source no longer has a field that this visual uses'
    || reason === 'a field this visual uses has the same name in more than one data source';
  const formats = base && !sameKind ? formatsOf(reused.bindings) : visual.number_formats;
  const { bindings, properties: carried } = withSort({
    bindings: withFormats(reused.bindings, formats),
    properties: { ...carriedProperties(base, sameKind, base?.title === visual.title, sameKind && reused.unchanged), ...(sameKind && reused.sorts && { sort_by_columns: reused.sorts }) },
  }, visual.sort);
  if (missing && base && fresh.some((item) => !base.bindings.some((previous) => previous.field_name === item.field_name))) {
    delete carried.query_unavailable_reason;
  } else if (reason !== undefined) {carried.query_unavailable_reason = reason;}
  const analysisTag = ANALYSIS_PBIR_TYPES[visual.kind];
  const baseStyle = base?.style;
  const display_style = chosenStyle(visual.format_settings, base, sameKind, tableau);
  if (!reused.unchanged && visual.kind === 'matrix' && display_style.totals) {
    const totals = display_style.totals as NonNullable<InterpretedVisual['totals']>;
    const rowDepth = bindings.filter(({ role }) => role === 'row').length;
    const columnDepth = bindings.filter(({ role }) => role === 'column').length;
    const kept = matrixTotals(totals, rowDepth, columnDepth);
    if (kept) {display_style.totals = kept;} else {delete display_style.totals;}
  }
  if (!reused.unchanged && isCellFormats(display_style.cell_formats)) {
    const values = new Set(bindings.filter(({ role }) => /^value(?:_\d+)?$/.test(role)).map(({ field_name }) => field_name));
    const kept = Object.entries(display_style.cell_formats).filter(([ref]) => values.has(ref.slice(ref.indexOf(':') + 1)));
    if (kept.length) {display_style.cell_formats = Object.fromEntries(kept);} else {delete display_style.cell_formats;}
  }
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
      ...(Object.keys(display_style).length > 0 ? { display_style } : {}),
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
  const tableau = baseIR.metadata?.origin === 'tableau';
  const updatedVisuals = snapshot.visuals.map((visual) => visualToIR(visual, baseVisuals.get(visual.id), tableau));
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
