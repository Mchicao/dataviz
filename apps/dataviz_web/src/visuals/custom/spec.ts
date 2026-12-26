const CUSTOM_VISUAL_SPEC_SCHEMA_VERSION = '1.0.0';
export const CUSTOM_VISUAL_SPEC_SCHEMA_VERSION_V2 = '2.0.0';

export const CUSTOM_MAX_DATA_POINTS = 50_000;
export const CUSTOM_MAX_LAYERS = 6;
export const CUSTOM_RENDER_BUDGET_UNITS = 5000;
export const CUSTOM_QUERY_CELL_BUDGET = 20_000;

export const CANONICAL_LAYER_ROLES = [
  'color', 'column', 'comparison_metric', 'filter_target', 'label', 'row', 'series',
  'size', 'target_metric', 'tooltip', 'value', 'x_axis', 'y_axis',
] as const;
export type CanonicalLayerRole = (typeof CANONICAL_LAYER_ROLES)[number];
const CUSTOM_LAYER_MARKS = ['bar', 'line', 'area', 'point'] as const;
export type CustomLayerMark = (typeof CUSTOM_LAYER_MARKS)[number] | 'text' | 'rect' | 'rule' | 'arc';
export type Side = 'left' | 'right';
export interface CustomAxis {
  format?: 'number' | 'currency' | 'percent' | 'compact';
  title?: string;
}

interface Channels {
  x_role: CanonicalLayerRole;
  y_role: CanonicalLayerRole;
  series_role?: CanonicalLayerRole;
  color_role?: CanonicalLayerRole;
  tooltip_role?: CanonicalLayerRole;
}

type Cartesian = Channels & {
  label_role?: CanonicalLayerRole;
  size_role?: CanonicalLayerRole;
  position?: 'group' | 'stack' | 'overlay';
  show_points?: boolean;
  mark: Exclude<CustomLayerMark, 'rect' | 'rule' | 'arc'>;
};

export interface ArcLayer {
  mark: 'arc';
  theta_role: CanonicalLayerRole;
  color_role: CanonicalLayerRole;
  label_role?: CanonicalLayerRole;
  tooltip_role?: CanonicalLayerRole;
  inner_radius?: number;
  color?: string;
  axis?: never;
}

export type CustomVisualLayer = ArcLayer | { color?: string; axis?: Side } & (
  | Cartesian
  | (Channels & { mark: 'rect'; y2_role: CanonicalLayerRole })
  | { mark: 'rect'; y_min: number; y_max: number; label?: string }
  | { mark: 'rule'; value: number; label?: string }
  | { mark: 'rule'; y_role: CanonicalLayerRole; x_role?: CanonicalLayerRole; label?: string }
);

export interface CustomVisualSpec {
  schema_version: typeof CUSTOM_VISUAL_SPEC_SCHEMA_VERSION | typeof CUSTOM_VISUAL_SPEC_SCHEMA_VERSION_V2;
  max_data_points: number;
  layers: CustomVisualLayer[];
  axes?: Partial<Record<Side, CustomAxis>>;
  palette?: 'categorical' | 'sequential' | 'diverging';
  selection?: { role: CanonicalLayerRole };
}

export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function check(valid: unknown, field: string): asserts valid {
  if (!valid) {throw new Error(`custom_visual_spec: ${field} inválido`);}
}

type Test = (value: unknown) => boolean;
type Rules = Record<string, Test>;
function fields(value: unknown, required: Rules, optional: Rules = {}) {
  check(isRecord(value), 'objeto');
  for (const key of Object.keys(required)) {check(Object.hasOwn(value, key), key);}
  const rules = { ...required, ...optional };
  for (const [key, item] of Object.entries(value)) {
    check(Object.hasOwn(rules, key) && rules[key](item), key);
  }
}

