import { useState } from 'react';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, test, vi } from 'vitest';
import { App } from './app';
import { evaluateExpression } from './authoring/modeling/evaluate';
import { formulaText, parseRowFormula, retypeCalculatedColumns } from './authoring/modeling/expression';
import { modelLabel } from './authoring/modelLabel';
import { contentCounts, versionStatus } from './authoring/historyLabels';
import { remoteCanvasRender, renderCanvasVisuals } from './authoring/CanvasVisuals';
import { createAuthoringDocument, createVisual } from './authoring/seed';
import { getHeadVersion } from './authoring/versioning';
import { validateCanonicalSemanticModel } from './authoring/types';
import { MigrationNotes } from './connections/MigrationNotes';
import { errorDetailOf } from './errorDetail';
import type { InterpretedVisual, QueryResult, VisualSpec } from './runtime/types';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from './runtime/types';
import { counted, pageLabel } from './uiText';
import { usePanelFocus } from './usePanelFocus';
import { MapVisualAdvanced } from './visuals/advanced/MapVisualAdvanced';
import { MatrixVisual } from './visuals/advanced/MatrixVisual';
import { CardVisual } from './visuals/base/CardVisual';
import { CartesianVisual } from './visuals/base/CartesianVisual';
import { formatScalar } from './visuals/base/data';
import { TableVisual } from './visuals/base/TableVisual';
import { importedVisualTitle } from './visuals/base/title';
import { TextVisual } from './visuals/base/TextVisual';
import { TreemapVisual } from './visuals/base/TreemapVisual';

afterEach(() => { cleanup(); vi.unstubAllGlobals(); document.documentElement.lang = ''; });

const visual = (kind: string, roles: Record<string, [string, QueryResult]>): InterpretedVisual => ({
  geometry: {}, kind, name: 'visual', supported: true, title: 'Visual',
  roles: Object.fromEntries(Object.entries(roles).map(([name, [ref, data]]) => [name, { data, ref }])),
});

function measured(width: number, height: number) {
  vi.stubGlobal('ResizeObserver', class implements ResizeObserver {
    private readonly callback: ResizeObserverCallback;
    public disconnect = vi.fn();
    public unobserve = vi.fn();
    public constructor(callback: ResizeObserverCallback) { this.callback = callback; }
    public observe() { this.callback([{ contentRect: { height, width } } as ResizeObserverEntry], this); }
  });
}
const fontSize = (node: HTMLElement | null) => Number(node!.style.fontSize.replace('px', ''));

test.each([[90, 52], [260, 40], [120, 24]])('a %ix%i card fits its label and value', (width, height) => {
  measured(width, height);
  const { container } = render(<CardVisual visual={visual('card', { value: ['measure:Sales', 1234] })} />);
  const label = fontSize(container.querySelector<HTMLElement>('.dv-card-title'));
  const value = fontSize(container.querySelector<HTMLElement>('.dv-card-value'));
  const stacked = container.querySelector<HTMLElement>('.dv-card > div')!.style.flexDirection === 'column';
  expect(stacked ? label * 1.25 + value * 1.05 + 1 : Math.max(label * 1.25, value * 1.05)).toBeLessThanOrEqual(height);
  expect(Math.min(label, value)).toBeGreaterThanOrEqual(8);
});

test.each([
  ['measure:Sales', 95554.35, '"$"#,##0', '$95,554'],
  ['measure:Sales', 95554.35, undefined, '95,554.35'],
  ['measure:Discount', 0.153, undefined, '15,3 %'],
])('the label %s of a bar is written as the number it is', (ref, value, format, expected) => {
  const { container } = render(<CartesianVisual variant="bar" visual={{ ...visual('bar', {
    label: [ref, [value, value / 100]], x_axis: [ref, [value, value / 100]], y_axis: ['field:Item', ['Chairs', 'Tables']],
  }), format_string: format }} />);
  const labels = [...container.querySelectorAll('text[font-weight="600"]')];
  expect(labels.map((label) => label.textContent)[0]).toBe(expected);
  expect(labels[0].getAttribute('fill')).toBe('#ffffff');
  expect(labels[1].getAttribute('fill')).not.toBe('#ffffff');
});

