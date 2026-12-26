import React, { useEffect, useRef, useState } from 'react';
import type { Filter, Metric, Operation, PresentationSnapshot, SemanticModel, VisualLayoutSpec } from './types';
import { modelLabel } from './modelLabel';
import type { ModelInspectorPaneProps, ModelPaneDraftState } from './modeling/ModelInspectorPane';
import { tr } from '../uiText';

const VisualProperties = React.lazy(() => import('./VisualProperties'));

export interface InspectorPanelProps {
  canvas: PresentationSnapshot['canvas'];
  hidden?: boolean;
  narrow?: boolean;
  model: SemanticModel;
  selected: VisualLayoutSpec | null;
  onAddVisual: (kind: string) => void;
  onUpdateVisual: (visual: VisualLayoutSpec, message: string) => void;
  onAddMetric: (metric: Metric) => void;
  onRemoveMetric: (name: string) => void;
  onAddFilter: (filter: Filter) => void;
  onRemoveFilter: (name: string) => void;
  onApplyModelOperations?: (ops: Operation[], message: string) => void;
  onCollapse?: () => void;
  loadModelPane?: () => Promise<{ default?: React.ComponentType<ModelInspectorPaneProps>; ModelInspectorPane?: React.ComponentType<ModelInspectorPaneProps> }>;
}

let cachedModelPane: React.ComponentType<ModelInspectorPaneProps> | null = null;
const defaultLoadModelPane = () => import('./modeling/ModelInspectorPane');

const visualKinds = () => [
  ['card', 'KPI'], ['bar', tr('Barras', 'Bars')], ['stacked_bar', tr('Barras apiladas', 'Stacked bars')],
  ['percent_stacked_bar', tr('Barras 100%', '100% bars')], ['column', tr('Columnas', 'Columns')],
  ['stacked_column', tr('Columnas apiladas', 'Stacked columns')], ['percent_stacked_column', tr('Columnas 100%', '100% columns')],
  ['line', tr('Línea', 'Line')], ['area', tr('Área', 'Area')], ['stacked_area', tr('Área apilada', 'Stacked area')],
  ['percent_stacked_area', tr('Área 100%', '100% area')], ['multi_row_card', tr('Tarjeta de varias filas', 'Multi-row card')],
  ['combo', tr('Combinado', 'Combo')], ['ribbon', tr('Cintas', 'Ribbon')], ['pie', tr('Torta', 'Pie')], ['donut', tr('Dona', 'Donut')],
  ['scatter', tr('Dispersión', 'Scatter')], ['lollipop', tr('Paleta', 'Lollipop')], ['table', tr('Tabla', 'Table')], ['matrix', tr('Matriz', 'Matrix')],
  ['treemap', 'Treemap'], ['heatmap', tr('Mapa de calor', 'Heatmap')], ['histogram', tr('Histograma', 'Histogram')],
  ['box_plot', tr('Caja y bigotes', 'Box plot')], ['bullet', 'Bullet'], ['pareto', 'Pareto'],
  ['waterfall', tr('Cascada', 'Waterfall')], ['funnel', tr('Embudo', 'Funnel')], ['gauge', tr('Indicador', 'Gauge')],
  ['packed_bubbles', tr('Burbujas', 'Bubbles')], ['gantt', 'Gantt'],
  ['circle_view', tr('Círculos', 'Circles')], ['density', tr('Densidad', 'Density')], ['radar', 'Radar'], ['sankey', 'Sankey'],
  ['sunburst', tr('Proyección solar', 'Sunburst')], ['word_cloud', tr('Nube de palabras', 'Word cloud')], ['polygon', tr('Polígonos', 'Polygons')],
  ['shape', tr('Forma', 'Shape')],
  ['map', tr('Mapa', 'Map')], ['slicer', tr('Segmentador', 'Slicer')],
  ['decomposition_tree', tr('Árbol de descomposición', 'Decomposition tree')], ['key_influencers', tr('Influenciadores clave', 'Key influencers')],
  ['qna', tr('Preguntas y respuestas', 'Questions and answers')],
] as const;

