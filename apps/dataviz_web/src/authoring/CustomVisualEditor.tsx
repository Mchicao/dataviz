import { useState } from 'react';
import type { InspectorPanelProps } from './InspectorPanel';
import type { SemanticModel, VisualLayoutSpec } from './types';
import {
  CANONICAL_LAYER_ROLES,
  CUSTOM_MAX_DATA_POINTS,
  CUSTOM_MAX_LAYERS,
  CUSTOM_QUERY_CELL_BUDGET,
  CUSTOM_RENDER_BUDGET_UNITS,
  CUSTOM_VISUAL_SPEC_SCHEMA_VERSION_V2,
  estimateStructuralCost,
  parseCustomVisualSpec,
  uniqueRolesForSpec,
} from '../visuals/custom/spec';
import type {
  CanonicalLayerRole,
  CustomAxis,
  CustomLayerMark,
  CustomVisualSpec,
  Side,
} from '../visuals/custom/spec';
import { tr } from '../uiText';

type CustomVisualEditorProps = Pick<InspectorPanelProps, 'model' | 'onUpdateVisual'> & {
  selected: VisualLayoutSpec;
};

type LayerDraft = Record<string, unknown>;
type AxisFormat = NonNullable<CustomAxis['format']>;
type PaletteKind = NonNullable<CustomVisualSpec['palette']>;

const ALL_MARKS: readonly CustomLayerMark[] = ['bar', 'line', 'area', 'point', 'text', 'rect', 'rule', 'arc'];
const PALETTES: readonly PaletteKind[] = ['categorical', 'sequential', 'diverging'];
const AXIS_FORMATS: readonly AxisFormat[] = ['number', 'currency', 'percent', 'compact'];
const POSITIONS = ['group', 'stack', 'overlay'] as const;
const MEASURE_ROLES = new Set<CanonicalLayerRole>(['y_axis', 'value', 'comparison_metric', 'target_metric', 'size', 'min', 'max']);

function canonicalRoleOf(role: string): CanonicalLayerRole | null {
  const mapped = role === 'category' ? 'x_axis' : role;
  return (CANONICAL_LAYER_ROLES as readonly string[]).includes(mapped)
    ? (mapped as CanonicalLayerRole)
    : null;
}

function boundCanonicalRoles(dataRoles: Record<string, string>): CanonicalLayerRole[] {
  const seen = new Set<CanonicalLayerRole>();
  for (const role of Object.keys(dataRoles)) {
    const canonical = canonicalRoleOf(role);
    if (canonical) {seen.add(canonical);}
  }
  return [...seen];
}

function defaultRolesFor(dataRoles: Record<string, string>): { x: CanonicalLayerRole; y: CanonicalLayerRole } {
  const bound = boundCanonicalRoles(dataRoles);
  const x = bound.includes('x_axis')
    ? 'x_axis'
    : bound.find((r) => !MEASURE_ROLES.has(r)) ?? 'x_axis';
  const y = bound.includes('y_axis')
    ? 'y_axis'
    : bound.includes('value')
      ? 'value'
      : bound.find((r) => MEASURE_ROLES.has(r)) ?? 'y_axis';
  return { x, y };
}

function ensureRoleBindings(
  spec: CustomVisualSpec,
  dataRoles: Record<string, string>,
  model: SemanticModel,
): Record<string, string> {
  const needed = uniqueRolesForSpec(spec).filter((role) => !dataRoles[role]);
  if (needed.length === 0) {return dataRoles;}
  const next = { ...dataRoles };
  const fields = model.entities.flatMap((e) => e.fields);
  const firstCat = fields.find((f) => f.data_type !== 'integer' && f.data_type !== 'decimal')?.name
    ?? fields[0]?.name;
  const firstMetric = model.metrics[0]?.name;
  const firstNum = fields.find((f) => f.data_type === 'integer' || f.data_type === 'decimal')?.name;
  const numericRef = firstMetric ? `measure:${firstMetric}` : firstNum ? `field:${firstNum}` : undefined;
  const catRef = firstCat ? `field:${firstCat}` : numericRef;
  for (const role of needed) {
    if (role === 'x_axis' && next.category) {
      next.x_axis = next.category;
      delete next.category;
      continue;
    }
    const numeric = MEASURE_ROLES.has(role) || spec.layers.some((layer) => layer.mark === 'arc' && layer.theta_role === role);
    const ref = numeric ? numericRef ?? catRef : catRef;
    if (ref) {next[role] = ref;}
  }
  return next;
}

