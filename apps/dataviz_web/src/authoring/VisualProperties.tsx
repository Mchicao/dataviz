import React from 'react';
import type { InspectorPanelProps } from './InspectorPanel';
import { modelLabel } from './modelLabel';
import { chosenAccent } from './presentationBridge';
import type { VisualLayoutSpec } from './types';
import { assignWells } from './wellRoles';
import { isAnalysisKind, rolesForKindChange } from './analysisRoles';
import { FIGURE_FORMS } from '../runtime/types';
import type { FigureSpec } from '../runtime/types';
import { tr } from '../uiText';
import { VisualDataFormat } from './VisualDataFormat';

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
const REPEATS_VALUE = /^(?:color|label|size|tooltip)(?:_\d+)?$/;

function fieldWells(): Record<string, readonly FieldWell[]> {
  const cartesianWells = (xLabel: string, yLabel: string): readonly FieldWell[] => [
    fW('category', xLabel),
    vW('value', yLabel),
    fW('series', tr('Serie · leyenda', 'Series · legend'), true),
  ];
  const catValWells = (catLabel: string, valLabel = tr('Valores', 'Values')): readonly FieldWell[] => [
    fW('category', catLabel),
    vW('value', valLabel),
  ];
  const temporalWells = (optSeries: boolean): readonly FieldWell[] => [
    fW('category', tr('Eje X · periodo', 'X axis · period')),
    vW('value', tr('Eje Y · valores', 'Y axis · values')),
    fW('series', tr('Serie', 'Series'), optSeries),
  ];
  const stdCartesian = cartesianWells(tr('Eje X · categoría', 'X axis · category'), tr('Eje Y · valores', 'Y axis · values'));
  const labelWell = vW('label', tr('Etiqueta', 'Label'), true);
  const barStack = [...cartesianWells(tr('Eje Y · categoría', 'Y axis · category'), tr('Eje X · valores', 'X axis · values')), labelWell];
  const matrixWells: readonly FieldWell[] = [fW('row', tr('Filas', 'Rows')), fW('column', tr('Columnas', 'Columns')), vW('value', tr('Valores', 'Values'))];
  const singleVal: readonly FieldWell[] = [vW('value', tr('Valores', 'Values'))];
  const explainByWells: readonly FieldWell[] = [
    fW('category', tr('Explicar por', 'Explain by')),
    fW('category_2', tr('Explicar por · 2', 'Explain by · 2'), true),
    fW('category_3', tr('Explicar por · 3', 'Explain by · 3'), true),
  ];

  return {
    area: temporalWells(true),
    bar: barStack,
    box_plot: [fW('category', tr('Eje X · categoría', 'X axis · category'), true), vW('value', tr('Valores · distribución', 'Values · distribution'))],
    bullet: [fW('category', tr('Filas · categoría', 'Rows · category'), true), vW('value', tr('Valores', 'Values')), vW('comparison_metric', tr('Objetivo', 'Target'))],
    card: singleVal,
    column: stdCartesian,
    combo: [fW('category', tr('Eje X · categoría', 'X axis · category')), vW('value', tr('Columnas · valores', 'Columns · values')), vW('comparison_metric', tr('Línea · valores', 'Line · values'))],
    custom_visual: [
      fW('x_axis', tr('Eje X · categoría', 'X axis · category'), true),
      vW('y_axis', tr('Eje Y · valores', 'Y axis · values'), true),
      vW('comparison_metric', tr('Métrica secundaria', 'Secondary metric'), true),
      fW('series', tr('Serie', 'Series'), true),
    ],
    decomposition_tree: [vW('value', tr('Analizar · valores', 'Analyze · values')), ...explainByWells],
    donut: catValWells(tr('Categoría · anillos', 'Category · rings')),
    funnel: catValWells(tr('Etapas', 'Stages')),
    circle_view: [
      fW('category', tr('Eje X · categoría', 'X axis · category')), vW('value', tr('Eje Y · valores', 'Y axis · values')),
      fW('series', 'Color', true), vW('size', tr('Tamaño · valores', 'Size · values'), true), fW('detail', tr('Detalle por círculo', 'Detail per circle'), true),
    ],
    density: [
      vW('x_axis', tr('Eje X · valores', 'X axis · values')), vW('y_axis', tr('Eje Y · valores', 'Y axis · values')),
      vW('size', tr('Peso', 'Weight'), true), fW('series', 'Color', true),
    ],
    multi_row_card: [
      vW('value', tr('Valor', 'Value')), vW('value_2', tr('Valor · 2', 'Value · 2'), true), vW('value_3', tr('Valor · 3', 'Value · 3'), true),
      vW('value_4', tr('Valor · 4', 'Value · 4'), true), fW('category', tr('Una tarjeta por', 'One card per'), true),
    ],
    percent_stacked_area: temporalWells(false),
    polygon: [
      vW('x_axis', tr('Eje X · valores', 'X axis · values')), vW('y_axis', tr('Eje Y · valores', 'Y axis · values')),
      fW('series', tr('Polígono', 'Polygon')), fW('path', tr('Orden de los puntos', 'Point order'), true), vW('color', 'Color', true),
    ],
    radar: [
      fW('category', tr('Ejes · categoría', 'Axes · category')), vW('value', tr('Valores', 'Values')),
      vW('value_2', tr('Valores · 2', 'Values · 2'), true), fW('series', tr('Serie', 'Series'), true),
    ],
    sankey: [fW('row', tr('Origen', 'Source')), fW('column', tr('Destino', 'Destination')), vW('value', tr('Valores', 'Values'))],
    shape: [],
    sunburst: [
      fW('row', tr('Nivel 1', 'Level 1')), fW('row_2', tr('Nivel 2', 'Level 2'), true), fW('row_3', tr('Nivel 3', 'Level 3'), true), vW('value', tr('Valores', 'Values')),
    ],
    word_cloud: [fW('category', tr('Palabras', 'Words')), vW('value', tr('Tamaño · valores', 'Size · values')), fW('series', 'Color', true)],
    gantt: [fW('category', tr('Filas · tareas', 'Rows · tasks')), fW('x_axis', tr('Inicio · fecha', 'Start · date')), vW('value', tr('Duración · valores', 'Duration · values'))],
    gauge: [vW('value', tr('Valores', 'Values')), vW('target_metric', tr('Objetivo', 'Target'), true), vW('min', tr('Mínimo', 'Minimum'), true), vW('max', tr('Máximo', 'Maximum'), true)],
    heatmap: [...matrixWells, labelWell],
    histogram: [vW('value', tr('Valores · numérico', 'Values · numeric'))],
    key_influencers: [fW('value', tr('Analizar · resultado', 'Analyze · outcome')), ...explainByWells],
    kpi: singleVal,
    line: temporalWells(true),
    lollipop: stdCartesian,
    map: [fW('category', tr('Ubicación', 'Location')), vW('value', tr('Tamaño · valores', 'Size · values'), true)],
    matrix: matrixWells,
    packed_bubbles: [fW('category', tr('Detalle · etiquetas', 'Detail · labels')), fW('series', tr('Color · agrupación', 'Color · grouping'), true), vW('value', tr('Tamaño · valores', 'Size · values'))],
    pareto: catValWells(tr('Eje X · categoría', 'X axis · category'), tr('Eje Y · valores', 'Y axis · values')),
    percent_stacked_bar: barStack,
    percent_stacked_column: stdCartesian,
    pie: catValWells(tr('Categoría · sectores', 'Category · slices')),
    qna: [],
    ribbon: stdCartesian,
    scatter: [vW('x_axis', tr('Eje X · valores', 'X axis · values')), vW('value', tr('Eje Y · valores', 'Y axis · values')), fW('category', tr('Detalle por punto', 'Detail per point'), true)],
    slicer: [fW('category', tr('Campo a filtrar', 'Field to filter'))],
    stacked_area: temporalWells(false),
    stacked_bar: barStack,
    stacked_column: stdCartesian,
    table: catValWells(tr('Filas · categorías', 'Rows · categories')),
    treemap: catValWells(tr('Categorías', 'Categories')),
    waterfall: catValWells(tr('Etapas · categoría', 'Stages · category'), tr('Aportes · valores', 'Contributions · values')),
  };
}

