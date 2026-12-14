import React from 'react';
import type { InspectorPanelProps } from './InspectorPanel';
import type { VisualLayoutSpec } from './types';
import { isAnalysisKind, rolesForKindChange } from './analysisRoles';

const CustomVisualEditor = React.lazy(() => import('./CustomVisualEditor'));

interface FieldWell {
  role: string;
  label: string;
  source: 'fields' | 'values';
  optional?: boolean;
}

const fW = (role: string, label: string, optional?: boolean): FieldWell => (
  optional ? { role, label, source: 'fields', optional: true } : { role, label, source: 'fields' }
);
const vW = (role: string, label: string, optional?: boolean): FieldWell => (
  optional ? { role, label, source: 'values', optional: true } : { role, label, source: 'values' }
);
const cartesianWells = (xLabel: string, yLabel: string): readonly FieldWell[] => [
  fW('category', xLabel),
  vW('value', yLabel),
  fW('series', 'Serie · leyenda', true),
];
const catValWells = (catLabel: string, valLabel = 'Valores'): readonly FieldWell[] => [
  fW('category', catLabel),
  vW('value', valLabel),
];
const temporalWells = (optSeries: boolean): readonly FieldWell[] => [
  fW('category', 'Eje X · periodo'),
  vW('value', 'Eje Y · valores'),
  fW('series', 'Serie', optSeries),
];
const stdCartesian = cartesianWells('Eje X · categoría', 'Eje Y · valores');
const barStack = cartesianWells('Eje Y · categoría', 'Eje X · valores');
const matrixWells: readonly FieldWell[] = [fW('row', 'Filas'), fW('column', 'Columnas'), vW('value', 'Valores')];
const singleVal: readonly FieldWell[] = [vW('value', 'Valores')];
const explainByWells: readonly FieldWell[] = [
  fW('category', 'Explicar por'),
  fW('category_2', 'Explicar por · 2', true),
  fW('category_3', 'Explicar por · 3', true),
];

const FIELD_WELLS: Record<string, readonly FieldWell[]> = {
  area: temporalWells(true),
  bar: stdCartesian,
  box_plot: [fW('category', 'Eje X · categoría', true), vW('value', 'Valores · distribución')],
  bullet: [fW('category', 'Filas · categoría', true), vW('value', 'Valores'), vW('comparison_metric', 'Objetivo')],
  card: singleVal,
  column: stdCartesian,
  combo: [fW('category', 'Eje X · categoría'), vW('value', 'Columnas · valores'), vW('comparison_metric', 'Línea · valores')],
  custom_visual: [
    fW('x_axis', 'Eje X · categoría', true),
    vW('y_axis', 'Eje Y · valores', true),
    vW('comparison_metric', 'Métrica secundaria', true),
    fW('series', 'Serie', true),
  ],
  decomposition_tree: [vW('value', 'Analizar · valores'), ...explainByWells],
  donut: catValWells('Categoría · anillos'),
  funnel: catValWells('Etapas'),
  gantt: [fW('category', 'Filas · tareas'), fW('x_axis', 'Inicio · fecha'), vW('value', 'Duración · valores')],
  gauge: [vW('value', 'Valores'), vW('target_metric', 'Objetivo', true)],
  heatmap: matrixWells,
  histogram: [vW('value', 'Valores · numérico')],
  key_influencers: [fW('value', 'Analizar · resultado'), ...explainByWells],
  kpi: singleVal,
  line: temporalWells(true),
  lollipop: stdCartesian,
  map: [fW('category', 'Ubicación'), vW('value', 'Tamaño · valores', true)],
  matrix: matrixWells,
  packed_bubbles: [fW('category', 'Detalle · etiquetas'), fW('series', 'Color · agrupación', true), vW('value', 'Tamaño · valores')],
  pareto: catValWells('Eje X · categoría', 'Eje Y · valores'),
  percent_stacked_bar: barStack,
  percent_stacked_column: stdCartesian,
  pie: catValWells('Categoría · sectores'),
  qna: [],
  ribbon: stdCartesian,
  scatter: [vW('x_axis', 'Eje X · valores'), vW('value', 'Eje Y · valores'), fW('category', 'Detalle por punto', true)],
  slicer: [fW('category', 'Campo a filtrar')],
  stacked_area: temporalWells(false),
  stacked_bar: barStack,
  stacked_column: stdCartesian,
  table: catValWells('Filas · categorías'),
  treemap: catValWells('Categorías'),
  waterfall: catValWells('Etapas · categoría', 'Aportes · valores'),
};