function normalizeDraftSpec(selected: VisualLayoutSpec): Record<string, unknown> {
  const existing = selected.custom_spec;
  if (existing) {
    return {
      ...existing,
      schema_version: CUSTOM_VISUAL_SPEC_SCHEMA_VERSION_V2,
      layers: existing.layers.map((layer) => layer.mark === 'arc' ? layer : { axis: 'left', ...layer }),
    };
  }
  const { x, y } = defaultRolesFor(selected.data_roles);
  return {
    schema_version: CUSTOM_VISUAL_SPEC_SCHEMA_VERSION_V2,
    max_data_points: 1000,
    layers: [{ axis: 'left', mark: 'bar', x_role: x, y_role: y }],
  };
}

function isConstantRule(layer: LayerDraft): boolean {
  return layer.mark === 'rule' && 'value' in layer;
}

function isConstantRect(layer: LayerDraft): boolean {
  return layer.mark === 'rect' && ('y_min' in layer || 'y_max' in layer);
}

function convertLayerMark(
  layer: LayerDraft,
  nextMark: CustomLayerMark,
  defaults: { x: CanonicalLayerRole; y: CanonicalLayerRole },
): LayerDraft {
  const base: LayerDraft = { mark: nextMark };
  if (typeof layer.color === 'string') {base.color = layer.color;}
  if (nextMark === 'arc') {
    for (const key of ['label_role', 'tooltip_role']) {
      if (typeof layer[key] === 'string') {base[key] = layer[key];}
    }
    return { ...base, theta_role: layer.y_role ?? defaults.y, color_role: layer.color_role ?? layer.x_role ?? defaults.x };
  }
  base.axis = layer.axis === 'right' ? 'right' : 'left';
  if (nextMark === 'rule') {
    return { ...base, value: typeof layer.value === 'number' && Number.isFinite(layer.value) ? layer.value : 0 };
  }
  if (nextMark === 'rect') {
    const yMin = typeof layer.y_min === 'number' && Number.isFinite(layer.y_min) ? layer.y_min : 0;
    const yMax = typeof layer.y_max === 'number' && Number.isFinite(layer.y_max) ? Math.max(yMin, layer.y_max) : yMin + 100;
    return { ...base, y_min: yMin, y_max: yMax };
  }
  const xRole = layer.mark === 'arc' ? layer.color_role : layer.x_role ?? defaults.x;
  const yRole = layer.theta_role ?? layer.y_role ?? defaults.y;
  const next: LayerDraft = { ...base, x_role: xRole, y_role: yRole };
  for (const ch of ['series_role', 'color_role', 'tooltip_role', 'size_role', 'label_role'] as const) {
    if (typeof layer[ch] === 'string') {next[ch] = layer[ch];}
  }
  if ((nextMark === 'bar' || nextMark === 'area') && typeof layer.position === 'string') {
    next.position = layer.position;
  }
  if ((nextMark === 'line' || nextMark === 'area') && typeof layer.show_points === 'boolean') {
    next.show_points = layer.show_points;
  }
  return next;
}

function cleanSpecCandidate(raw: Record<string, unknown>): Record<string, unknown> {
  const next: Record<string, unknown> = {
    schema_version: CUSTOM_VISUAL_SPEC_SCHEMA_VERSION_V2,
    max_data_points: raw.max_data_points,
    layers: raw.layers,
  };
  if (raw.palette) {next.palette = raw.palette;}
  if (raw.axes && typeof raw.axes === 'object') {
    const axes: Record<string, CustomAxis> = {};
    for (const side of ['left', 'right'] as const) {
      const entry = (raw.axes as Record<string, CustomAxis | undefined>)[side];
      if (!entry) {continue;}
      const cleaned: CustomAxis = {};
      if (entry.format) {cleaned.format = entry.format;}
      if (entry.title) {cleaned.title = entry.title;}
      if (Object.keys(cleaned).length > 0) {axes[side] = cleaned;}
    }
    if (Object.keys(axes).length > 0) {next.axes = axes;}
  }
  if (raw.selection && typeof raw.selection === 'object' && (raw.selection as { role?: string }).role) {
    next.selection = { role: (raw.selection as { role: string }).role };
  }
  return next;
}