const R = (x: number, y: number, width: number, height: number, fillOpacity?: number, extra?: React.SVGProps<SVGRectElement>) => (
  <rect fillOpacity={fillOpacity} height={height} width={width} x={x} y={y} {...extra} />
);
const L = (x1: number, y1: number, x2: number, y2: number, strokeWidth?: number) => (
  <line strokeWidth={strokeWidth} x1={x1} x2={x2} y1={y1} y2={y2} />
);
const C = (cx: number, cy: number, r: number, extra?: React.SVGProps<SVGCircleElement>) => (
  <circle cx={cx} cy={cy} r={r} {...extra} />
);

const VISUAL_ICONS: Record<string, React.ReactNode> = {
  area: <polygon points="2,14 7,6 11,10 15,3 15,14" />,
  bar: <>{R(3, 3, 10, 4)}{R(3, 9, 7, 4)}{R(3, 15, 12, 4)}</>,
  box_plot: <>{L(5, 1, 5, 15)}{R(2, 5, 6, 6, undefined, { fill: 'none', strokeWidth: 1.4 })}{L(11, 3, 11, 13)}{R(8.5, 5, 5, 5, undefined, { fill: 'none', strokeWidth: 1.4 })}</>,
  bullet: <>{R(2, 7, 12, 3)}{L(11, 4, 11, 13, 1.6)}</>,
  card: R(2, 2, 12, 12, undefined, { rx: 1.5 }),
  column: <>{R(2, 8, 4, 8)}{R(8, 4, 4, 12)}{R(12, 10, 4, 6)}</>,
  decomposition_tree: <>{R(1, 6, 4, 4)}{L(5, 8, 9, 3, 1.2)}{L(5, 8, 9, 13, 1.2)}{R(9, 1, 6, 4)}{R(9, 11, 6, 4, 0.55)}</>,
  combo: <>{R(3, 7, 4, 9)}{R(10, 11, 4, 5)}<polyline fill="none" points="2,10 6,5 10,8 15,2" strokeWidth="1.6" /></>,
  donut: C(8, 8, 6, { fill: 'none', strokeWidth: 4 }),
  funnel: <><polygon points="1,2 15,2 10,7 6,7" /><polygon points="6,9 10,9 9,14 7,14" /></>,
  gantt: <>{R(2, 3, 8, 2.6)}{R(6, 7, 6, 2.6, 0.6)}{R(4, 11, 9, 2.6)}{L(2, 1, 2, 15, 1.2)}</>,
  gauge: <><path d="M2 12 A6 6 0 0 1 14 12" fill="none" strokeWidth="2" />{L(8, 12, 11, 8, 1.6)}</>,
  heatmap: <>{R(1.5, 1.5, 3.5, 3.5)}{R(6, 1.5, 3.5, 3.5, 0.6)}{R(10.5, 1.5, 3.5, 3.5, 0.3)}{R(1.5, 6, 3.5, 3.5, 0.3)}{R(6, 6, 3.5, 3.5, 0.6)}{R(10.5, 6, 3.5, 3.5)}{R(1.5, 10.5, 3.5, 3.5, 0.6)}{R(6, 10.5, 3.5, 3.5, 0.3)}{R(10.5, 10.5, 3.5, 3.5)}</>,
  histogram: <>{R(1, 11, 3, 5)}{R(4.5, 8, 3, 8)}{R(8, 4, 3, 12)}{R(11.5, 7, 3, 9)}</>,
  key_influencers: <>{C(3.5, 8, 2.5)}{L(6, 8, 14, 3, 1.4)}{L(6, 8, 14, 8, 1.4)}{L(6, 8, 14, 13, 1.4)}</>,
  line: <polyline fill="none" points="2,15 7,8 11,11 15,4" strokeWidth="2" />,
  lollipop: <>{L(5, 15, 5, 6, 1.6)}{C(5, 4.5, 1.8)}{L(11, 15, 11, 9, 1.6)}{C(11, 7.5, 1.8)}</>,
  map: <><path d="M8 1 C5.2 1 3 3.2 3 6 C3 10 8 15 8 15 C8 15 13 10 13 6 C13 3.2 10.8 1 8 1 Z" />{C(8, 6, 2, { fill: '#ffffff' })}</>,
  matrix: <>{R(1.5, 1.5, 13, 13, undefined, { fill: 'none', rx: 1, strokeWidth: 1.4 })}{L(1.5, 5.5, 14.5, 5.5, 1.4)}{L(6, 5.5, 6, 14.5, 1.4)}{L(10.5, 5.5, 10.5, 14.5, 1.4)}</>,
  packed_bubbles: <>{C(5, 6, 3.6)}{C(12, 4.5, 2.4)}{C(11, 10.5, 2)}{C(5.5, 12.5, 1.5)}</>,
  pareto: <>{R(2, 11, 2.5, 4)}{R(5, 8, 2.5, 7)}{R(8, 5, 2.5, 10)}{R(11, 2, 2.5, 13)}<polyline fill="none" points="2,14 6,10 10,6 14,3" strokeOpacity="0.55" strokeWidth="1.3" /></>,
  percent_stacked_bar: <>{R(1, 2.5, 14, 3.4)}{R(1, 6.4, 14, 3.4, 0.55)}{R(1, 10.3, 14, 3.4)}</>,
  percent_stacked_column: <>{R(2, 1.5, 3.4, 13)}{R(6.5, 1.5, 3.4, 13, 0.55)}{R(11, 1.5, 3.4, 13)}</>,
  pie: <path d="M8.5 8.5 L8.5 1.5 A7 7 0 1 1 2 11.5 Z" />,
  qna: <path d="M2 2.5 H14 V10.5 H7 L4 13.5 V10.5 H2 Z" fill="none" strokeWidth="1.4" />,
  ribbon: <><polygon points="1,3 5,3 9,5 13,5 13,8 9,8 5,6 1,6" /><polygon fillOpacity="0.5" points="1,7 5,7 9,9 13,9 13,13 9,13 5,11 1,11" /></>,
  scatter: <>{C(4, 12, 1.8)}{C(9, 6, 1.8)}{C(13, 10, 1.8)}</>,
  slicer: <>{R(1, 3.5, 14, 9, undefined, { fill: 'none', rx: 1.5, strokeWidth: 1.4 })}<path d="M10 7 L12 9.5 L14 7" fill="none" strokeWidth="1.4" />{R(3, 14, 8, 1.6)}</>,
  stacked_area: <><polygon points="1,14 1,8 6,4 11,7 15,2 15,14" /><polygon fillOpacity="0.5" points="1,14 1,11 6,9 11,10 15,7 15,14" /></>,
  stacked_bar: <>{R(2, 2.5, 12, 3.4)}{R(2, 6.4, 8, 3.4, 0.55)}{R(2, 10.3, 13, 3.4)}</>,
  stacked_column: <>{R(2, 2.5, 3.6, 6)}{R(2, 9, 3.6, 6, 0.55)}{R(7, 4.5, 3.6, 4)}{R(7, 9, 3.6, 7, 0.55)}{R(12, 2.5, 3.6, 8)}{R(12, 11, 3.6, 3, 0.55)}</>,
  table: <>{R(2, 2, 12, 12, undefined, { fill: 'none', rx: 1, strokeWidth: 1.5 })}{L(2, 6, 14, 6)}{L(8, 6, 8, 14)}</>,
  treemap: <>{R(1.5, 1.5, 7, 6)}{R(9, 1.5, 6, 6, 0.55)}{R(1.5, 8.5, 4, 6, 0.55)}{R(6.5, 8.5, 9, 6)}</>,
  circle_view: <>{C(4, 4, 1.7)}{C(4, 9, 1.7, { fillOpacity: 0.55 })}{C(4, 13, 1.7)}{C(11, 3, 1.7)}{C(11, 7, 1.7, { fillOpacity: 0.55 })}{C(11, 12, 1.7)}</>,
  density: <>{C(8, 8, 6.5, { fillOpacity: 0.25, stroke: 'none' })}{C(7, 8, 4, { fillOpacity: 0.45, stroke: 'none' })}{C(6.5, 8, 2, { stroke: 'none' })}</>,
  multi_row_card: <>{R(1.5, 1.5, 13, 5.5, undefined, { fill: 'none', rx: 1, strokeWidth: 1.4 })}{R(1.5, 9, 13, 5.5, undefined, { fill: 'none', rx: 1, strokeWidth: 1.4 })}{L(4, 4.2, 9, 4.2, 1.4)}{L(4, 11.7, 9, 11.7, 1.4)}</>,
  percent_stacked_area: <><polygon points="1,1.5 15,1.5 15,7 10,9 6,6 1,8" /><polygon fillOpacity="0.5" points="1,14 1,8 6,6 10,9 15,7 15,14" /></>,
  polygon: <polygon fillOpacity="0.6" points="2,5 8,1.5 14,6 11,14 4,12" />,
  radar: <><polygon fill="none" points="8,1.5 14.5,6.5 12,14 4,14 1.5,6.5" strokeWidth="1.2" /><polygon points="8,4 12,7 10,11.5 5.5,12 4,7.5" stroke="none" /></>,
  sankey: <><path d="M1 3 C8 3 8 2 15 2 V6 C8 6 8 8 1 8 Z" stroke="none" /><path d="M1 9 C8 9 8 9 15 9 V14 C8 14 8 12 1 12 Z" fillOpacity="0.5" stroke="none" /></>,
  shape: <>{R(1.5, 1.5, 8, 8)}{C(10.5, 10.5, 4, { fillOpacity: 0.5 })}</>,
  sunburst: <>{C(8, 8, 2.6, { fill: 'none', strokeWidth: 2 })}<path d="M8 1.5 A6.5 6.5 0 0 1 14.5 8" fill="none" strokeWidth="2.4" /><path d="M13 12 A6.5 6.5 0 0 1 2 10.5" fill="none" strokeOpacity="0.55" strokeWidth="2.4" /></>,
  word_cloud: <>{R(2, 6.5, 12, 3.4)}{R(4, 2.5, 6, 2, 0.6)}{R(7, 11.8, 7, 2, 0.6)}{R(1.5, 11.8, 4, 1.6, 0.4)}</>,
  waterfall: <>{R(1, 2, 3.2, 3)}{R(4.8, 6, 3.2, 3, 0.55)}{R(8.6, 10, 3.2, 3)}{R(12.4, 5, 3.2, 3, 0.55)}</>,
};