test('forecast months are drawn apart from actual ones, with their interval and without cross-filtering', () => {
  const onDataSelect = vi.fn();
  const { container } = render(<CartesianVisual onDataSelect={onDataSelect} variant="line" visual={{ ...visual('line', {
    color: ['field:Forecast Indicator', ['Actual', 'Actual', 'Estimate', 'Estimate']],
    lower_bound: ['field:Forecast Lower', [null, null, 10, 5]], upper_bound: ['field:Forecast Upper', [null, null, 50, 900]],
    x_axis: ['field:Order Date', ['2020-01-01', '2020-02-01', '2020-03-01', '2020-04-01']], y_axis: ['measure:Sales', [10, 20, 30, 40]],
  }), forecast: { confidence_level: 95, fill_missing: false, horizon: 2, ignore_last: 0, period: 'month', prediction_intervals: true, seasonal: true, time_field: 'x', value_field: 'y' } }} />);
  const pairs = (selector: string) => container.querySelector(selector)!.getAttribute('points')!.split(' ');
  const [actual] = [...container.querySelectorAll('polyline:not([data-forecast-line])')];
  expect(actual.getAttribute('points')!.split(' ')).toHaveLength(2);
  expect(pairs('[data-forecast-line]')).toHaveLength(3);
  expect(pairs('[data-forecast-line]')[0]).toBe(actual.getAttribute('points')!.split(' ')[1]);
  expect(pairs('[data-forecast-band]')).toHaveLength(5);
  expect(pairs('[data-forecast-band]').every((pair) => Number(pair.split(',')[1]) >= 0)).toBe(true);
  expect(container.querySelectorAll('circle[role="button"]')).toHaveLength(2);
  expect(container.textContent).toContain('Previsto');
  expect(container.textContent).toContain('intervalo 95 %');
  expect(container.textContent).toContain('2 previstos');
});

test.each(['bar', 'column'] as const)('a measure on color tints each %s and tells losses from gains', (variant) => {
  const axis = variant === 'bar' ? 'x_axis' : 'y_axis';
  const { container } = render(<CartesianVisual variant={variant} visual={visual(variant, {
    [axis]: ['measure:Sales', [100, 90, 80]], category: ['field:Item', ['Tables', 'Chairs', 'Phones']],
    color: ['measure:Profit', [-50, 0, 50]],
  })} />);
  const fills = [...container.querySelectorAll('.dv-bar')].map((bar) => bar.getAttribute('fill'));
  expect(fills).toEqual(['rgb(184, 90, 13)', 'rgb(217, 217, 217)', 'rgb(38, 88, 143)']);
  expect(container.querySelector('[data-measure-color]')!.textContent).toContain('Profit');
  expect(container.textContent).toContain('Profit: -50');
});

test('a map colors its regions by the measure on color, not by the one on size', () => {
  const atlas = { regions: Object.fromEntries(['US-CA', 'US-TX'].map((id) => [id, { b: [0, 0, 1, 1], d: 'M0 0', l: 'us_state' }])) } as never;
  const { container } = render(<MapVisualAdvanced initialAtlas={atlas} visual={visual('map', {
    color: ['measure:Profit', [10, 20, -30]], detail: ['field:State', ['California', 'California', 'Texas']], size: ['measure:Sales', [1, 1, 900]],
  })} />);
  const regions = [...container.querySelectorAll('[data-region-id]')];
  expect(regions.map((region) => region.getAttribute('fill'))).toEqual(['rgb(38, 88, 143)', 'rgb(184, 90, 13)']);
  expect(regions[0].getAttribute('aria-label')).toContain('Profit: 30');
});