export default function CustomVisualEditor({ model, onUpdateVisual, selected }: CustomVisualEditorProps) {
  const specKey = `${selected.id}:${JSON.stringify(selected.custom_spec ?? null)}`;
  const [state, setState] = useState<{ draft: Record<string, unknown>; error: string; key: string }>(() => ({
    draft: normalizeDraftSpec(selected),
    error: '',
    key: specKey,
  }));
  if (state.key !== specKey) {
    setState({ draft: normalizeDraftSpec(selected), error: '', key: specKey });
  }
  const { draft, error } = state;

  const defaults = defaultRolesFor(selected.data_roles);
  const layers = Array.isArray(draft.layers) ? (draft.layers as LayerDraft[]) : [];
  const polar = layers[0]?.mark === 'arc';

  let parsed: CustomVisualSpec | null = null;
  let liveError = error;
  try {
    parsed = parseCustomVisualSpec(cleanSpecCandidate(draft));
  } catch (error_: unknown) {
    liveError = error_ instanceof Error ? error_.message : tr('Especificación inválida', 'Invalid specification');
  }
  const cost = parsed ? estimateStructuralCost(parsed) : null;
  const selectableRoles = parsed ? uniqueRolesForSpec(parsed) : [];

  const commitDraft = (updater: (prev: Record<string, unknown>) => Record<string, unknown>, message: string) => {
    const rawNext = updater(draft);
    const cleaned = cleanSpecCandidate(rawNext);
    if (cleaned.selection && Array.isArray(cleaned.layers)) {
      const roleSet = new Set<string>();
      for (const layer of cleaned.layers as LayerDraft[]) {
        for (const [k, v] of Object.entries(layer)) {
          if (k.endsWith('_role') && typeof v === 'string') {roleSet.add(v);}
        }
      }
      const selRole = (cleaned.selection as { role?: string }).role;
      if (selRole && !roleSet.has(selRole)) {delete cleaned.selection;}
    }
    try {
      const valid = parseCustomVisualSpec(cleaned);
      setState({ draft: cleaned, error: '', key: `${selected.id}:${JSON.stringify(valid)}` });
      const data_roles = ensureRoleBindings(valid, selected.data_roles, model);
      onUpdateVisual({ ...selected, custom_spec: valid, data_roles, kind: 'custom_visual' }, message);
    } catch (error_: unknown) {
      setState({
        draft: cleaned,
        error: error_ instanceof Error ? error_.message : tr('Especificación inválida', 'Invalid specification'),
        key: specKey,
      });
    }
  };

  const patchLayer = (index: number, updater: (layer: LayerDraft) => LayerDraft, message: string) => {
    commitDraft((prev) => {
      const prevLayers = Array.isArray(prev.layers) ? (prev.layers as LayerDraft[]) : [];
      return {
        ...prev,
        layers: prevLayers.map((layer, i) => (i === index ? updater({ ...layer }) : layer)),
      };
    }, message);
  };

  const changeMark = (index: number, mark: CustomLayerMark) => {
    const convert = (layer: LayerDraft) => convertLayerMark(layer, mark, defaults);
    if ((mark === 'arc') !== polar && layers.length > 1) {
      commitDraft((prev) => ({ ...prev, layers: layers.map(convert) }), tr('Cambiar marca de todas las capas', 'Change mark of all layers'));
    } else {
      patchLayer(index, convert, tr(`Cambiar marca de capa ${index + 1}`, `Change mark of layer ${index + 1}`));
    }
  };

  const addLayer = () => {
    if (layers.length >= CUSTOM_MAX_LAYERS) {return;}
    commitDraft((prev) => {
      const prevLayers = Array.isArray(prev.layers) ? (prev.layers as LayerDraft[]) : [];
      const added = convertLayerMark({}, polar ? 'arc' : 'line', defaults);
      return { ...prev, layers: [...prevLayers, added] };
    }, tr('Agregar capa de visual personalizado', 'Add custom visual layer'));
  };

  const removeLayer = (index: number) => {
    if (layers.length <= 1) {return;}
    commitDraft((prev) => {
      const prevLayers = Array.isArray(prev.layers) ? (prev.layers as LayerDraft[]) : [];
      return { ...prev, layers: prevLayers.filter((_, i) => i !== index) };
    }, tr('Eliminar capa de visual personalizado', 'Delete custom visual layer'));
  };

  const moveLayer = (index: number, delta: -1 | 1) => {
    const target = index + delta;
    if (target < 0 || target >= layers.length) {return;}
    commitDraft((prev) => {
      const prevLayers = [...(Array.isArray(prev.layers) ? (prev.layers as LayerDraft[]) : [])];
      const [moved] = prevLayers.splice(index, 1);
      prevLayers.splice(target, 0, moved);
      return { ...prev, layers: prevLayers };
    }, tr('Reordenar capas de visual personalizado', 'Reorder custom visual layers'));
  };

  const patchAxisFormat = (side: Side, format: string) => {
    commitDraft((prev) => {
      const prevAxes = (prev.axes && typeof prev.axes === 'object' ? prev.axes : {}) as Record<string, CustomAxis | undefined>;
      const prevSide = prevAxes[side] ?? {};
      const nextSide: CustomAxis = { ...prevSide };
      if (format) {nextSide.format = format as AxisFormat;} else {delete nextSide.format;}
      return { ...prev, axes: { ...prevAxes, [side]: nextSide } };
    }, tr(`Cambiar formato de eje ${side === 'left' ? 'izquierdo' : 'derecho'}`, `Change ${side} axis format`));
  };

  const axesDraft = (draft.axes && typeof draft.axes === 'object' ? draft.axes : {}) as Partial<Record<Side, CustomAxis>>;
  const selectionRole = (draft.selection && typeof draft.selection === 'object'
    ? (draft.selection as { role?: string }).role
    : '') ?? '';

  return (
    <section className="dv-property-section" aria-label={tr('Editor de capas personalizado', 'Custom layer editor')}>
      <div className="dv-section-heading">
        <h2>{tr('Capas personalizadas (v2)', 'Custom layers (v2)')}</h2>
        <span>{`${layers.length}/${CUSTOM_MAX_LAYERS}`}</span>
      </div>

      <div className="dv-property-grid">
        <label>
          {tr('Máx. puntos', 'Max. points')}
          <input
            aria-label={tr('Máximo de puntos', 'Maximum points')}
            max={CUSTOM_MAX_DATA_POINTS}
            min={1}
            onChange={(e) => commitDraft(
              (prev) => ({ ...prev, max_data_points: Number(e.currentTarget.value) }),
              tr('Cambiar máximo de puntos', 'Change maximum points'),
            )}
            type="number"
            value={typeof draft.max_data_points === 'number' && Number.isFinite(draft.max_data_points) ? draft.max_data_points : ''}
          />
        </label>
        <label>
          {tr('Paleta', 'Palette')}
          <select
            aria-label={tr('Paleta de colores', 'Color palette')}
            onChange={(e) => commitDraft((prev) => {
              const next = { ...prev };
              if (e.currentTarget.value) {next.palette = e.currentTarget.value;} else {delete next.palette;}
              return next;
            }, tr('Cambiar paleta', 'Change palette'))}
            value={typeof draft.palette === 'string' ? draft.palette : ''}
          >
            <option value="">{tr('Predeterminada', 'Default')}</option>
            {PALETTES.map((p) => <option key={p} value={p}>{p}</option>)}
          </select>
        </label>
      </div>

      {!polar && <div className="dv-property-grid">
        <label>
          {tr('Eje izquierdo', 'Left axis')}
          <select
            aria-label={tr('Formato eje izquierdo', 'Left axis format')}
            onChange={(e) => patchAxisFormat('left', e.currentTarget.value)}
            value={axesDraft.left?.format ?? ''}
          >
            <option value="">Auto</option>
            {AXIS_FORMATS.map((f) => <option key={f} value={f}>{f}</option>)}
          </select>
        </label>
        <label>
          {tr('Eje derecho', 'Right axis')}
          <select
            aria-label={tr('Formato eje derecho', 'Right axis format')}
            onChange={(e) => patchAxisFormat('right', e.currentTarget.value)}
            value={axesDraft.right?.format ?? ''}
          >
            <option value="">Auto</option>
            {AXIS_FORMATS.map((f) => <option key={f} value={f}>{f}</option>)}
          </select>
        </label>
      </div>}

      <label>
        {tr('Rol de selección', 'Selection role')}
        <select
          aria-label={tr('Rol de selección', 'Selection role')}
          onChange={(e) => commitDraft((prev) => {
            const next = { ...prev };
            if (e.currentTarget.value) {next.selection = { role: e.currentTarget.value };} else {delete next.selection;}
            return next;
          }, tr('Cambiar rol de selección', 'Change selection role'))}
          value={selectionRole}
        >
          <option value="">{tr('Sin selección', 'No selection')}</option>
          {selectableRoles.map((role) => <option key={role} value={role}>{role}</option>)}
        </select>
      </label>

      {liveError && <p className="dv-proposal-error" role="alert">{liveError}</p>}

      {cost && (
        <div
          aria-label={tr('Estimación de costo', 'Cost estimate')}
          data-cost-over-budget={!cost.within_render_budget || !cost.within_query_budget ? 'true' : 'false'}
          style={{
            background: !cost.within_render_budget || !cost.within_query_budget ? '#fff5f5' : '#f4f7fa',
            border: `1px solid ${!cost.within_render_budget || !cost.within_query_budget ? '#e4a7a7' : '#d4dde5'}`,
            borderRadius: 5,
            color: !cost.within_render_budget || !cost.within_query_budget ? '#8e2525' : '#4f6172',
            fontSize: 10,
            marginBottom: 8,
            padding: '6px 8px',
          }}
        >
          {tr(`Render: ${cost.render_units} / ${CUSTOM_RENDER_BUDGET_UNITS} · Celdas: ${cost.query_cells} / ${CUSTOM_QUERY_CELL_BUDGET}`, `Render: ${cost.render_units} / ${CUSTOM_RENDER_BUDGET_UNITS} · Cells: ${cost.query_cells} / ${CUSTOM_QUERY_CELL_BUDGET}`)}
        </div>
      )}

      <div style={{ display: 'grid', gap: 8 }}>
        {layers.map((layer, index) => {
          const mark = (typeof layer.mark === 'string' ? layer.mark : 'bar') as CustomLayerMark;
          const constRule = isConstantRule(layer);
          const constRect = isConstantRect(layer);
          const hasColor = typeof layer.color === 'string' && /^#[0-9a-f]{6}$/i.test(layer.color);
          const showPosition = mark === 'bar' || mark === 'area';
          const showPoints = mark === 'line' || mark === 'area';
          const roleSelect = (key: string, label: string, fallback?: CanonicalLayerRole) => (
            <label style={{ minWidth: 0 }}>
              {label}
              <select
                aria-label={tr(`${label} capa ${index + 1}`, `${label} layer ${index + 1}`)}
                onChange={(e) => patchLayer(index, (prev) => {
                  if (e.currentTarget.value) {prev[key] = e.currentTarget.value;} else {delete prev[key];}
                  return prev;
                }, tr(`Cambiar ${label.toLowerCase()} de capa ${index + 1}`, `Change ${label.toLowerCase()} of layer ${index + 1}`))}
                value={typeof layer[key] === 'string' ? layer[key] : fallback ?? ''}
              >
                {!fallback && <option value="">{tr('Ninguno', 'None')}</option>}
                {CANONICAL_LAYER_ROLES.map((role) => <option key={role} value={role}>{role}</option>)}
              </select>
            </label>
          );
          return (
            <fieldset
              key={index}
              style={{ border: '1px solid #d4dde5', borderRadius: 6, margin: 0, padding: '8px' }}
            >
              <div style={{ alignItems: 'center', display: 'flex', gap: 4, justifyContent: 'space-between', marginBottom: 6 }}>
                <strong style={{ fontSize: 11 }}>{tr(`Capa ${index + 1}`, `Layer ${index + 1}`)}</strong>
                <div style={{ display: 'flex', gap: 3 }}>
                  <button
                    aria-label={tr(`Subir capa ${index + 1}`, `Move layer ${index + 1} up`)}
                    disabled={index === 0}
                    onClick={() => moveLayer(index, -1)}
                    type="button"
                  >
                    ↑
                  </button>
                  <button
                    aria-label={tr(`Bajar capa ${index + 1}`, `Move layer ${index + 1} down`)}
                    disabled={index === layers.length - 1}
                    onClick={() => moveLayer(index, 1)}
                    type="button"
                  >
                    ↓
                  </button>
                  <button
                    aria-label={tr(`Eliminar capa ${index + 1}`, `Delete layer ${index + 1}`)}
                    disabled={layers.length <= 1}
                    onClick={() => removeLayer(index)}
                    type="button"
                  >
                    ×
                  </button>
                </div>
              </div>

              <div className="dv-property-grid">
                <label style={{ minWidth: 0 }}>
                  {tr('Marca', 'Mark')}
                  <select
                    aria-label={tr(`Marca capa ${index + 1}`, `Mark layer ${index + 1}`)}
                    onChange={(e) => changeMark(index, e.currentTarget.value as CustomLayerMark)}
                    value={mark}
                  >
                    {ALL_MARKS.map((m) => <option key={m} value={m}>
                      {m}{layers.length > 1 && (m === 'arc') !== polar ? tr(' (todas las capas)', ' (all layers)') : ''}
                    </option>)}
                  </select>
                </label>
                {polar ? <label style={{ minWidth: 0 }}>
                  {tr('Radio interior', 'Inner radius')}
                  <input
                    aria-label={tr(`Radio interior capa ${index + 1}`, `Inner radius layer ${index + 1}`)}
                    max={0.9}
                    min={0}
                    onChange={(e) => patchLayer(index, (prev) => {
                      if (e.currentTarget.value) {prev.inner_radius = e.currentTarget.valueAsNumber;} else {delete prev.inner_radius;}
                      return prev;
                    }, tr(`Cambiar radio interior de capa ${index + 1}`, `Change inner radius of layer ${index + 1}`))}
                    placeholder="0"
                    step="any"
                    type="number"
                    value={typeof layer.inner_radius === 'number' ? layer.inner_radius : ''}
                  />
                </label> : <label>
                  {tr('Eje', 'Axis')}
                  <select
                    aria-label={tr(`Eje capa ${index + 1}`, `Axis layer ${index + 1}`)}
                    onChange={(e) => patchLayer(
                      index,
                      (prev) => ({ ...prev, axis: e.currentTarget.value }),
                      tr(`Cambiar eje de capa ${index + 1}`, `Change axis of layer ${index + 1}`),
                    )}
                    value={layer.axis === 'right' ? 'right' : 'left'}
                  >
                    <option value="left">left</option>
                    <option value="right">right</option>
                  </select>
                </label>}
              </div>

              {polar ? (
                <div className="dv-property-grid">
                  {roleSelect('theta_role', tr('Rol angular', 'Angle role'), defaults.y)}
                  {roleSelect('color_role', tr('Rol de color', 'Color role'), defaults.x)}
                  {roleSelect('label_role', tr('Rol de etiqueta', 'Label role'))}
                  {roleSelect('tooltip_role', tr('Rol de tooltip', 'Tooltip role'))}
                </div>
              ) : constRule ? (
                <label>
                  {tr('Valor constante', 'Constant value')}
                  <input
                    aria-label={tr(`Valor constante capa ${index + 1}`, `Constant value layer ${index + 1}`)}
                    onChange={(e) => patchLayer(
                      index,
                      (prev) => ({ ...prev, value: Number(e.currentTarget.value) }),
                      tr(`Cambiar valor de capa ${index + 1}`, `Change value of layer ${index + 1}`),
                    )}
                    type="number"
                    value={typeof layer.value === 'number' && Number.isFinite(layer.value) ? layer.value : ''}
                  />
                </label>
              ) : constRect ? (
                <div className="dv-property-grid">
                  <label>
                    {tr('Y mín', 'Y min')}
                    <input
                      aria-label={tr(`Y mínimo capa ${index + 1}`, `Y minimum layer ${index + 1}`)}
                      onChange={(e) => patchLayer(
                        index,
                        (prev) => ({ ...prev, y_min: Number(e.currentTarget.value) }),
                        tr(`Cambiar y_min de capa ${index + 1}`, `Change y_min of layer ${index + 1}`),
                      )}
                      type="number"
                      value={typeof layer.y_min === 'number' && Number.isFinite(layer.y_min) ? layer.y_min : ''}
                    />
                  </label>
                  <label>
                    {tr('Y máx', 'Y max')}
                    <input
                      aria-label={tr(`Y máximo capa ${index + 1}`, `Y maximum layer ${index + 1}`)}
                      onChange={(e) => patchLayer(
                        index,
                        (prev) => ({ ...prev, y_max: Number(e.currentTarget.value) }),
                        tr(`Cambiar y_max de capa ${index + 1}`, `Change y_max of layer ${index + 1}`),
                      )}
                      type="number"
                      value={typeof layer.y_max === 'number' && Number.isFinite(layer.y_max) ? layer.y_max : ''}
                    />
                  </label>
                </div>
              ) : (
                <div className="dv-property-grid">
                  {mark !== 'rule' && roleSelect('x_role', tr('Rol X', 'X role'), defaults.x)}
                  {roleSelect('y_role', tr('Rol Y', 'Y role'), defaults.y)}
                </div>
              )}

              {showPosition && (
                <label>
                  {tr('Posición', 'Position')}
                  <select
                    aria-label={tr(`Posición capa ${index + 1}`, `Position layer ${index + 1}`)}
                    onChange={(e) => patchLayer(index, (prev) => {
                      const next = { ...prev };
                      if (e.currentTarget.value) {next.position = e.currentTarget.value;} else {delete next.position;}
                      return next;
                    }, tr(`Cambiar posición de capa ${index + 1}`, `Change position of layer ${index + 1}`))}
                    value={typeof layer.position === 'string' ? layer.position : ''}
                  >
                    <option value="">{tr('Predeterminada', 'Default')}</option>
                    {POSITIONS.map((p) => <option key={p} value={p}>{p}</option>)}
                  </select>
                </label>
              )}

              <div style={{ alignItems: 'center', display: 'flex', gap: 6, justifyContent: 'space-between', marginBottom: 4 }}>
                <label style={{ alignItems: 'center', display: 'flex', gap: 6, margin: 0 }}>
                  Color
                  <input
                    aria-label={tr(`Color capa ${index + 1}`, `Color layer ${index + 1}`)}
                    onChange={(e) => patchLayer(
                      index,
                      (prev) => ({ ...prev, color: e.currentTarget.value }),
                      tr(`Cambiar color de capa ${index + 1}`, `Change color of layer ${index + 1}`),
                    )}
                    type="color"
                    value={hasColor ? (layer.color as string) : '#4e79a7'}
                  />
                </label>
                {hasColor && (
                  <button
                    aria-label={tr(`Restablecer color capa ${index + 1}`, `Reset color layer ${index + 1}`)}
                    onClick={() => patchLayer(index, (prev) => {
                      const next = { ...prev };
                      delete next.color;
                      return next;
                    }, tr(`Restablecer color de capa ${index + 1}`, `Reset color of layer ${index + 1}`))}
                    type="button"
                  >
                    Auto
                  </button>
                )}
              </div>

              {showPoints && (
                <label className="dv-check-row">
                  <input
                    aria-label={tr(`Mostrar puntos capa ${index + 1}`, `Show points layer ${index + 1}`)}
                    checked={layer.show_points === true}
                    onChange={(e) => patchLayer(
                      index,
                      (prev) => ({ ...prev, show_points: e.currentTarget.checked }),
                      tr(`Cambiar puntos de capa ${index + 1}`, `Change points of layer ${index + 1}`),
                    )}
                    type="checkbox"
                  />
                  {tr('Mostrar puntos', 'Show points')}
                </label>
              )}
            </fieldset>
          );
        })}
      </div>

      <button
        className="dv-button-secondary"
        disabled={layers.length >= CUSTOM_MAX_LAYERS}
        onClick={addLayer}
        style={{ marginTop: 8, width: '100%' }}
        type="button"
      >
        {tr('Agregar capa', 'Add layer')}
      </button>
    </section>
  );
}