const figureNames = (): Record<FigureSpec['form'], string> => ({
  arrow: tr('Flecha', 'Arrow'),
  chevron: tr('Cheurón', 'Chevron'),
  ellipse: tr('Elipse', 'Ellipse'),
  heart: tr('Corazón', 'Heart'),
  hexagon: tr('Hexágono', 'Hexagon'),
  line: tr('Línea', 'Line'),
  pentagon: tr('Pentágono', 'Pentagon'),
  rectangle: tr('Rectángulo', 'Rectangle'),
  rounded_rectangle: tr('Rectángulo redondeado', 'Rounded rectangle'),
  speech_bubble: tr('Globo de texto', 'Speech bubble'),
  star: tr('Estrella', 'Star'),
  triangle: tr('Triángulo', 'Triangle'),
});

function FigureProperties({ figure, onChange }: { figure: FigureSpec; onChange: (figure: FigureSpec) => void }) {
  const patch = (updates: Partial<FigureSpec>) => onChange(Object.fromEntries(
    Object.entries({ ...figure, ...updates }).filter(([, value]) => value !== undefined && value !== null && value !== ''),
  ) as unknown as FigureSpec);
  const number = (key: 'fill_opacity' | 'rotation' | 'stroke_width', label: string, scale: number, fallback: number, min: number, max: number) => {
    const shown = Math.round((figure[key] ?? fallback) * scale);
    return (
      <label>
        {label}
        <input defaultValue={shown} key={shown} max={max} min={min} type="number" onBlur={(e) => {
          const value = Number(e.currentTarget.value);
          if (Number.isFinite(value) && value !== shown) {patch({ [key]: Math.min(max, Math.max(min, value)) / scale });}
        }} />
      </label>
    );
  };
  return (
    <section className="dv-property-section">
      <h2>{tr('Forma', 'Shape')}</h2>
      <label>
        {tr('Figura', 'Figure')}
        <select onChange={(e) => {
          const form = FIGURE_FORMS.find((name) => name === e.target.value);
          if (form) {patch({ form });}
        }} value={figure.form}>
          {FIGURE_FORMS.map((form) => <option key={form} value={form}>{figureNames()[form]}</option>)}
        </select>
      </label>
      <label>
        {tr('Texto', 'Text')}
        <input defaultValue={figure.text ?? ''} key={figure.text ?? ''} maxLength={4096} onBlur={(e) => {
          if (e.currentTarget.value !== (figure.text ?? '')) {patch({ text: e.currentTarget.value });}
        }} />
      </label>
      <div className="dv-color-fields">
        {figure.form !== 'line' && <label>{tr('Relleno', 'Fill')}<input onChange={(e) => patch({ fill: e.target.value })} type="color" value={figure.fill ?? '#d7e0ea'} /></label>}
        <label>{tr('Borde', 'Border')}<input onChange={(e) => patch({ stroke: e.target.value })} type="color" value={figure.stroke ?? '#56687a'} /></label>
      </div>
      <div className="dv-property-grid">
        {number('stroke_width', tr('Grosor del borde', 'Border width'), 1, figure.stroke ? 1 : 0, 0, 100)}
        {number('rotation', tr('Rotación (°)', 'Rotation (°)'), 1, 0, -360, 360)}
        {figure.form !== 'line' && number('fill_opacity', tr('Opacidad (%)', 'Opacity (%)'), 100, 1, 0, 100)}
      </div>
    </section>
  );
}