test('each measure is written in its own format when a visual mixes them', () => {
  const formats = { 'measure:Calculation_1': '0.0%', 'measure:Sales': '"$"#,##0' };
  const roles = { label: ['measure:Calculation_1', [0.25]], x_axis: ['measure:Sales', [1200]], y_axis: ['field:Item', ['Chairs']] } as const;
  const mixed = { ...visual('bar', roles as never), role_formats: formats };
  const bar = render(<CartesianVisual variant="bar" visual={mixed} />).container;
  expect(bar.querySelector('text[font-weight="600"]')!.textContent).toBe('25.0%');
  expect(bar.textContent).toContain('$1,200 (25.0%)');
  const table = render(<TableVisual visual={{ ...mixed, geometry: { height: 400 }, kind: 'table' }} />).container;
  expect(table.textContent).toContain('25.0%');
  expect(table.textContent).toContain('$1,200');
});

test('a renamed field shows its new name in titles, headers and factors', () => {
  const labels = { 'field:Sales.Region': 'Area', 'measure:Profit': 'Total Profit' };
  const spec = { bounds: { height: 300, width: 400, x: 0, y: 0 }, data_roles: { value: 'measure:Profit' }, kind: 'kpi_card', role_labels: labels, title: 'card', visual_id: 'v' } as unknown as VisualSpec;
  expect(importedVisualTitle(spec, 'power_bi')).toBe('Total Profit');
  const matrix: InterpretedVisual = { ...visual('pivot_matrix', {
    column: ['field:Year', ['2024']], row: ['field:Sales.Region', ['North']], value: ['measure:Profit', [5]],
  }), role_labels: labels };
  expect(render(<MatrixVisual visual={matrix} />).container.querySelector('thead')!.textContent).toContain('Area');
});

test('measures placed side by side get a panel each, named after their caption', () => {
  const onDataSelect = vi.fn();
  const shown: InterpretedVisual = { ...visual('bar', {
    x_axis: ['measure:Sales', [100, 90]], x_axis_2: ['measure:Calculation_915638162349744128', [0.25, 0.1]], y_axis: ['field:Item', ['Chairs', 'Phones']],
  }), role_formats: { 'measure:Calculation_915638162349744128': '0%' }, role_labels: { 'measure:Calculation_915638162349744128': 'Profit Ratio' } };
  const { container } = render(<CartesianVisual onDataSelect={onDataSelect} variant="bar" visual={shown} />);
  expect(container.querySelector('[data-measure-panels="2"]')).not.toBeNull();
  expect([...container.querySelectorAll('h3')].map((node) => node.textContent)).toEqual(['Visual', 'Sales', 'Profit Ratio']);
  expect(container.querySelectorAll('.dv-bar')).toHaveLength(4);
  expect(container.textContent).toContain('25%');
  fireEvent.click(container.querySelectorAll('g[role="button"]')[2]);
  expect(onDataSelect).toHaveBeenCalledWith(shown, 'field:Item', 'Chairs', 0);
});

test('a measure that only exists at some points of an area is marked there', () => {
  const { container } = render(<CartesianVisual variant="area" visual={{ ...visual('area', {
    color: ['measure:Max', [null, 30, null]], x_axis: ['field:Week', ['2020-01-05', '2020-01-12', '2020-01-19']], y_axis: ['measure:Sales', [10, 30, 20]],
  }) }} />);
  const marks = container.querySelectorAll('[data-highlight="Max"]');
  expect(marks).toHaveLength(1);
  expect(marks[0].textContent).toContain('$30');
});

test('a text box shows the value it is bound to after its title', () => {
  const { container } = render(<TextVisual visual={{ ...visual('text_box', { label: ['field:Current', 'Furniture'] }), title: 'You are currently viewing:' }} />);
  expect(container.textContent).toBe('You are currently viewing:Furniture');
});

test('a treemap is labelled by its next label when the first one is blank, not by its color', () => {
  const { container } = render(<TreemapVisual visual={visual('treemap', {
    color: ['field:Highlighted', [true]], label: ['field:Parent', ['']], label_2: ['field:Current', ['Furniture']], size: ['measure:Sales', [10]],
  })} />);
  expect(container.textContent).toContain('Furniture');
  expect(container.textContent).not.toContain('true');
});