const oneOf = (...values: unknown[]): Test => (value) => values.includes(value);
const role = oneOf(...CANONICAL_LAYER_ROLES);
const sides = oneOf('left', 'right');
const xy = { x_role: role, y_role: role };
const channels = { series_role: role, color_role: role, tooltip_role: role };
const color: Test = (value) => typeof value === 'string' && /^#[0-9a-f]{6}$/i.test(value);
const showPoints = oneOf(true, false);
const unsafe = /[\p{Cc}<>{}[\];:=`\\]|\/\/|\/\*|\*\/|--|\b(?:www\.|(?:[a-z0-9-]+\.)+[a-z]{2,}\b|(?:select|insert|update|delete|merge|create|drop|alter|truncate|exec|execute|grant|revoke|union|import|export|function|const|var|let|throw)\s+|(?:alert|confirm|prompt|eval|fetch|url|expression)\s*\()|[a-z_$][a-z0-9_$.]*\(/iu;
const label: Test = (value) => typeof value === 'string' && [...value].length <= 80 && !unsafe.test(value);

function parseLayer(raw: unknown, v2: boolean): CustomVisualLayer {
  check(isRecord(raw), 'layer');
  const layer = { ...raw };
  const { mark } = layer;
  const base = { color, axis: sides };
  const finite = Number.isFinite;
  if (!v2) {
    for (const key of ['color', 'show_points']) {
      if (layer[key] === null || layer[key] === undefined) {delete layer[key];}
    }
    fields(layer, { mark: oneOf(...CUSTOM_LAYER_MARKS), ...xy }, { color, show_points: showPoints });
  } else if (mark === 'arc') {
    fields(layer, { mark: oneOf('arc'), theta_role: role, color_role: role }, {
      color, label_role: role, tooltip_role: role,
      inner_radius: (n) => typeof n === 'number' && n >= 0 && n <= 0.9,
    });
  } else {
    if (!('axis' in layer)) {layer.axis = 'left';}
    if (mark === 'rule') {
      const rule = { ...base, label };
      if ('value' in layer) {fields(layer, { mark: oneOf(mark), value: finite }, rule);}
      else {fields(layer, { mark: oneOf(mark), y_role: role }, { ...rule, x_role: role });}
    } else if (mark === 'rect') {
      if ('y_min' in layer || 'y_max' in layer) {
        check(typeof layer.y_min === 'number' && typeof layer.y_max === 'number' && layer.y_min <= layer.y_max, 'y_min');
        fields(layer, { mark: oneOf(mark), y_min: finite, y_max: finite }, { ...base, label });
      } else {
        fields(layer, { mark: oneOf(mark), ...xy, y2_role: role }, { ...base, ...channels });
      }
    } else {
      const rules: Rules = { ...base, ...channels, size_role: role, label_role: role };
      if (mark === 'bar' || mark === 'area') {rules.position = oneOf('group', 'stack', 'overlay');}
      if (mark === 'line' || mark === 'area') {rules.show_points = showPoints;}
      fields(layer, { mark: oneOf(...CUSTOM_LAYER_MARKS, 'text'), ...xy }, rules);
    }
  }
  return layer as CustomVisualLayer;
}

export function parseCustomVisualSpec(payload: unknown): CustomVisualSpec {
  check(isRecord(payload), 'objeto');
  const v2 = payload.schema_version === CUSTOM_VISUAL_SPEC_SCHEMA_VERSION_V2;
  fields(payload, {
    schema_version: oneOf(CUSTOM_VISUAL_SPEC_SCHEMA_VERSION, CUSTOM_VISUAL_SPEC_SCHEMA_VERSION_V2),
    max_data_points: (n) => typeof n === 'number' && Number.isInteger(n) && n >= 1 && n <= CUSTOM_MAX_DATA_POINTS,
    layers: (items) => Array.isArray(items) && items.length >= 1 && items.length <= CUSTOM_MAX_LAYERS,
  }, v2 ? { palette: oneOf('categorical', 'sequential', 'diverging'), axes: isRecord, selection: isRecord } : {});
  const spec = { ...payload, layers: Array.from(payload.layers as unknown[], (item) => parseLayer(item, v2)) } as CustomVisualSpec;
  const polar = spec.layers[0].mark === 'arc';
  check(spec.layers.every((layer) => (layer.mark === 'arc') === polar), 'layers');
  if (spec.axes) {
    for (const [side, axis] of Object.entries(spec.axes)) {
      check(sides(side), side);
      fields(axis, {}, {
        format: oneOf('number', 'currency', 'percent', 'compact'),
        title: (s) => typeof s === 'string' && !!s.trim() && label(s),
      });
    }
  }
  if (spec.selection) {
    fields(spec.selection, { role: oneOf(...uniqueRolesForSpec(spec)) });
  }
  return spec;
}

export function uniqueRolesForSpec(spec: CustomVisualSpec): CanonicalLayerRole[] {
  const roles = new Set<CanonicalLayerRole>();
  for (const layer of spec.layers) {
    for (const [key, value] of Object.entries(layer)) {
      if (key.endsWith('_role')) {roles.add(value as CanonicalLayerRole);}
    }
  }
  return [...roles];
}

function renderUnitsPerRow(layer: CustomVisualLayer): number {
  if ('value' in layer || 'y_min' in layer) {return 0;}
  const points = (layer.mark === 'line' || layer.mark === 'area') && layer.show_points;
  return 1 + Number(!!points) + Number('label_role' in layer);
}

function totalUnits(spec: CustomVisualSpec, points: number): number {
  return spec.layers.reduce((sum, layer) => {
    const units = renderUnitsPerRow(layer);
    return sum + (units ? units * points : 1);
  }, 0);
}

export interface CustomCostReport {
  basis: 'structural' | 'actual';
  data_points: number;
  unique_roles: number;
  query_cells: number;
  render_units: number;
  within_query_budget: boolean;
  within_render_budget: boolean;
  truncated: boolean;
}

function buildReport(
  basis: 'structural' | 'actual',
  dataPoints: number,
  uniqueRoles: number,
  queryCells: number,
  renderUnits: number,
  truncated: boolean,
): CustomCostReport {
  const withinQuery = queryCells <= CUSTOM_QUERY_CELL_BUDGET;
  const withinRender = renderUnits <= CUSTOM_RENDER_BUDGET_UNITS;
  return {
    basis,
    data_points: dataPoints,
    query_cells: queryCells,
    render_units: renderUnits,
    truncated,
    unique_roles: uniqueRoles,
    within_query_budget: withinQuery,
    within_render_budget: withinRender,
  };
}

export function estimateStructuralCost(spec: CustomVisualSpec): CustomCostReport {
  const uniqueRoles = uniqueRolesForSpec(spec).length;
  const dataPoints = spec.max_data_points;
  const renderUnits = totalUnits(spec, dataPoints);
  return buildReport(
    'structural',
    dataPoints,
    uniqueRoles,
    dataPoints * uniqueRoles,
    renderUnits,
    false,
  );
}

export function estimateActualCost(
  spec: CustomVisualSpec,
  dataPoints: number,
  sourceCount?: number,
): CustomCostReport {
  const uniqueRoles = uniqueRolesForSpec(spec).length;
  const points = Math.max(0, Math.floor(dataPoints));
  const renderUnits = totalUnits(spec, points);
  const truncated = sourceCount !== undefined && sourceCount > points;
  return buildReport(
    'actual',
    points,
    uniqueRoles,
    points * uniqueRoles,
    renderUnits,
    truncated,
  );
}

export interface CustomVisualOpLike {
  kind: string;
  payload?: { kind?: string; title?: string; custom_spec?: unknown } | undefined;
}

export function customVisualOpsRequireConfirmation(
  visualOps: readonly CustomVisualOpLike[],
): boolean {
  return visualOps.some((op) => {
    if (op.kind === 'remove' || op.payload?.kind !== 'custom_visual') {return false;}
    try {
      const report = estimateStructuralCost(parseCustomVisualSpec(op.payload.custom_spec));
      return !report.within_query_budget || !report.within_render_budget;
    } catch {
      return false;
    }
  });
}
