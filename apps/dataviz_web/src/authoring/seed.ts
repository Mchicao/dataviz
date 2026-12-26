import { initDocument } from './versioning';
import type { Document, SemanticModel, VisualLayoutSpec } from './types';
import { tr } from '../uiText';

export function createSeedModel(): SemanticModel {
  return {
    description: 'Modelo inicial DataVIZ con datos sintéticos para autoría local.',
    entities: [
      {
        name: 'sales',
        description: 'Ventas sintéticas autorizadas para diseñar el dashboard.',
        fields: [
          { name: 'OrderDate', data_type: 'date' },
          { name: 'Region', data_type: 'string' },
          { name: 'Category', data_type: 'string' },
          { name: 'Segment', data_type: 'string' },
          { name: 'Sales', data_type: 'decimal' },
          { name: 'Profit', data_type: 'decimal' },
          { name: 'OrderId', data_type: 'string' },
        ],
      },
    ],
    filters: [],
    metrics: [
      metric('Sales', 'Sales', '#,##0'),
      metric('Profit', 'Profit', '#,##0'),
      metric('Orders', 'OrderId', '#,##0', 'count'),
    ],
    name: 'nuevo_dashboard',
    parameters: [],
    relationships: [],
    rls_intents: [],
    schema_version: '2.0.0',
  };
}

export function createAuthoringDocument(docId = 'dashboard-sin-titulo'): Document {
  return initDocument(createSeedModel(), {
    doc_id: docId,
    message: 'Proyecto DataVIZ creado',
    visuals: [],
  });
}

export function createVisual(
  kind: string,
  index: number,
  overrides: Partial<VisualLayoutSpec> = {},
): VisualLayoutSpec {
  const id = overrides.id ?? `visual-${index + 1}`;
  const compact = kind === 'card' || kind === 'kpi' || kind === 'gauge' || kind === 'shape';
  const value = 'measure:Sales';
  const roles: Record<string, string> = kind === 'shape' ? {} : compact
    ? { value }
    : kind === 'table'
      ? { category: 'field:Region', value }
      : { category: 'field:Region', value };
  return {
    data_roles: overrides.data_roles ?? roles,
    format_settings: overrides.format_settings ?? {
      accent_color: '#1677b8',
      background_color: '#ffffff',
      text_color: '#172536',
      show_title: true,
      show_data_labels: true,
      show_category_labels: true,
    },
    geometry: overrides.geometry ?? {
      x: 24 + (index % 2) * 388,
      y: 24 + Math.floor(index / 2) * 260,
      width: compact ? 364 : 752,
      height: compact ? 168 : 240,
    },
    id,
    kind,
    name: overrides.name ?? `Visual ${index + 1}`,
    title: overrides.title ?? visualTitle(kind),
    ...(overrides.custom_spec ? { custom_spec: overrides.custom_spec } : {}),
    ...(kind === 'shape' ? { figure: { fill: '#1677b8', form: 'rectangle' as const } } : {}),
  };
}

function metric(name: string, field: string, format: string, aggregation = 'sum') {
  return {
    data_type: 'decimal' as const,
    expression: {
      children: [{ kind: 'field_ref' as const, entity: 'sales', name: field }],
      kind: 'agg' as const,
      name: aggregation,
    },
    format_string: format,
    name,
  };
}

function visualTitle(kind: string): string {
  const labels: Record<string, string> = {
    area: tr('Tendencia acumulada', 'Cumulative trend'),
    bar: tr('Ventas por región', 'Sales by region'),
    box_plot: tr('Distribución por categoría', 'Distribution by category'),
    bullet: tr('Avance contra objetivo', 'Progress against target'),
    card: tr('Ventas totales', 'Total sales'),
    column: tr('Ventas por categoría', 'Sales by category'),
    combo: tr('Ventas y utilidad', 'Sales and profit'),
    decomposition_tree: tr('Desglose de ventas', 'Sales breakdown'),
    donut: tr('Distribución de ventas', 'Sales distribution'),
    funnel: tr('Embudo de etapas', 'Stage funnel'),
    gantt: tr('Cronograma por etapa', 'Schedule by stage'),
    gauge: tr('Cumplimiento del objetivo', 'Target attainment'),
    heatmap: tr('Mapa de calor por región y categoría', 'Heatmap by region and category'),
    histogram: tr('Distribución de valores', 'Value distribution'),
    key_influencers: tr('Factores que influyen', 'Key influencers'),
    kpi: tr('Indicador principal', 'Main indicator'),
    line: tr('Evolución de ventas', 'Sales trend'),
    lollipop: tr('Ranking por categoría', 'Ranking by category'),
    map: tr('Distribución geográfica', 'Geographic distribution'),
    matrix: tr('Matriz de resumen', 'Summary matrix'),
    packed_bubbles: tr('Proporción por burbujas', 'Proportion by bubbles'),
    pareto: tr('Pareto de ventas', 'Sales Pareto'),
    percent_stacked_bar: tr('Participación apilada por segmento', 'Stacked share by segment'),
    percent_stacked_column: tr('Participación apilada por segmento', 'Stacked share by segment'),
    ribbon: tr('Evolución de ranking por segmento', 'Ranking trend by segment'),
    pie: tr('Participación por región', 'Share by region'),
    qna: tr('Preguntas sobre los datos', 'Questions about the data'),
    scatter: tr('Ventas y utilidad', 'Sales and profit'),
    slicer: tr('Filtro de campo', 'Field filter'),
    stacked_area: tr('Tendencia acumulada por segmento', 'Cumulative trend by segment'),
    stacked_bar: tr('Ventas apiladas por segmento', 'Stacked sales by segment'),
    stacked_column: tr('Ventas apiladas por segmento', 'Stacked sales by segment'),
    table: tr('Detalle de resultados', 'Results detail'),
    treemap: tr('Proporción por categoría', 'Proportion by category'),
    circle_view: tr('Ventas por región', 'Sales by region'),
    density: tr('Concentración de puntos', 'Point concentration'),
    multi_row_card: tr('Indicadores', 'Indicators'),
    percent_stacked_area: tr('Participación por segmento', 'Share by segment'),
    polygon: tr('Polígonos', 'Polygons'),
    radar: tr('Comparación por categoría', 'Comparison by category'),
    sankey: tr('Flujo de ventas', 'Sales flow'),
    shape: tr('Forma', 'Shape'),
    sunburst: tr('Ventas por nivel', 'Sales by level'),
    word_cloud: tr('Categorías por ventas', 'Categories by sales'),
    waterfall: tr('Aporte al total', 'Contribution to total'),
  };
  return labels[kind] ?? tr('Nuevo visual', 'New visual');
}