test('a line over dates is drawn in date order whatever order the rows arrive in', () => {
  const { container } = render(<CartesianVisual variant="line" visual={visual('line', {
    x_axis: ['field:Order Date', ['2020-03-01', '2020-01-01', '2020-02-01']], y_axis: ['measure:Sales', [30, 10, 20]],
  })} />);
  const heights = container.querySelector('polyline')!.getAttribute('points')!.split(' ').map((point) => Number(point.split(',')[1]));
  expect(heights).toEqual([...heights].sort((a, b) => b - a));
});

test('a scatter over dates spreads its points on a time scale', () => {
  const { container } = render(<CartesianVisual variant="scatter" visual={visual('scatter', {
    x_axis: ['field:Order Date', ['2020-01-01', '2020-01-11', '2020-03-31']], y_axis: ['measure:Sales', [1, 2, 3]],
  })} />);
  const [first, second, third] = [...container.querySelectorAll('circle')].map((point) => Number(point.getAttribute('cx')));
  expect((second - first) / (third - first)).toBeCloseTo(10 / 90, 2);
  expect(container.textContent).toContain('1 Ene');
});

test('the value axis plots the axis measure and not the color measure', () => {
  const { container } = render(<CartesianVisual variant="bar" visual={visual('bar', {
    color: ['measure:Profit', [900, 800]], x_axis: ['measure:Sales', [5, 7]], y_axis: ['field:Region', ['East', 'West']],
  })} />);
  expect(container.textContent).toContain('Sales');
  expect(container.querySelector('desc')!.textContent).toContain('5 – 7');
  container.querySelectorAll('title, [data-measure-color]').forEach((node) => node.remove());
  expect(container.textContent).not.toMatch(/Profit|900|800/);
});

test.each([['es', 'enero'], ['en', 'January']])('dates and month numbers use the interface language (%s)', (lang, month) => {
  document.documentElement.lang = lang;
  expect(formatScalar(1, 'field:Order Date (month)')).toBe(month);
  expect(formatScalar(2020, 'field:Order Date (year)')).toBe('2020');
});

test('counts, default page names and version states read naturally in both languages', () => {
  expect([contentCounts(1, 2), pageLabel('Page 2'), pageLabel('Sales'), versionStatus('draft')]).toEqual(['1 visual · 2 métricas', 'Página 2', 'Sales', 'borrador']);
  document.documentElement.lang = 'en';
  expect([contentCounts(2, 1), pageLabel('Página 2'), versionStatus('draft')]).toEqual(['2 visuals · 1 metric', 'Page 2', 'draft']);
  expect(counted(0, ['filtro', 'filtros'], ['filter', 'filters'])).toBe('0 filters');
});

test('internal names never reach the data panel', () => {
  expect(modelLabel({ description: 'Profit Ratio', name: 'Calculation_1029072012345' })).toBe('Profit Ratio');
  expect(modelLabel({ name: 'federated.04gg1a2b3c4d5e6f7g' })).toBe('Fuente de datos');
  expect(modelLabel({ description: 'ignored', name: 'Orders' })).toBe('Orders');
});

test('server notices are translated by code and keep the original text only as detail', () => {
  const warnings = [{ code: 'SECURITY_ROLES_REQUIRE_MEMBERS', message: 'Assign members to the migrated roles before sharing: Admins' }];
  const { container } = render(<MigrationNotes locale="es" warnings={warnings} />);
  const detail = container.querySelector('details')!;
  expect(detail.open).toBe(false);
  expect(detail.textContent).toContain('Admins');
  detail.remove();
  expect(container.textContent).not.toMatch(/Assign members/);
});