type VisualPropertiesProps = Pick<InspectorPanelProps, 'canvas' | 'model' | 'onUpdateVisual'> & {
  selected: VisualLayoutSpec;
  kinds: readonly (readonly [string, string])[];
};

export default function VisualProperties({ canvas, model, selected, onUpdateVisual, kinds }: VisualPropertiesProps) {
  const entities = model.entities.map((entity) => ({
    fields: entity.fields.map((field) => ({
      dataType: field.data_type,
      label: field.name,
      ref: `field:${field.name}`,
    })),
    name: entity.name,
  }));
  const fields = entities.flatMap((entity) => entity.fields);
  const numericFields = fields.filter((f) => f.dataType === 'integer' || f.dataType === 'decimal');
  const categoricalRefs = fields
    .filter((f) => f.dataType === 'string' || f.dataType === 'date' || f.dataType === 'datetime' || f.dataType === 'boolean')
    .map((f) => f.ref);
  const metrics = model.metrics.map((m) => ({ label: m.name, ref: `measure:${m.name}` }));
  const numericRefs = [...metrics, ...numericFields].map((option) => option.ref);
  const changeKind = (kind: string) => {
    patchSelected({
      ...(kind !== 'custom_visual' && selected.custom_spec ? { custom_spec: undefined } : {}),
      data_roles: rolesForKindChange(selected.kind, kind, selected.data_roles, categoricalRefs, numericRefs),
      kind,
    }, 'Cambiar tipo de gráfico');
  };

  const patchSelected = (updates: Partial<VisualLayoutSpec>, message: string) => {
    onUpdateVisual({ ...selected, ...updates }, message);
  };
  const patchGeometry = (name: keyof VisualLayoutSpec['geometry'], value: number) => {
    if (!Number.isFinite(value)) {return;}
    const limits = {
      height: Math.max(52, canvas.height - selected.geometry.y),
      width: Math.max(80, canvas.width - selected.geometry.x),
      x: Math.max(0, canvas.width - selected.geometry.width),
      y: Math.max(0, canvas.height - selected.geometry.height),
    };
    const minimum = name === 'width' ? 80 : name === 'height' ? 52 : 0;
    const bounded = Math.min(Math.max(minimum, value), limits[name]);
    patchSelected({ geometry: { ...selected.geometry, [name]: bounded } }, `Ajustar ${name}`);
  };
  const patchRole = (name: string, value: string) => {
    const roles = { ...selected.data_roles };
    if (value) {roles[name] = value;} else {delete roles[name];}
    patchSelected({ data_roles: roles }, `Asignar ${name}`);
  };
  const patchFormat = (updates: Partial<VisualLayoutSpec['format_settings']>, message: string) => {
    patchSelected({ format_settings: { ...selected.format_settings, ...updates } }, message);
  };
  const wellValue = (well: FieldWell) => (
    selected.data_roles[well.role] ?? (well.source === 'values' ? metrics[0]?.ref ?? '' : '')
  );
  const renderWellOptions = (well: FieldWell) => {
    const unassigned = well.optional ? <option value="">— Sin asignar —</option> : null;
    const taken = new Set(isAnalysisKind(selected.kind)
      ? Object.entries(selected.data_roles).filter(([role]) => role !== well.role).map(([, ref]) => ref)
      : []);
    if (well.source === 'fields') {
      return (
        <>
          {unassigned}
          {entities.map((entity) => (
            <optgroup key={entity.name} label={entity.name}>
              {entity.fields.map((opt) => <option disabled={taken.has(opt.ref)} key={opt.ref} value={opt.ref}>{opt.label}</option>)}
            </optgroup>
          ))}
        </>
      );
    }
    return (
      <>
        <optgroup label="Métricas">
          {metrics.map((opt) => <option disabled={taken.has(opt.ref)} key={opt.ref} value={opt.ref}>{opt.label}</option>)}
        </optgroup>
        <optgroup label="Campos numéricos">
          {numericFields.map((opt) => <option disabled={taken.has(opt.ref)} key={opt.ref} value={opt.ref}>{opt.label}</option>)}
        </optgroup>
      </>
    );
  };
  return (
    <>
      <section className="dv-property-section">
        <h2>Contenido</h2>
        <label>
          Título
          <input
            defaultValue={selected.title}
            key={`${selected.id}-title-${selected.title}`}
            onBlur={(e) => patchSelected({ title: e.currentTarget.value.trim() || selected.title }, 'Cambiar título')}
          />
        </label>
        <label>
          Tipo de gráfico
          <select value={selected.kind} onChange={(e) => changeKind(e.target.value)}>
            {selected.kind === 'custom_visual' && <option value="custom_visual">Visual personalizado</option>}
            {kinds.map(([value, label]) => <option key={value} value={value}>{label}</option>)}
          </select>
        </label>
      </section>

      {(selected.kind === 'custom_visual' || selected.custom_spec) && (
        <React.Suspense fallback={<p role="status">Cargando editor de capas…</p>}>
          <CustomVisualEditor model={model} onUpdateVisual={onUpdateVisual} selected={selected} />
        </React.Suspense>
      )}

      <section className="dv-property-section">
        <h2>Campos del visual</h2>
        {(FIELD_WELLS[selected.kind] ?? FIELD_WELLS.bar).map((well) => (
          <label key={`${well.role}-${well.label}`}>
            {well.label}
            <select value={wellValue(well)} onChange={(e) => patchRole(well.role, e.target.value)}>
              {renderWellOptions(well)}
            </select>
          </label>
        ))}
      </section>

      <section className="dv-property-section">
        <h2>Posición y tamaño</h2>
        <div className="dv-property-grid">
          {(['x', 'y', 'width', 'height'] as const).map((name) => (
            <label key={name}>
              {name === 'width' ? 'Ancho' : name === 'height' ? 'Alto' : name.toUpperCase()}
              <input
                key={`${selected.id}-${name}-${selected.geometry[name]}`}
                defaultValue={selected.geometry[name]}
                min="0"
                onBlur={(e) => patchGeometry(name, Number(e.currentTarget.value))}
                type="number"
              />
            </label>
          ))}
        </div>
      </section>

      <section className="dv-property-section">
        <h2>Apariencia</h2>
        <div className="dv-color-fields">
          <label>Color principal<input aria-label="Color principal" type="color" value={selected.format_settings.accent_color} onChange={(e) => patchFormat({ accent_color: e.target.value }, 'Cambiar color principal')} /></label>
          <label>Fondo<input aria-label="Color de fondo" type="color" value={selected.format_settings.background_color} onChange={(e) => patchFormat({ background_color: e.target.value }, 'Cambiar fondo')} /></label>
        </div>
        <label className="dv-check-row">
          <input checked={selected.format_settings.show_title} onChange={(e) => patchFormat({ show_title: e.target.checked }, 'Mostrar u ocultar título')} type="checkbox" />
          Mostrar título
        </label>
        <label className="dv-check-row">
          <input
            checked={selected.format_settings.show_data_labels ?? true}
            onChange={(e) => patchFormat({ show_data_labels: e.target.checked }, 'Mostrar u ocultar etiquetas de datos')}
            type="checkbox"
          />
          Mostrar etiquetas de datos
        </label>
        <label className="dv-check-row">
          <input
            checked={selected.format_settings.show_category_labels ?? true}
            onChange={(e) => patchFormat({ show_category_labels: e.target.checked }, 'Mostrar u ocultar etiquetas de categorías o leyenda')}
            type="checkbox"
          />
          Mostrar etiquetas de categorías / leyenda
        </label>
      </section>
    </>
  );
}
