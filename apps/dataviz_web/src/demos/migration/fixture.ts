import type { RuntimePayload } from '../../runtime/client';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../../runtime/types';
import type { Localized, MigrationEvidence, MigrationExample, MigrationShowcaseArtifact } from './artifact';

const label = (en: string, es = en): Localized => ({ en, es });

export const SYNTHETIC_ORDERS = [
  { region: 'North', category: 'Equipment', sales: 18400, orders: 92 },
  { region: 'North', category: 'Supplies', sales: 12600, orders: 126 },
  { region: 'North', category: 'Services', sales: 9000, orders: 30 },
  { region: 'South', category: 'Equipment', sales: 14600, orders: 73 },
  { region: 'South', category: 'Supplies', sales: 8400, orders: 84 },
  { region: 'South', category: 'Services', sales: 12000, orders: 40 },
] as const;

function snapshot(filter: string, page: 'overview' | 'orders') {
  const rows = SYNTHETIC_ORDERS.filter((row) => filter === 'all' || row.region === filter);
  const sales = rows.reduce((sum, row) => sum + row.sales, 0);
  const orders = rows.reduce((sum, row) => sum + row.orders, 0);
  const categories = ['Equipment', 'Supplies', 'Services'];
  const measure = page === 'overview' ? 'sales' : 'orders';
  const values = categories.map((category) => rows.filter((row) => row.category === category).reduce((sum, row) => sum + row[measure], 0));
  const metric = page === 'overview' ? label('Sales (USD)', 'Ventas (USD)') : label('Orders', 'Pedidos');
  const runtime: RuntimePayload = {
    plan: {
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      description: 'Synthetic migration interaction fixture; not output of a migration.',
      visuals: [
        { name: 'sales', kind: 'card', title: 'Sales (USD)', page, data_roles: { value: 'measure:sales' },
          geometry: { x: 24, y: 24, width: 552, height: 124 } },
        { name: 'orders', kind: 'card', title: 'Orders', page, data_roles: { value: 'measure:orders' },
          geometry: { x: 600, y: 24, width: 576, height: 124 } },
        { name: 'category', kind: 'bar', title: `${metric.en} by category`, page,
          data_roles: { category: 'field:category', value: `measure:${measure}` },
          geometry: { x: 24, y: 172, width: 1152, height: 564 } },
      ],
    },
    results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {
      sales: { 'measure:sales': sales }, orders: { 'measure:orders': orders },
      category: { 'field:category': categories, [`measure:${measure}`]: values },
    } },
  };
  return { filter, runtime, sourceValues: categories.map((category, index) => ({
    label: label(category, { Equipment: 'Equipamiento', Supplies: 'Suministros', Services: 'Servicios' }[category]), value: values[index],
  })) };
}

const evidence: MigrationEvidence[] = (['structural', 'numerical', 'runtime', 'visual', 'operational'] as const).map((dimension) => ({
  dimension, status: 'not_run',
  detail: label('No migration evidence attached to this interaction fixture.', 'Esta demo de interacción no incluye evidencia de migración.'),
}));

function example(id: MigrationExample['id']): MigrationExample {
  return {
    id, title: label('Synthetic retail / Q1 2026', 'Comercio ficticio / T1 2026'),
    filter: { label: label('Region', 'Región'), options: [
      { value: 'all', label: label('All regions', 'Todas las regiones') },
      { value: 'North', label: label('North', 'Norte') }, { value: 'South', label: label('South', 'Sur') },
    ] },
    pages: [
      { id: 'overview', title: label('Sales overview', 'Resumen de ventas'), variants: ['all', 'North', 'South'].map((filter) => snapshot(filter, 'overview')) },
      { id: 'orders', title: label('Order volume', 'Volumen de pedidos'), variants: ['all', 'North', 'South'].map((filter) => snapshot(filter, 'orders')) },
    ],
    mappings: [
      { kind: 'metric', source: id === 'power-bi' ? 'SUM(Orders[Sales])' : 'SUM([Sales])', destination: 'measure:sales', note: label('Sum of synthetic sales in USD', 'Suma de ventas ficticias en USD') },
      { kind: 'metric', source: id === 'power-bi' ? 'SUM(Orders[Order count])' : 'SUM([Order count])', destination: 'measure:orders', note: label('Sum of synthetic order counts', 'Suma de pedidos ficticios') },
      { kind: 'field', source: 'Category', destination: 'field:category', note: label('Equipment, supplies and services', 'Equipamiento, suministros y servicios') },
      { kind: 'filter', source: 'Region', destination: 'field:region', note: label('Applied to all aggregate inputs before summing', 'Se aplica a todas las filas antes de sumar') },
    ], evidence,
  };
}

export const syntheticMigrationFixture: MigrationShowcaseArtifact = {
  schema_version: 'migration-showcase/1', kind: 'synthetic_fixture', id: 'synthetic-retail-v1',
  description: label('Invented retail data. Source views are illustrative; the destination uses the DataVIZ renderer. This is not a verified migration.',
    'Datos comerciales inventados. Los orígenes son ilustrativos; el destino usa el renderizador de DataVIZ. No es una migración verificada.'),
  examples: [example('power-bi'), example('tableau')],
};