test.each([['es', /formato antiguo de Tableau.*impórtalo de nuevo/], ['en', /old Tableau format/]] as const)('an old extract says that its data is missing without opening the details (%s)', (locale, advice) => {
  const { container } = render(<MigrationNotes locale={locale} warnings={[{ code: 'TABLEAU_OLD_EXTRACT', message: 'Sales' }]} />);
  expect(container.querySelector('strong')?.textContent).toMatch(advice);
});

test.each(['TABLEAU_FORMULA_NOT_CONVERTED', 'TABLEAU_FILTER_NOT_APPLIED', 'TABLEAU_ACTION_NOT_MIGRATED', 'TABLEAU_SETTINGS_NOT_KEPT'])('%s has its own text in both languages', (code) => {
  const titles = (['es', 'en'] as const).map((locale) => render(<MigrationNotes locale={locale} warnings={[{ code, message: 'Sales' }]} />).container.querySelector('strong')?.textContent);
  expect(new Set([...titles, 'Aviso de la migración.', 'Migration notice.']).size).toBe(4);
});

test('only authors can read the detail of a rejected query', () => {
  expect(errorDetailOf({ detail: ' Unknown field ', error: 'INVALID_QUERY' })).toBe('Unknown field');
  expect(errorDetailOf({ detail: 4, error: 'INVALID_QUERY' })).toBeUndefined();
  expect(errorDetailOf({ detail: 'x'.repeat(900) })).toHaveLength(500);
});

test.each([
  ['year', '2024-01-01'], ['quarter', '2024-07-01'], ['month', '2024-08-01'], ['week_sunday', '2024-08-11'], ['week_monday', '2024-08-12'], ['day', '2024-08-15'],
])('date_trunc to %s matches the service and is accepted in a model', (unit, expected) => {
  const { model } = getHeadVersion(createAuthoringDocument());
  const expression = { children: [{ kind: 'literal' as const, value: '2024-08-15' }, { kind: 'literal' as const, value: unit }], kind: 'func' as const, name: 'date_trunc' };
  const source = { dataset: { columns: [], name: 'sales', rows: [] }, model } as unknown as Parameters<typeof evaluateExpression>[2]['source'];
  expect(evaluateExpression(expression, [{}], { activeMetrics: new Set(), source })).toBe(expected);
  const [entity, ...rest] = model.entities;
  expect(() => validateCanonicalSemanticModel({ ...model, entities: [{ ...entity, fields: [...entity.fields, { data_type: 'date', expression, name: 'Period' }] }, ...rest] })).not.toThrow();
});

test.each([['parse_date', 'date', 'auto'], ['parse_datetime', 'datetime', 'MM/dd/yyyy']] as const)('imported %s survives validation and formula editing', (name, dataType, mask) => {
  const { model } = getHeadVersion(createAuthoringDocument());
  const [entity, ...rest] = model.entities;
  const expression = { children: [{ kind: 'field_ref' as const, name: 'Order Date' }, { kind: 'literal' as const, value: mask }], kind: 'func' as const, name };
  const imported = validateCanonicalSemanticModel({ ...model, entities: [{ ...entity, fields: [...entity.fields, { data_type: 'string', name: 'Order Date' }, { data_type: dataType, expression, name: 'Parsed' }] }, ...rest] });
  const formula = formulaText(expression);
  expect(formula.editable).toBe(true);
  const edited = parseRowFormula(formula.text, imported, entity.name, 'Parsed');
  expect(edited).toMatchObject(expression);
  const updated = retypeCalculatedColumns(imported, imported.entities[0], 'Parsed', edited);
  expect(updated.fields.find((field) => field.name === 'Parsed')?.data_type).toBe(dataType);
});

test('a text box shows its text in the editor without waiting for data', () => {
  const { model, presentation } = getHeadVersion(createAuthoringDocument());
  const text = { data_roles: {}, format_settings: { show_title: true }, geometry: { height: 60, visibility: 'visible', width: 300, x: 0, y: 0 }, id: 'note', kind: 'text_box', name: 'note', title: 'First line\nSecond line' };
  const { plan, states } = remoteCanvasRender({ ...presentation, visuals: [text] } as unknown as typeof presentation, model, { baseline: [], payload: {
    plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [] }, results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {} },
  }, status: 'ready' });
  expect(states).toEqual(['ready']);
  expect(plan.visuals[0]).toMatchObject({ kind: 'text_box', title: 'First line\nSecond line' });
});