const VisualIcon: React.FC<{ kind: string }> = ({ kind }) => (
  <svg aria-hidden="true" fill="currentColor" height="16" stroke="currentColor" viewBox="0 0 16 16" width="16">
    {VISUAL_ICONS[kind] ?? VISUAL_ICONS.table}
  </svg>
);

export const InspectorPanel: React.FC<InspectorPanelProps> = ({
  canvas,
  hidden,
  narrow,
  model,
  selected,
  onAddVisual,
  onUpdateVisual,
  onAddMetric,
  onRemoveMetric,
  onAddFilter,
  onRemoveFilter,
  onApplyModelOperations,
  onCollapse,
  loadModelPane,
}) => {
  const [tab, setTab] = useState<'visual' | 'model'>('visual');
  const [filterName, setFilterName] = useState('');
  const [filterField, setFilterField] = useState('sales.Region');
  const [filterValue, setFilterValue] = useState('Norte');
  const modelDraftRef = useRef<ModelPaneDraftState>({});
  const [ModelPaneComponent, setModelPaneComponent] = useState<React.ComponentType<ModelInspectorPaneProps> | null>(
    () => (loadModelPane ? null : cachedModelPane),
  );
  const [modelPaneError, setModelPaneError] = useState('');
  const [modelPaneRetry, setModelPaneRetry] = useState(0);

  useEffect(() => {
    if (tab !== 'model' || ModelPaneComponent) {return;}
    let cancelled = false;
    setModelPaneError('');
    const loader = loadModelPane ?? defaultLoadModelPane;
    loader()
      .then((mod) => {
        if (cancelled) {return;}
        const resolved = mod.default ?? mod.ModelInspectorPane ?? null;
        if (!resolved) {
          setModelPaneError(tr('No se pudo cargar el editor de modelo.', 'The model editor could not be loaded.'));
          return;
        }
        if (!loadModelPane) {cachedModelPane = resolved;}
        setModelPaneComponent(() => resolved);
      })
      .catch((error: unknown) => {
        if (cancelled) {return;}
        setModelPaneError(error instanceof Error ? error.message : tr('No se pudo cargar el editor de modelo.', 'The model editor could not be loaded.'));
      });
    return () => {
      cancelled = true;
    };
  }, [tab, ModelPaneComponent, loadModelPane, modelPaneRetry]);

  const fields = tab === 'model' ? model.entities.flatMap((entity) => entity.fields.map((field) => ({
    entity: entity.name,
    key: `${entity.name}.${field.name}`,
    label: modelLabel(field),
    name: field.name,
  }))) : [];
  const selectedFilterField = fields.find((f) => f.key === filterField) ?? fields[0];

  const selectTabFromKeyboard = (
    event: React.KeyboardEvent<HTMLButtonElement>,
    current: 'visual' | 'model',
  ) => {
    if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) {return;}
    event.preventDefault();
    const next = event.key === 'Home' ? 'visual' : event.key === 'End' ? 'model' : current === 'visual' ? 'model' : 'visual';
    setTab(next);
    document.getElementById(`dv-inspector-tab-${next}`)?.focus();
  };

  const picker = tab === 'visual' && (
    <div aria-label={tr('Agregar visual', 'Add visual')} className="dv-visual-picker" role="group">
      {visualKinds().map(([kind, label]) => (
        <button key={kind} onClick={() => onAddVisual(kind)} title={tr(`Agregar ${label}`, `Add ${label}`)} type="button">
          <VisualIcon kind={kind} />
          <span>{label}</span>
        </button>
      ))}
    </div>
  );

  return (
    <aside className="dv-inspector" aria-label={tr('Propiedades y modelo', 'Properties and model')} hidden={hidden}>
      <div
        className="dv-inspector-head dv-clickable-pane-header"
        hidden={narrow}
        aria-label={tr('Minimizar visualizaciones', 'Minimize visualizations')}
        aria-expanded="true"
        data-pane-toggle="visual"
        onClick={onCollapse}
        onKeyDown={(event) => {
          if (event.key === 'Enter' || event.key === ' ') {
            event.preventDefault();
            onCollapse?.();
          }
        }}
        role="button"
        tabIndex={0}
        title={tr('Minimizar panel de visualizaciones', 'Minimize visualizations panel')}
      >
        <span className="dv-pane-title"><span aria-hidden="true" className="dv-pane-icon">▤</span><strong>{tr('Visualizaciones', 'Visualizations')}</strong></span>
        {onCollapse && (
          <span aria-hidden="true" className="dv-pane-collapse">»</span>
        )}
      </div>
      <div className="dv-inspector-tabs" role="tablist" aria-label="Inspector">
        <button aria-controls="dv-inspector-panel-visual" aria-selected={tab === 'visual'} id="dv-inspector-tab-visual" onClick={() => setTab('visual')} onKeyDown={(e) => selectTabFromKeyboard(e, 'visual')} role="tab" tabIndex={tab === 'visual' ? 0 : -1} type="button">Visual</button>
        <button aria-controls="dv-inspector-panel-model" aria-selected={tab === 'model'} id="dv-inspector-tab-model" onClick={() => setTab('model')} onKeyDown={(e) => selectTabFromKeyboard(e, 'model')} role="tab" tabIndex={tab === 'model' ? 0 : -1} type="button">{tr('Modelo', 'Model')}</button>
      </div>

      {tab === 'visual' && (
        <div aria-labelledby="dv-inspector-tab-visual" className="dv-inspector-body" id="dv-inspector-panel-visual" key={narrow ? selected?.id : undefined} role="tabpanel">
          <section className="dv-property-section">
            {narrow && selected ? <details><summary>{tr('Agregar visual', 'Add visual')}</summary>{picker}</details> : <>
              <div className="dv-section-heading"><h2>{narrow ? tr('Agregar visual', 'Add visual') : tr('Visualizaciones', 'Visualizations')}</h2></div>
              {picker}
            </>}
          </section>
          {selected ? (
            <React.Suspense fallback={<p role="status">{tr('Cargando propiedades…', 'Loading properties…')}</p>}>
              <VisualProperties canvas={canvas} kinds={visualKinds()} model={model} onUpdateVisual={onUpdateVisual} selected={selected} />
            </React.Suspense>
          ) : !narrow && (
            <div className="dv-inspector-empty">
              <strong>{tr('Selecciona un visual', 'Select a visual')}</strong>
              <p>{tr('Haz clic en el lienzo para editar tipo, datos, posición, tamaño y color.', 'Click on the canvas to edit type, data, position, size and color.')}</p>
            </div>
          )}
        </div>
      )}

      {tab === 'model' && (
        <div aria-labelledby="dv-inspector-tab-model" className="dv-inspector-body" id="dv-inspector-panel-model" role="tabpanel">
          {ModelPaneComponent ? (
            <ModelPaneComponent
              draftRef={modelDraftRef}
              model={model}
              onAddMetric={onAddMetric}
              onApplyOperations={onApplyModelOperations}
              onRemoveMetric={onRemoveMetric}
            />
          ) : modelPaneError ? (
            <section className="dv-property-section" role="alert">
              <p className="dv-proposal-error">{modelPaneError}</p>
              <button onClick={() => setModelPaneRetry((n) => n + 1)} type="button">{tr('Reintentar', 'Retry')}</button>
            </section>
          ) : (
            <section className="dv-property-section" role="status" aria-busy="true">
              <p>{tr('Cargando editor de modelo…', 'Loading model editor…')}</p>
            </section>
          )}

          <section className="dv-property-section">
            <div className="dv-section-heading"><h2>{tr('Filtros', 'Filters')}</h2><span>{model.filters.length}</span></div>
            <div className="dv-compact-form">
              <label>{tr('Nombre', 'Name')}<input value={filterName} onChange={(e) => setFilterName(e.target.value)} placeholder="SoloNorte" /></label>
              <label>{tr('Campo', 'Field')}<select value={selectedFilterField?.key ?? ''} onChange={(e) => setFilterField(e.target.value)}>{fields.map((f) => <option key={f.key} value={f.key}>{f.label}</option>)}</select></label>
              <label>{tr('Valor', 'Value')}<input value={filterValue} onChange={(e) => setFilterValue(e.target.value)} /></label>
              <button disabled={!filterName.trim() || !selectedFilterField} onClick={() => {
                if (!selectedFilterField) {return;}
                onAddFilter({ name: filterName.trim(), operator: 'eq', target: { entity: selectedFilterField.entity, kind: 'field_ref', name: selectedFilterField.name }, values: [filterValue] });
                setFilterName('');
              }} type="button">{tr('Crear filtro', 'Create filter')}</button>
            </div>
            <ul className="dv-model-list">
              {model.filters.length === 0 && <li className="dv-list-empty">{tr('No hay filtros persistentes.', 'No saved filters.')}</li>}
              {model.filters.map((f) => <li key={f.name}><span><strong>{f.name}</strong><small>{f.operator} · {String(f.values?.[0] ?? '')}</small></span><button aria-label={tr(`Eliminar filtro ${f.name}`, `Delete filter ${f.name}`)} onClick={() => onRemoveFilter(f.name)} type="button">{tr('Eliminar', 'Delete')}</button></li>)}
            </ul>
          </section>
        </div>
      )}
    </aside>
  );
};