type VisualPropertiesProps = Pick<InspectorPanelProps, 'canvas' | 'isPowerBi' | 'model' | 'onUpdateVisual' | 'planned'> & {
  selected: VisualLayoutSpec;
  kinds: readonly (readonly [string, string])[];
};

export default function VisualProperties({ canvas, isPowerBi, model, planned, selected, onUpdateVisual, kinds }: VisualPropertiesProps) {
  const wells = fieldWells();
  const occurrences = new Map<string, number>();
  for (const entity of model.entities) {
    for (const field of entity.fields) {
      for (const token of [field.name, `${entity.name}.${field.name}`]) {
        occurrences.set(token, (occurrences.get(token) ?? 0) + 1);
      }
    }
  }
  const entities = model.entities.map((entity) => ({
    fields: entity.fields.flatMap((field) => {
      const qualified = `${entity.name}.${field.name}`;
      const token = occurrences.get(field.name) === 1 ? field.name : qualified;
      if (occurrences.get(token) !== 1) {return [];}
      const label = modelLabel(field);
      return [{ dataType: field.data_type, label, ref: `field:${token}`, shown: label === field.name ? token : label, token }];
    }),
    label: modelLabel(entity),
    name: entity.name,
  }));
  const fields = entities.flatMap((entity) => entity.fields);
  const numericFields = fields.filter((f) => f.dataType === 'integer' || f.dataType === 'decimal');
  const categoricalRefs = fields
    .filter((f) => f.dataType === 'string' || f.dataType === 'date' || f.dataType === 'datetime' || f.dataType === 'boolean')
    .map((f) => f.ref);
  const metrics = model.metrics.map((m) => ({ label: modelLabel(m), ref: `measure:${m.name}` }));
  const numericRefs = [...metrics, ...numericFields].map((option) => option.ref);
  const changeKind = (kind: string) => {
    patchSelected({
      ...(kind !== 'custom_visual' && selected.custom_spec ? { custom_spec: undefined } : {}),
      data_roles: rolesForKindChange(selected.kind, kind, selected.data_roles, categoricalRefs, numericRefs),
      figure: kind === 'shape' ? selected.figure ?? { fill: '#1677b8', form: 'rectangle' } : undefined,
      kind,
      map_style: kind === 'map' ? selected.map_style : undefined,
    }, tr('Cambiar tipo de gráfico', 'Change chart type'));
  };

  const patchSelected = (updates: Partial<VisualLayoutSpec>, message: string) => {
    onUpdateVisual({ ...selected, ...updates }, message);
  };
  const patchGeometry = (name: keyof VisualLayoutSpec['geometry'], value: number) => {
    if (!Number.isFinite(value) || value === selected.geometry[name]) {return;}
    const limits = {
      height: Math.max(52, canvas.height - selected.geometry.y),
      width: Math.max(80, canvas.width - selected.geometry.x),
      x: Math.max(0, canvas.width - selected.geometry.width),
      y: Math.max(0, canvas.height - selected.geometry.height),
    };
    const minimum = name === 'width' ? 80 : name === 'height' ? 52 : 0;
    const bounded = Math.min(Math.max(minimum, value), limits[name]);
    if (bounded === selected.geometry[name]) {return;}
    patchSelected({ geometry: { ...selected.geometry, [name]: bounded } }, tr(`Ajustar ${name}`, `Adjust ${name}`));
  };
  const patchFormat = (updates: Partial<VisualLayoutSpec['format_settings']>, message: string) => {
    patchSelected({ format_settings: { ...selected.format_settings, ...updates } }, message);
  };
  const nameOf = (ref: string) => ref.slice(ref.indexOf(':') + 1);
  const metricOf = (ref: string) => (fields.some((field) => field.ref === ref) ? undefined
    : metrics.find((metric) => metric.ref === `measure:${nameOf(ref)}`));
  const queried = planned?.query as { select?: { alias?: string; expression?: { kind?: string } }[] } | null | undefined;
  const isMeasure = (ref: string) => {
    const item = queried?.select?.find(({ alias }) => alias === nameOf(ref));
    return ref.startsWith('measure:') || metricOf(ref) !== undefined
      || (item ? item.expression?.kind !== 'field_ref' : numericFields.some((field) => field.ref === ref));
  };
  const shownWells = wells[selected.kind] ?? wells.bar;
  const assignments = assignWells(shownWells, selected.data_roles, isMeasure);
  const assignedTo = (well: FieldWell) => assignments.get(well.role)!;
  const shownRef = (ref: string) => metricOf(ref)?.ref ?? ref;
  const wellValue = (well: FieldWell) => shownRef(assignedTo(well).ref);
  const patchWell = (well: FieldWell, value: string) => {
    const { ref, role: name } = assignedTo(well);
    const roles = { ...selected.data_roles };
    if (value) {roles[name] = value;} else {delete roles[name];}
    const isMain = well.role === 'value' && well.source === 'values';
    if (isMain && ref && value) {
      const plannedRoles = planned?.data_roles ?? {};
      const drawnAs = (role: string) => {
        const drawn = nameOf(plannedRoles[role] ?? (role === 'category' ? plannedRoles.x_axis : undefined) ?? ref);
        return drawn.startsWith(`${nameOf(ref)}__`) ? drawn : nameOf(ref);
      };
      for (const [role, other] of Object.entries(selected.data_roles)) {
        if (REPEATS_VALUE.test(role) && shownRef(other) === shownRef(ref) && drawnAs(role) === drawnAs(name)) {roles[role] = value;}
      }
    }
    const { sort } = selected;
    const follows = sort && value && sort.by === nameOf(ref) && (isMain || !Object.values(roles).some((other) => nameOf(other) === sort.by));
    patchSelected({ data_roles: roles, ...(follows ? { sort: { ...sort, by: nameOf(value) } } : {}) }, tr(`Asignar ${name}`, `Assign ${name}`));
  };
  const renderWellOptions = (well: FieldWell) => {
    const assigned = wellValue(well);
    const unassigned = well.optional || !assigned ? <option disabled={!well.optional} value="">{tr('— Sin asignar —', '— Unassigned —')}</option> : null;
    const available = well.source === 'fields' ? fields : [...metrics, ...numericFields];
    const retained = assigned && !/^field:__inline_\d+$/.test(assigned) && !available.some((option) => option.ref === assigned)
      ? <option disabled value={assigned}>{metricOf(assigned)?.label ?? fields.find((field) => field.ref === assigned)?.label ?? nameOf(assigned)}</option>
      : null;
    const taken = new Set(isAnalysisKind(selected.kind)
      ? Object.entries(selected.data_roles).filter(([role]) => role !== assignedTo(well).role).map(([, ref]) => ref)
      : []);
    if (well.source === 'fields') {
      return (
        <>
          {unassigned}
          {retained}
          {entities.map((entity) => (
            <optgroup key={entity.name} label={entity.label}>
              {entity.fields.map((opt) => <option disabled={taken.has(opt.ref)} key={opt.ref} value={opt.ref}>{opt.label}</option>)}
            </optgroup>
          ))}
        </>
      );
    }
    return (
      <>
        {unassigned}
        {retained}
        <optgroup label={tr('Métricas', 'Metrics')}>
          {metrics.map((opt) => <option disabled={taken.has(opt.ref)} key={opt.ref} value={opt.ref}>{opt.label}</option>)}
        </optgroup>
        <optgroup label={tr('Campos numéricos', 'Numeric fields')}>
          {numericFields.map((opt) => <option disabled={taken.has(opt.ref)} key={opt.ref} value={opt.ref}>{opt.shown}</option>)}
        </optgroup>
      </>
    );
  };
  return (
    <>
      <section className="dv-property-section">
        <h2>{tr('Contenido', 'Content')}</h2>
        {selected.queryBlock && <p role="alert">{selected.queryBlock}. {tr(
          'Si falta un campo, agrega su reemplazo. Para una restricción sin traducir, crea un visual nuevo y reconstruye el filtro antes de eliminar el original.',
          'For a missing field, add its replacement. For an untranslated restriction, create a new visual and rebuild the filter before deleting the original.',
        )}</p>}
        <label>
          {tr('Título', 'Title')}
          <input
            defaultValue={selected.title}
            key={`${selected.id}-title-${selected.title}`}
            onBlur={(e) => {
              if (e.currentTarget.value === selected.title) {return;}
              const title = e.currentTarget.value.trim() || selected.title;
              e.currentTarget.value = title;
              if (title !== selected.title) {patchSelected({ title }, tr('Cambiar título', 'Change title'));}
            }}
          />
        </label>
        <label>
          {tr('Tipo de gráfico', 'Chart type')}
          <select value={selected.kind} onChange={(e) => changeKind(e.target.value)}>
            {selected.kind === 'custom_visual' && <option value="custom_visual">{tr('Visual personalizado', 'Custom visual')}</option>}
            {kinds.map(([value, label]) => <option key={value} value={value}>{label}</option>)}
          </select>
        </label>
      </section>

      {(selected.kind === 'custom_visual' || selected.custom_spec) && (
        <React.Suspense fallback={<p role="status">{tr('Cargando editor de capas…', 'Loading layer editor…')}</p>}>
          <CustomVisualEditor model={model} onUpdateVisual={onUpdateVisual} selected={selected} />
        </React.Suspense>
      )}

      {selected.kind === 'shape' && <FigureProperties figure={selected.figure ?? { form: 'rectangle' }} key={selected.id} onChange={(figure) => patchSelected({ figure }, tr('Cambiar forma', 'Change shape'))} />}

      {selected.kind !== 'shape' && !Object.values(selected.data_roles).some((ref) => /^field:__inline_\d+$/.test(ref)) && <section className="dv-property-section">
        <h2>{tr('Campos del visual', 'Visual fields')}</h2>
        {shownWells.map((well) => (
          <label key={`${well.role}-${well.label}`}>
            {well.label}
            <select value={wellValue(well)} onChange={(e) => patchWell(well, e.target.value)}>
              {renderWellOptions(well)}
            </select>
          </label>
        ))}
        {selected.kind === 'map' && (
          <label className="dv-check-row">
            <input checked={selected.map_style === 'density'} onChange={(e) => patchSelected({ map_style: e.target.checked ? 'density' : undefined }, tr('Cambiar estilo del mapa', 'Change map style'))} type="checkbox" />
            {tr('Mostrar como densidad', 'Show as density')}
          </label>
        )}
      </section>}

      <VisualDataFormat
        formatOf={(name) => model.metrics.find((metric) => metric.name === name)?.format_string}
        isMetric={(name) => model.metrics.some((metric) => metric.name === name)}
        isPowerBi={isPowerBi}
        labelOf={(name) => metrics.find((metric) => metric.ref === `measure:${name}`)?.label ?? fields.find((field) => field.token === name)?.label ?? name}
        onChange={patchSelected}
        planned={planned}
        selected={selected}
      />

      <section className="dv-property-section">
        <h2>{tr('Posición y tamaño', 'Position and size')}</h2>
        <div className="dv-property-grid">
          {(['x', 'y', 'width', 'height'] as const).map((name) => (
            <label key={name}>
              {name === 'width' ? tr('Ancho', 'Width') : name === 'height' ? tr('Alto', 'Height') : name.toUpperCase()}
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
        <h2>{tr('Apariencia', 'Appearance')}</h2>
        <div className="dv-color-fields">
          <label>{tr('Color principal', 'Main color')}<input aria-label={tr('Color principal', 'Main color')} type="color" value={chosenAccent(selected) ?? '#1677b8'} onChange={(e) => patchFormat({ accent_color: e.target.value }, tr('Cambiar color principal', 'Change main color'))} /></label>
          <label>{tr('Fondo', 'Background')}<input aria-label={tr('Color de fondo', 'Background color')} type="color" value={/^#[\da-f]{6}/i.test(selected.format_settings.background_color) ? selected.format_settings.background_color.slice(0, 7) : '#ffffff'} onChange={(e) => patchFormat({ background_color: e.target.value }, tr('Cambiar fondo', 'Change background'))} /></label>
        </div>
        <label className="dv-check-row">
          <input checked={selected.format_settings.show_title} onChange={(e) => patchFormat({ show_title: e.target.checked }, tr('Mostrar u ocultar título', 'Show or hide title'))} type="checkbox" />
          {tr('Mostrar título', 'Show title')}
        </label>
        <label className="dv-check-row">
          <input
            checked={selected.format_settings.show_data_labels ?? true}
            onChange={(e) => patchFormat({ show_data_labels: e.target.checked }, tr('Mostrar u ocultar etiquetas de datos', 'Show or hide data labels'))}
            type="checkbox"
          />
          {tr('Mostrar etiquetas de datos', 'Show data labels')}
        </label>
        <label className="dv-check-row">
          <input
            checked={selected.format_settings.show_category_labels ?? true}
            onChange={(e) => patchFormat({ show_category_labels: e.target.checked }, tr('Mostrar u ocultar etiquetas de categorías o leyenda', 'Show or hide category or legend labels'))}
            type="checkbox"
          />
          {tr('Mostrar etiquetas de categorías / leyenda', 'Show category / legend labels')}
        </label>
      </section>
    </>
  );
}