test('a bound text box uses only the current remote measure in the editor', () => {
  const { model, presentation } = getHeadVersion(createAuthoringDocument());
  const note = createVisual('text_box', 0, { id: 'note', title: 'Sales', data_roles: { value: 'measure:Sales' } });
  const snapshot = { ...presentation, visuals: [note] };
  const data = { 'measure:Sales': [42] };
  const payload = {
    plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [{ name: 'note', kind: 'text_box', data_roles: note.data_roles }] },
    results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: { note: data } },
  } as const;
  const runtime = { baseline: [note], payload, status: 'ready' as const };
  expect(remoteCanvasRender(snapshot, model, runtime).results[note.name]).toEqual(data);
  const pending = remoteCanvasRender(snapshot, model, { ...runtime, modelChanged: true });
  expect(pending.states).toEqual(['pending-change']);
  expect(pending.results).toEqual({});
});

test('a ranked text box uses remote winners in the editor and shows edited text immediately', () => {
  const { model, presentation } = getHeadVersion(createAuthoringDocument());
  const title = '… had the highest Close % at …';
  const paragraphs = [{ runs: [{ text: '…', value_ref: 'field:__inline_1' }, { text: ' had the highest Close % at ' }, { text: '…', value_ref: 'field:__inline_2' }] }];
  const note = { ...createVisual('text_box', 0, { id: 'note', title, data_roles: {} }), look: { paragraphs }, look_title: title };
  const data = { 'field:__inline_1': ['Peyton Davis'], 'field:__inline_2': ['0.692'] };
  const payload = {
    plan: {
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals: [{
        name: 'note',
        kind: 'text_box',
        data_roles: { value: 'field:__inline_1', value_2: 'field:__inline_2' },
        look: { paragraphs },
        role_formats: { 'field:__inline_2': '0.0%' },
        title,
      }],
    },
    results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: { note: data } },
  } as const;
  const runtime = { baseline: [note], payload, status: 'ready' as const };
  const rendered = remoteCanvasRender({ ...presentation, visuals: [note] }, model, runtime);
  expect(rendered.states).toEqual(['ready']);
  expect(rendered.results[note.name]).toEqual(data);
  expect(rendered.plan.visuals[0].data_roles).toEqual({ value: 'field:__inline_1', value_2: 'field:__inline_2' });
  expect(remoteCanvasRender({ ...presentation, visuals: [note] }, model, { ...runtime, modelChanged: true }).states).toEqual(['pending-change']);
  const edited = remoteCanvasRender({ ...presentation, visuals: [{ ...note, title: 'Edited headline' }] }, model, runtime);
  expect(edited.states).toEqual(['ready']);
  expect(edited.plan.visuals[0].look?.paragraphs).toBeUndefined();
  expect(edited.plan.visuals[0].title).toBe('Edited headline');
});

test('the editor shows the saved numeric slicer value even when its display name differs from its ID', () => {
  const { model, presentation } = getHeadVersion(createAuthoringDocument());
  const pick = createVisual('slicer', 0, { id: 'pick', name: 'Adjustment', data_roles: { value: 'field:Rate' } });
  const expression = { kind: 'field_ref', name: 'Rate', entity: 'Options' };
  const payload = {
    plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [
      { name: 'pick', kind: 'slicer', data_roles: pick.data_roles, query: { from_datasource: 'Options', select: [{ alias: 'Rate', expression }] } },
      { name: 'note', kind: 'text_box', query: { from_datasource: 'Options', filters: [{ expression, op: 'eq', values: [0] }] } },
    ] },
    results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: { pick: { 'field:Rate': [0, 10] } } },
  } as const;
  const visuals = [pick];
  const elements = renderCanvasVisuals({ model, presentation: { ...presentation, visuals }, runtime: { status: 'ready', baseline: visuals, payload } });
  render(<>{elements}</>);
  const select = screen.getByRole<HTMLSelectElement>('combobox');
  expect(select.disabled).toBe(true);
  expect(select.selectedOptions[0].text).toBe('0');
});

