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

type CustomVisualEditorProps = Pick<InspectorPanelProps, 'model' | 'onUpdateVisual'> & {
  selected: VisualLayoutSpec;
};

type LayerDraft = Record<string, unknown>;
type AxisFormat = NonNullable<CustomAxis['format']>;
type PaletteKind = NonNullable<CustomVisualSpec['palette']>;

const ALL_MARKS: readonly CustomLayerMark[] = ['bar', 'line', 'area', 'point', 'text', 'rect', 'rule'];
const PALETTES: readonly PaletteKind[] = ['categorical', 'sequential', 'diverging'];
const AXIS_FORMATS: readonly AxisFormat[] = ['number', 'currency', 'percent', 'compact'];
const POSITIONS = ['group', 'stack', 'overlay'] as const;
const MEASURE_ROLES = new Set<CanonicalLayerRole>(['y_axis', 'value', 'comparison_metric', 'target_metric', 'size']);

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
  const bound = new Set(boundCanonicalRoles(dataRoles));
  const needed = uniqueRolesForSpec(spec).filter((role) => !bound.has(role));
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
    const ref = MEASURE_ROLES.has(role) ? numericRef ?? catRef : catRef;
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
      layers: existing.layers.map((layer) => ({ axis: 'left', ...layer })),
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
  const base: LayerDraft = { axis: layer.axis === 'right' ? 'right' : 'left', mark: nextMark };
  if (typeof layer.color === 'string') {base.color = layer.color;}
  if (nextMark === 'rule') {
    return { ...base, value: typeof layer.value === 'number' && Number.isFinite(layer.value) ? layer.value : 0 };
  }
  if (nextMark === 'rect') {
    const yMin = typeof layer.y_min === 'number' && Number.isFinite(layer.y_min) ? layer.y_min : 0;
    const yMax = typeof layer.y_max === 'number' && Number.isFinite(layer.y_max) ? Math.max(yMin, layer.y_max) : yMin + 100;
    return { ...base, y_min: yMin, y_max: yMax };
  }
  const xRole = typeof layer.x_role === 'string' ? layer.x_role : defaults.x;
  const yRole = typeof layer.y_role === 'string' ? layer.y_role : defaults.y;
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

  let parsed: CustomVisualSpec | null = null;
  let liveError = error;
  try {
    parsed = parseCustomVisualSpec(cleanSpecCandidate(draft));
  } catch (error_: unknown) {
    liveError = error_ instanceof Error ? error_.message : 'Especificación inválida';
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
        error: error_ instanceof Error ? error_.message : 'Especificación inválida',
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

  const addLayer = () => {
    if (layers.length >= CUSTOM_MAX_LAYERS) {return;}
    commitDraft((prev) => {
      const prevLayers = Array.isArray(prev.layers) ? (prev.layers as LayerDraft[]) : [];
      const added: LayerDraft = { axis: 'left', mark: 'line', x_role: defaults.x, y_role: defaults.y };
      return { ...prev, layers: [...prevLayers, added] };
    }, 'Agregar capa de visual personalizado');
  };

  const removeLayer = (index: number) => {
    if (layers.length <= 1) {return;}
    commitDraft((prev) => {
      const prevLayers = Array.isArray(prev.layers) ? (prev.layers as LayerDraft[]) : [];
      return { ...prev, layers: prevLayers.filter((_, i) => i !== index) };
    }, 'Eliminar capa de visual personalizado');
  };

  const moveLayer = (index: number, delta: -1 | 1) => {
    const target = index + delta;
    if (target < 0 || target >= layers.length) {return;}
    commitDraft((prev) => {
      const prevLayers = [...(Array.isArray(prev.layers) ? (prev.layers as LayerDraft[]) : [])];
      const [moved] = prevLayers.splice(index, 1);
      prevLayers.splice(target, 0, moved);
      return { ...prev, layers: prevLayers };
    }, 'Reordenar capas de visual personalizado');
  };

  const patchAxisFormat = (side: Side, format: string) => {
    commitDraft((prev) => {
      const prevAxes = (prev.axes && typeof prev.axes === 'object' ? prev.axes : {}) as Record<string, CustomAxis | undefined>;
      const prevSide = prevAxes[side] ?? {};
      const nextSide: CustomAxis = { ...prevSide };
      if (format) {nextSide.format = format as AxisFormat;} else {delete nextSide.format;}
      return { ...prev, axes: { ...prevAxes, [side]: nextSide } };
    }, `Cambiar formato de eje ${side === 'left' ? 'izquierdo' : 'derecho'}`);
  };

  const axesDraft = (draft.axes && typeof draft.axes === 'object' ? draft.axes : {}) as Partial<Record<Side, CustomAxis>>;
  const selectionRole = (draft.selection && typeof draft.selection === 'object'
    ? (draft.selection as { role?: string }).role
    : '') ?? '';

  return (
    <section className="dv-property-section" aria-label="Editor de capas personalizado">
      <div className="dv-section-heading">
        <h2>Capas personalizadas (v2)</h2>
        <span>{`${layers.length}/${CUSTOM_MAX_LAYERS}`}</span>
      </div>

      <div className="dv-property-grid">
        <label>
          Máx. puntos
          <input
            aria-label="Máximo de puntos"
            max={CUSTOM_MAX_DATA_POINTS}
            min={1}
            onChange={(e) => commitDraft(
              (prev) => ({ ...prev, max_data_points: Number(e.currentTarget.value) }),
              'Cambiar máximo de puntos',
            )}
            type="number"
            value={typeof draft.max_data_points === 'number' && Number.isFinite(draft.max_data_points) ? draft.max_data_points : ''}
          />
        </label>
        <label>
          Paleta
          <select
            aria-label="Paleta de colores"
            onChange={(e) => commitDraft((prev) => {
              const next = { ...prev };
              if (e.currentTarget.value) {next.palette = e.currentTarget.value;} else {delete next.palette;}
              return next;
            }, 'Cambiar paleta')}
            value={typeof draft.palette === 'string' ? draft.palette : ''}
          >
            <option value="">Predeterminada</option>
            {PALETTES.map((p) => <option key={p} value={p}>{p}</option>)}
          </select>
        </label>
      </div>

      <div className="dv-property-grid">
        <label>
          Eje izquierdo
          <select
            aria-label="Formato eje izquierdo"
            onChange={(e) => patchAxisFormat('left', e.currentTarget.value)}
            value={axesDraft.left?.format ?? ''}
          >
            <option value="">Auto</option>
            {AXIS_FORMATS.map((f) => <option key={f} value={f}>{f}</option>)}
          </select>
        </label>
        <label>
          Eje derecho
          <select
            aria-label="Formato eje derecho"
            onChange={(e) => patchAxisFormat('right', e.currentTarget.value)}
            value={axesDraft.right?.format ?? ''}
          >
            <option value="">Auto</option>
            {AXIS_FORMATS.map((f) => <option key={f} value={f}>{f}</option>)}
          </select>
        </label>
      </div>

      <label>
        Rol de selección
        <select
          aria-label="Rol de selección"
          onChange={(e) => commitDraft((prev) => {
            const next = { ...prev };
            if (e.currentTarget.value) {next.selection = { role: e.currentTarget.value };} else {delete next.selection;}
            return next;
          }, 'Cambiar rol de selección')}
          value={selectionRole}
        >
          <option value="">Sin selección</option>
          {selectableRoles.map((role) => <option key={role} value={role}>{role}</option>)}
        </select>
      </label>

      {liveError && <p className="dv-proposal-error" role="alert">{liveError}</p>}

      {cost && (
        <div
          aria-label="Estimación de costo"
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
          {`Render: ${cost.render_units} / ${CUSTOM_RENDER_BUDGET_UNITS} · Celdas: ${cost.query_cells} / ${CUSTOM_QUERY_CELL_BUDGET}`}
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
          return (
            <fieldset
              key={index}
              style={{ border: '1px solid #d4dde5', borderRadius: 6, margin: 0, padding: '8px' }}
            >
              <div style={{ alignItems: 'center', display: 'flex', gap: 4, justifyContent: 'space-between', marginBottom: 6 }}>
                <strong style={{ fontSize: 11 }}>{`Capa ${index + 1}`}</strong>
                <div style={{ display: 'flex', gap: 3 }}>
                  <button
                    aria-label={`Subir capa ${index + 1}`}
                    disabled={index === 0}
                    onClick={() => moveLayer(index, -1)}
                    type="button"
                  >
                    ↑
                  </button>
                  <button
                    aria-label={`Bajar capa ${index + 1}`}
                    disabled={index === layers.length - 1}
                    onClick={() => moveLayer(index, 1)}
                    type="button"
                  >
                    ↓
                  </button>
                  <button
                    aria-label={`Eliminar capa ${index + 1}`}
                    disabled={layers.length <= 1}
                    onClick={() => removeLayer(index)}
                    type="button"
                  >
                    ×
                  </button>
                </div>
              </div>

              <div className="dv-property-grid">
                <label>
                  Marca
                  <select
                    aria-label={`Marca capa ${index + 1}`}
                    onChange={(e) => patchLayer(
                      index,
                      (prev) => convertLayerMark(prev, e.currentTarget.value as CustomLayerMark, defaults),
                      `Cambiar marca de capa ${index + 1}`,
                    )}
                    value={mark}
                  >
                    {ALL_MARKS.map((m) => <option key={m} value={m}>{m}</option>)}
                  </select>
                </label>
                <label>
                  Eje
                  <select
                    aria-label={`Eje capa ${index + 1}`}
                    onChange={(e) => patchLayer(
                      index,
                      (prev) => ({ ...prev, axis: e.currentTarget.value }),
                      `Cambiar eje de capa ${index + 1}`,
                    )}
                    value={layer.axis === 'right' ? 'right' : 'left'}
                  >
                    <option value="left">left</option>
                    <option value="right">right</option>
                  </select>
                </label>
              </div>

              {constRule ? (
                <label>
                  Valor constante
                  <input
                    aria-label={`Valor constante capa ${index + 1}`}
                    onChange={(e) => patchLayer(
                      index,
                      (prev) => ({ ...prev, value: Number(e.currentTarget.value) }),
                      `Cambiar valor de capa ${index + 1}`,
                    )}
                    type="number"
                    value={typeof layer.value === 'number' && Number.isFinite(layer.value) ? layer.value : ''}
                  />
                </label>
              ) : constRect ? (
                <div className="dv-property-grid">
                  <label>
                    Y mín
                    <input
                      aria-label={`Y mínimo capa ${index + 1}`}
                      onChange={(e) => patchLayer(
                        index,
                        (prev) => ({ ...prev, y_min: Number(e.currentTarget.value) }),
                        `Cambiar y_min de capa ${index + 1}`,
                      )}
                      type="number"
                      value={typeof layer.y_min === 'number' && Number.isFinite(layer.y_min) ? layer.y_min : ''}
                    />
                  </label>
                  <label>
                    Y máx
                    <input
                      aria-label={`Y máximo capa ${index + 1}`}
                      onChange={(e) => patchLayer(
                        index,
                        (prev) => ({ ...prev, y_max: Number(e.currentTarget.value) }),
                        `Cambiar y_max de capa ${index + 1}`,
                      )}
                      type="number"
                      value={typeof layer.y_max === 'number' && Number.isFinite(layer.y_max) ? layer.y_max : ''}
                    />
                  </label>
                </div>
              ) : (
                <div className="dv-property-grid">
                  {mark !== 'rule' && (
                    <label>
                      Rol X
                      <select
                        aria-label={`Rol X capa ${index + 1}`}
                        onChange={(e) => patchLayer(
                          index,
                          (prev) => ({ ...prev, x_role: e.currentTarget.value }),
                          `Cambiar rol X de capa ${index + 1}`,
                        )}
                        value={typeof layer.x_role === 'string' ? layer.x_role : defaults.x}
                      >
                        {CANONICAL_LAYER_ROLES.map((r) => <option key={r} value={r}>{r}</option>)}
                      </select>
                    </label>
                  )}
                  <label>
                    Rol Y
                    <select
                      aria-label={`Rol Y capa ${index + 1}`}
                      onChange={(e) => patchLayer(
                        index,
                        (prev) => ({ ...prev, y_role: e.currentTarget.value }),
                        `Cambiar rol Y de capa ${index + 1}`,
                      )}
                      value={typeof layer.y_role === 'string' ? layer.y_role : defaults.y}
                    >
                      {CANONICAL_LAYER_ROLES.map((r) => <option key={r} value={r}>{r}</option>)}
                    </select>
                  </label>
                </div>
              )}

              {showPosition && (
                <label>
                  Posición
                  <select
                    aria-label={`Posición capa ${index + 1}`}
                    onChange={(e) => patchLayer(index, (prev) => {
                      const next = { ...prev };
                      if (e.currentTarget.value) {next.position = e.currentTarget.value;} else {delete next.position;}
                      return next;
                    }, `Cambiar posición de capa ${index + 1}`)}
                    value={typeof layer.position === 'string' ? layer.position : ''}
                  >
                    <option value="">Predeterminada</option>
                    {POSITIONS.map((p) => <option key={p} value={p}>{p}</option>)}
                  </select>
                </label>
              )}

              <div style={{ alignItems: 'center', display: 'flex', gap: 6, justifyContent: 'space-between', marginBottom: 4 }}>
                <label style={{ alignItems: 'center', display: 'flex', gap: 6, margin: 0 }}>
                  Color
                  <input
                    aria-label={`Color capa ${index + 1}`}
                    onChange={(e) => patchLayer(
                      index,
                      (prev) => ({ ...prev, color: e.currentTarget.value }),
                      `Cambiar color de capa ${index + 1}`,
                    )}
                    type="color"
                    value={hasColor ? (layer.color as string) : '#4e79a7'}
                  />
                </label>
                {hasColor && (
                  <button
                    aria-label={`Restablecer color capa ${index + 1}`}
                    onClick={() => patchLayer(index, (prev) => {
                      const next = { ...prev };
                      delete next.color;
                      return next;
                    }, `Restablecer color de capa ${index + 1}`)}
                    type="button"
                  >
                    Auto
                  </button>
                )}
              </div>

              {showPoints && (
                <label className="dv-check-row">
                  <input
                    aria-label={`Mostrar puntos capa ${index + 1}`}
                    checked={layer.show_points === true}
                    onChange={(e) => patchLayer(
                      index,
                      (prev) => ({ ...prev, show_points: e.currentTarget.checked }),
                      `Cambiar puntos de capa ${index + 1}`,
                    )}
                    type="checkbox"
                  />
                  Mostrar puntos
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
        Agregar capa
      </button>
    </section>
  );
}
