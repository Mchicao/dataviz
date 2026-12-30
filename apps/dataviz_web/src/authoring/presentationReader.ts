import type {
  CanonicalDataBinding,
  CanonicalVisualPresentation,
  PresentationIR,
  PresentationSnapshot,
  VisualFormatSettings,
  VisualLayoutSpec,
  VisualSort,
} from './types';
import { FIGURE_FORMS } from '../runtime/types';
import type { FigureSpec, VisualLook } from '../runtime/types';
import { parseCustomVisualSpec } from '../visuals/custom/spec';
import { analysisKindForPbirType } from './analysisRoles';
import type { CustomVisualSpec } from '../visuals/custom/spec';

export const PRESENTATION_IR_SCHEMA_VERSION = '1.0.0' as const;
export const DEFAULT_PALETTE = ['#2563EB', '#10B981', '#F59E0B', '#EF4444', '#8B5CF6'];

export type Sorted = Pick<CanonicalVisualPresentation, 'bindings' | 'properties'>;

export function hiddenSort({ properties }: Sorted, binding: CanonicalDataBinding | undefined): string | undefined {
  const target = binding && readStringRecord(properties?.sort_by_columns)?.[binding.binding_id];
  return target?.startsWith('measure:') ? target.slice('measure:'.length) : undefined;
}

export function sortOf(visual: Sorted): VisualSort | undefined {
  const first = visual.bindings.find((binding) => binding.sort_order === 'asc' || binding.sort_order === 'desc');
  return first && { by: hiddenSort(visual, first) ?? first.field_name, direction: first.sort_order === 'desc' ? 'desc' : 'asc' };
}

export const formatsOf = (bindings: readonly CanonicalDataBinding[]): Record<string, string> => Object.fromEntries(
  bindings.flatMap((binding) => (binding.format_string ? [[binding.field_name, binding.format_string]] : [])),
);

export const SHOWN_PARTS = ['show_title', 'show_data_labels', 'show_category_labels'] as const;

export function displayStyle(visual?: CanonicalVisualPresentation): Record<string, unknown> {
  const style = visual?.properties?.display_style;
  return style && typeof style === 'object' ? { ...style } : {};
}

export function readStringRecord(value: unknown): Record<string, string> | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) {return null;}
  const entries = Object.entries(value);
  if (!entries.every(([key, item]) => key && typeof item === 'string')) {return null;}
  return Object.fromEntries(entries) as Record<string, string>;
}

function isFigure(value: unknown): value is FigureSpec {
  return typeof value === 'object' && value !== null && 'form' in value && FIGURE_FORMS.some((form) => form === value.form);
}

function nonDefaultColor(color: string | undefined, fallback: string) {
  return color && /^#[0-9a-f]{6}$/i.test(color) && color.toUpperCase() !== fallback ? color : undefined;
}

export function chosenAccent({ format_settings: { accent_color }, paletteAccent }: VisualLayoutSpec): string | undefined {
  return nonDefaultColor(accent_color, '#111827') ?? paletteAccent;
}

const LOOK_PROPERTIES = ['paragraphs', 'series_colors', 'category_colors', 'color_scale', 'axes', 'axis_ranges', 'shared_axis', 'line_type', 'label_color', 'reference_lines'] as const;
const LOOK_STYLES = ['font_family', 'underline', 'title_background_color', 'color'] as const;

function lookOf(visual: CanonicalVisualPresentation): VisualLook | undefined {
  const { properties = {}, style } = visual;
  const display = displayStyle(visual);
  const look = Object.fromEntries([
    ...LOOK_PROPERTIES.map((key) => [key, properties[key]]),
    ...LOOK_STYLES.map((key) => [key, display[key]]),
    ['border', style.border_width_px > 0 ? { color: style.border_color, width: style.border_width_px } : undefined],
    ['color_palette', nonDefaultColor(style.color_palette?.[0], DEFAULT_PALETTE[0]) && style.color_palette],
  ].filter(([, value]) => value !== undefined && value !== null));
  return Object.keys(look).length > 0 ? look : undefined;
}

export function visualFromIR(visual: CanonicalVisualPresentation, tableau = false): VisualLayoutSpec {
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
  const look = lookOf(visual);
  const inline = kind === 'text_box' ? look?.paragraphs?.flatMap(({ runs }) => runs.map((run) => run.measure_ref)) : undefined;
  const dataRoles = storedRoles ?? visual.bindings.reduce<Record<string, string>>((roles, binding) => {
    const role = binding.role === 'x_axis' && !['custom_visual', 'density', 'polygon'].includes(kind) ? 'category' : binding.role;
    let key = role;
    for (let index = 2; key in roles; index += 1) {key = `${role}_${index}`;}
    const measure = `measure:${binding.field_name}`;
    roles[key] = role === 'value' && !binding.aggregation && inline?.includes(measure) ? measure : `field:${binding.field_name}`;
    return roles;
  }, {});
  const style = displayStyle(visual);
  const text = Object.fromEntries(['text_color', 'font_size_pt', 'bold', 'italic', 'text_align', 'vertical_align']
    .filter((key) => Object.hasOwn(style, key)).map((key) => [key, style[key]]));
  const hasLabel = Object.keys(dataRoles).some((role) => /^label(?:_\d+)?$/.test(role));
  const isShown = (key: typeof SHOWN_PARTS[number]) => (
    style[key] ?? properties[`editor_${key}`] ?? !(key === 'show_data_labels' && tableau && !hasLabel)
  ) !== false;
  const format: VisualFormatSettings = {
    accent_color: visual.style.primary_color,
    background_color: visual.style.background_color,
    show_title: isShown('show_title'),
    show_data_labels: isShown('show_data_labels'),
    show_category_labels: isShown('show_category_labels'),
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
  const number_formats = formatsOf(visual.bindings);
  const sort = sortOf(visual);
  const paletteAccent = nonDefaultColor(visual.style.color_palette?.[0], DEFAULT_PALETTE[0]);
  return {
    data_roles: dataRoles,
    ...(typeof properties.query_unavailable_reason === 'string' ? { queryBlock: properties.query_unavailable_reason } : {}),
    format_settings: format,
    ...(paletteAccent && { paletteAccent }),
    ...(look && { look, look_title: visual.title }),
    ...(Object.keys(text).length > 0 && { display_style: text }),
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
    ...(Object.keys(number_formats).length > 0 ? { number_formats } : {}),
    ...(sort ? { sort } : {}),
    ...(visual.is_visible === false ? { hidden: true as const } : {}),
    ...(visual.geometry.z_index ? { layer: visual.geometry.z_index } : {}),
    ...(visual.accessibility?.tab_index ? { tab_order: visual.accessibility.tab_index } : {}),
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
  const picture = ir.metadata?.pbi_backgrounds === true && page.properties?.image;
  const tableau = ir.metadata?.origin === 'tableau';
  return {
    ...(ir.metadata?.pbi_backgrounds === true && { pbi_backgrounds: true }),
    canvas: {
      background_color: page.theme?.background_color ?? ir.theme?.background_color ?? '#FFFFFF',
      height: page.height ?? 760,
      width: page.width ?? 1200,
      ...(picture ? { picture } : {}),
    },
    visuals: page.visuals.map((visual) => visualFromIR(visual, tableau)),
  };
}