test('the editor says why imported visuals have no data when their display names differ from their IDs', () => {
  const { model, presentation } = getHeadVersion(createAuthoringDocument());
  const visuals = [['joined', 'Card'], ['filtered', 'Trend']].map(([id, name]) => createVisual('column', 0, { id, name }));
  const payload = {
    plan: {
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      metadata: {
        origin: 'power_bi',
        diagnostics: [{ kind: 'query', name: 'joined', reason: 'visual query requires exactly one unambiguous entity' }],
        query_issues: [{ name: 'filtered', reason: 'unsupported_visual_filter' }],
      },
      visuals: visuals.map(({ id, kind, data_roles }) => ({ name: id, kind, data_roles })),
    },
    results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: Object.fromEntries(visuals.map(({ id }) => [id, { status: 'data_unavailable', reason: 'query_unavailable' }])) },
  } as unknown as Extract<Parameters<typeof remoteCanvasRender>[2], { status: 'ready' }>['payload'];
  document.documentElement.lang = 'en';
  render(<>{renderCanvasVisuals({ model, presentation: { ...presentation, visuals }, runtime: { status: 'ready', baseline: visuals, payload } })}</>);
  expect(screen.getAllByRole('note').map((note) => note.querySelector('p span')?.textContent)).toEqual([
    'The tables it uses lack a single clear relationship.',
    'A filter on this visual could not be reproduced.',
  ]);
});

test('a report without content is an empty state and not an error', async () => {
  const fetchImpl = vi.fn(async () => ({ json: async () => ({ error: 'RUNTIME_NOT_MATERIALIZED' }), ok: false, status: 409, statusText: 'Conflict' }));
  render(<App fetchImpl={fetchImpl} versionId="v1" persistBookmarks={false} />);
  await expect(screen.findByText('Este informe todavía no tiene contenido.')).resolves.toBeTruthy();
  expect(screen.queryByRole('alert')).toBeNull();
});

test('viewers never see migration, credential or role diagnostics', () => {
  const { container } = render(<App persistBookmarks={false} initialPayload={{
    plan: { metadata: { capabilities: [{ message: 'capability note' }], diagnostics: [{ message: 'Assign members to the migrated roles' }], origin: 'tableau' },
      schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [{ kind: 'mystery_kind', name: 'x', page: 'Main', title: 'Odd one' }] },
    results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {} },
  }} />);
  expect(container.textContent).not.toMatch(/Assign members|capability note|mystery_kind/);
});

function BusyPanel() {
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const panel = usePanelFocus<HTMLDivElement>(open);
  return <>
    <button onClick={() => setOpen(true)} type="button">open</button>
    {open && <div onKeyDown={(event) => { if (event.key === 'Escape') { setOpen(false); } }} ref={panel} role="dialog" aria-label="panel" tabIndex={-1}>
      <button disabled={busy} onClick={() => setBusy(true)} type="button">test connection</button>
      <button onClick={() => setBusy(false)} type="button">finish</button>
    </div>}
  </>;
}

test('disabling the pressed button keeps focus in the dialog, then gives it back', async () => {
  render(<BusyPanel />);
  fireEvent.click(screen.getByRole('button', { name: 'open' }));
  const action = screen.getByRole('button', { name: 'test connection' });
  action.focus();
  fireEvent.click(action);
  const dialog = screen.getByRole('dialog');
  await waitFor(() => expect(document.activeElement).toBe(dialog));
  fireEvent.click(screen.getByRole('button', { name: 'finish' }));
  await waitFor(() => expect(document.activeElement).toBe(action));
  fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
  expect(screen.queryByRole('dialog')).toBeNull();
});
