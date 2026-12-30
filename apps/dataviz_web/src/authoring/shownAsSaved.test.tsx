import { cleanup, fireEvent, render, within } from '@testing-library/react';
import { afterEach, describe, expect, it, test, vi } from 'vitest';

import { App } from '../app';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../runtime/types';
import type { RenderPlan, VisualSpec } from '../runtime/types';
import { RenderPlanInterpreter } from '../runtime/interpreter';
import { CustomVisual } from '../visuals/custom/CustomVisual';
import VisualProperties from './VisualProperties';
import { visualFromIR, visualToIR } from './presentationBridge';
import { renderPlanForPresentation } from './presentationPlan';
import { backdrops, importedText } from '../visuals/base/surfaceContrast';
import { createSeedModel, createVisual } from './seed';
import type { CanonicalVisualPresentation, SemanticModel, VisualLayoutSpec } from './types';

afterEach(cleanup);

async function shown(plan: RenderPlan, text: string): Promise<HTMLElement> {
  const payload = { plan, results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {} } };
  const fetchImpl = async () => ({ json: async () => payload, ok: true, status: 200, statusText: 'OK' });
  const view = render(<App endpoint="/api/versions/v1/runtime" fetchImpl={fetchImpl} />);
  await view.findByText(text);
  return view.container.querySelector<HTMLElement>('.dv-visual')!;
}

const CALC = 'Calculation_695243206596276224';

const model = (): SemanticModel => {
  const seed = createSeedModel();
  const [metric] = seed.metrics;
  const calculated = (name: string, description: string) => ({ ...metric, name, description });
  return { ...seed, metrics: [calculated('Calculation_1029072529119113216', 'Max'), calculated(CALC, 'Parameter Metric'), ...seed.metrics] };
};

function imported(intent: CanonicalVisualPresentation['intent'], bindings: [CanonicalVisualPresentation['bindings'][number]['role'], string][], properties = {}): CanonicalVisualPresentation {
  const visual = visualToIR(createVisual('bar', 0));
  return {
    ...visual,
    bindings: bindings.map(([role, field_name], index) => ({ ...visual.bindings[0], binding_id: `b${index}`, field_name, role })),
    intent,
    properties,
  };
}

function panel(selected: VisualLayoutSpec, planned?: VisualSpec, semantic = model()) {
  const onUpdateVisual = vi.fn<(visual: VisualLayoutSpec, message: string) => void>();
  const view = render(<VisualProperties canvas={{ background_color: '#ffffff', height: 760, width: 1200 }} kinds={[[selected.kind, selected.kind]]}
    model={semantic} onUpdateVisual={onUpdateVisual} planned={planned} selected={selected} />);
  const well = (label: string) => view.getByLabelText(label) as HTMLSelectElement;
  return { onUpdateVisual, text: (label: string) => well(label).selectedOptions[0]?.textContent, view, well };
}

describe('field wells of an imported chart', () => {
  const bar = () => imported('bar', [['y_axis', 'Region'], ['label', CALC], ['x_axis', CALC]]);

  it('shows the measure of a horizontal bar by its caption and edits the binding it came from', () => {
    const base = bar();
    const { onUpdateVisual, text, well } = panel(visualFromIR(base));
    expect(text('Eje Y · categoría')).toBe('Region');
    expect(text('Eje X · valores')).toBe('Parameter Metric');
    fireEvent.change(well('Eje X · valores'), { target: { value: 'measure:Sales' } });
    const saved = visualToIR(onUpdateVisual.mock.calls[0][0], base);
    expect(saved.bindings.map(({ role, field_name }) => [role, field_name])).toEqual([['y_axis', 'Region'], ['label', 'Sales'], ['x_axis', 'Sales']]);
  });

  const afterValue = (base: CanonicalVisualPresentation, planned?: VisualSpec) => {
    cleanup();
    const { onUpdateVisual, well } = panel(visualFromIR(base), planned);
    fireEvent.change(well('Eje X · valores'), { target: { value: 'measure:Sales' } });
    const edited = onUpdateVisual.mock.calls[0][0];
    return { edited, saved: visualToIR(edited, base) };
  };
  const boundTo = ({ bindings }: CanonicalVisualPresentation) => Object.fromEntries(bindings.map(({ field_name, role }) => [role, field_name]));

  it('moves what repeats the replaced measure and keeps what was chosen apart', () => {
    const repeated = imported('bar', [['y_axis', 'Region'], ['label', 'Profit'], ['color', CALC], ['tooltip', CALC], ['size', CALC], ['x_axis', CALC]]);
    expect(boundTo(afterValue(repeated).saved)).toEqual({ color: 'Sales', label: 'Profit', size: 'Sales', tooltip: 'Sales', x_axis: 'Sales', y_axis: 'Region' });
    const planned = { data_roles: { label: `field:${CALC}__avg`, x_axis: `field:${CALC}`, y_axis: 'field:Region' }, kind: 'bar', name: 'b' };
    expect(boundTo(afterValue(bar(), planned).saved)).toMatchObject({ label: CALC, x_axis: 'Sales' });
  });

  it('keeps the order on the measure that is drawn', () => {
    const base = bar();
    base.bindings[1] = { ...base.bindings[1], format_string: '0%', sort_order: 'desc' };
    const { edited, saved } = afterValue(base);
    expect(edited.sort).toEqual({ by: 'Sales', direction: 'desc' });
    expect(visualFromIR(saved).sort).toEqual(edited.sort);
    expect(saved.bindings.map(({ format_string }) => format_string)).toEqual([null, null, null]);
  });

  it('keeps the order on the category that is drawn and names a text label by its caption', () => {
    const [entity] = createSeedModel().entities;
    entity.fields.push({ data_type: 'string', description: 'Customer type', name: 'Calculation_123456' });
    const selected = { ...createVisual('bar', 0), data_roles: { category: 'field:Region', label: 'field:Calculation_123456', value: 'measure:Sales' }, sort: { by: 'Region', direction: 'asc' as const } };
    const { onUpdateVisual, text, well } = panel(selected, undefined, { ...model(), entities: [entity] });
    expect(text('Etiqueta')).toBe('Customer type');
    fireEvent.change(well('Eje Y · categoría'), { target: { value: 'field:OrderDate' } });
    expect(onUpdateVisual.mock.calls[0][0].sort).toEqual({ by: 'OrderDate', direction: 'asc' });
  });

  it('keeps the order of a category sorted by another column', () => {
    const base = imported('bar', [['y_axis', 'Region'], ['x_axis', CALC]], { sort_by_columns: { b0: 'measure:Rank' } });
    base.bindings[0] = { ...base.bindings[0], sort_order: 'asc' };
    const { edited, saved } = afterValue(base);
    expect(edited.sort).toEqual({ by: 'Rank', direction: 'asc' });
    expect(visualFromIR(saved).sort).toEqual(edited.sort);
  });

  it.each(['bar', 'stacked_bar', 'percent_stacked_bar'] as const)('shows, changes and clears the label of a %s', (kind) => {
    const base = imported(kind, [['y_axis', 'Region'], ['label', 'Profit'], ['x_axis', CALC]]);
    base.bindings[2] = { ...base.bindings[2], aggregation: 'sum' };
    const { onUpdateVisual, text, well } = panel(visualFromIR(base));
    expect(text('Etiqueta')).toBe('Profit');
    fireEvent.change(well('Etiqueta'), { target: { value: `measure:${CALC}` } });
    fireEvent.change(well('Etiqueta'), { target: { value: '' } });
    const [changed, cleared] = onUpdateVisual.mock.calls.map(([visual]) => visualToIR(visual, base));
    expect(changed.bindings[1]).toMatchObject({ aggregation: 'sum', field_name: CALC, role: 'label' });
    expect(boundTo(cleared)).toEqual({ x_axis: CALC, y_axis: 'Region' });
  });

  it('reads an aggregated field as the value', () => {
    const [entity] = createSeedModel().entities;
    const amount = entity.fields.find(({ data_type }) => data_type === 'decimal' || data_type === 'integer')!.name;
    const query = { select: [{ alias: 'Region', expression: { kind: 'field_ref' } }, { alias: amount, expression: { kind: 'agg' } }] };
    const column = panel(visualFromIR(imported('column', [['x_axis', 'Region'], ['y_axis', amount]])), { kind: 'column', name: 'c', query });
    expect([column.text('Eje X · categoría'), column.text('Eje Y · valores')]).toEqual(['Region', amount]);
  });

  it('never shows a field that is not used', () => {
    const empty = panel(visualFromIR(imported('bar', [])));
    expect([empty.text('Eje Y · categoría'), empty.text('Eje X · valores')]).toEqual(['— Sin asignar —', '— Sin asignar —']);
  });

  it.each([
    ['scatter', { x_axis: 'measure:Sales', value: 'measure:Profit', category: 'field:Region' }, ['Sales', 'Profit', 'Region']],
    ['scatter', { category: 'measure:Sales', y_axis: 'measure:Profit' }, ['Sales', 'Profit', '— Sin asignar —']],
    ['sunburst', { row: 'field:Region', row_2: 'field:Segment', value: 'measure:Sales' }, ['Region', 'Segment', '— Sin asignar —', 'Sales']],
    ['slicer', { filter_target: 'field:Region' }, ['Region']],
    ['map', { color: 'measure:Sales', label: 'measure:Sales', label_2: 'field:Region' }, ['Region', '— Sin asignar —']],
    ['kpi', { label: `field:${CALC}` }, ['Parameter Metric']],
  ])('keeps the wells of a %s with %j', (kind, data_roles, shown) => {
    const { view } = panel({ ...createVisual(kind, 0), data_roles });
    const section = within(view.getByRole('heading', { name: 'Campos del visual' }).parentElement!);
    expect(section.getAllByRole('combobox').map((select) => (select as HTMLSelectElement).selectedOptions[0].textContent)).toEqual(shown);
  });

  it('hides field wells and internal inline names when inspecting a ranked text box', () => {
    const selected = {
      ...createVisual('text_box', 0, {
        data_roles: { value: 'field:__inline_1', value_2: 'field:__inline_2' },
        title: '… had the highest Close % at …',
      }),
      look: { paragraphs: [{ runs: [{ text: '…', value_ref: 'field:__inline_1' }, { text: ' at ' }, { text: '…', value_ref: 'field:__inline_2' }] }] },
    };
    const { view } = panel(selected, {
      data_roles: selected.data_roles,
      kind: 'text_box',
      name: selected.id,
      role_formats: { 'field:__inline_2': '0.0%' },
    });
    expect(view.queryByRole('heading', { name: 'Campos del visual' })).toBeNull();
    expect(view.container.textContent).not.toContain('__inline_');
    expect(view.container.innerHTML).not.toContain('__inline_');
  });
});

describe('look chosen by the author', () => {
  const edited = (base: CanonicalVisualPresentation, changes: Partial<VisualLayoutSpec['format_settings']>, kind?: string) => {
    const shown = visualFromIR(base);
    return visualToIR({ ...shown, format_settings: { ...shown.format_settings, ...changes }, kind: kind ?? shown.kind }, base);
  };

  it('is saved only when the author changes it', () => {
    const base = imported('scatter', [['x_axis', 'Sales'], ['y_axis', 'Profit']], { display_style: { show_category_labels: false } });
    expect(visualFromIR(base).format_settings.show_category_labels).toBe(false);
    expect(edited(base, { accent_color: '#123456' }).properties.display_style).toEqual({ show_category_labels: false });
    expect(edited({ ...base, properties: {} }, {}).properties).not.toHaveProperty('display_style');
    const chosen = edited(base, { background_color: '#fff2cc', show_category_labels: true, show_data_labels: false, show_title: false });
    const look = { background_color: '#fff2cc', show_category_labels: true, show_data_labels: false, show_title: false };
    expect(chosen.properties.display_style).toEqual(look);
    expect(visualFromIR(chosen).format_settings).toMatchObject(look);
    expect(edited(chosen, {}, 'bar').properties.display_style).toEqual({ background_color: '#fff2cc', show_data_labels: false, show_title: false });
    expect(edited(chosen, { background_color: '#ffffff', show_title: true }).properties.display_style).toMatchObject({ background_color: '#ffffff', show_title: true });
  });

  it('reaches the hosted viewer and leaves other visuals alone', async () => {
    const spec = { data_roles: {}, geometry: { height: 100, width: 100, x: 0, y: 0 }, kind: 'text_box', page: 'p' };
    const plan = { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [
      { ...spec, name: 'plain', title: 'Plain' },
      { ...spec, name: 'styled', title: 'Styled', properties: { background_color: '#fff2cc', show_title: false } },
    ] };
    const payload = { plan, results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {} } };
    const fetchImpl = async () => ({ json: async () => payload, ok: true, status: 200, statusText: 'OK' });
    const { container, findByText } = render(<App endpoint="/api/versions/v1/runtime" fetchImpl={fetchImpl} />);
    await findByText('Styled');
    const article = (name: string) => container.querySelector<HTMLElement>(`[data-visual="${name}"]`)!;
    expect(article('styled').dataset.showTitle).toBe('false');
    expect(article('styled').style.getPropertyValue('--dv-card-bg')).toBe('#fff2cc');
    expect(article('styled').style.background).toBe('rgb(255, 242, 204)');
    expect(article('plain').dataset.showTitle).toBeUndefined();
    expect(article('plain').style.background).toBe('');
  });

  it.each(['power_bi', 'tableau', 'studio'])('reads unmarked %s charts on their dark color and leaves the phone colors alone', async (origin) => {
    const plan = {
      metadata: { origin, page_backgrounds: { page: '#222431' } },
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals: [{ data_roles: {}, geometry: { height: 100, width: 100, x: 0, y: 0 }, kind: 'text_box', name: 'saved',
        page: 'page', properties: { background_color: '#223344' }, title: 'Saved' }],
    };
    const payload = { plan, results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {} } };
    const fetchImpl = async () => ({ json: async () => payload, ok: true, status: 200, statusText: 'OK' });
    const { container, findByText } = render(<App endpoint="/api/versions/v1/runtime" fetchImpl={fetchImpl} />);
    await findByText('Saved');
    const article = container.querySelector<HTMLElement>('[data-visual="saved"]')!;
    expect(article.style.getPropertyValue('--dv-card-bg')).toBe('#223344');
    expect(article.style.getPropertyValue('--dv-ink')).toBe('#f1f5f9');
    expect(container.querySelector('[data-pbi-backgrounds], [data-visual-bg]')).toBeNull();
    expect(container.querySelector<HTMLElement>('.dv-canvas')!.style.background).toBe('');
  });

  it('retains tab order through a title edit, local preview and the published runtime schema', async () => {
    const visuals = [2, -1, 1].map((tab_index, index) => {
      const base = imported('text_box', []);
      base.visual_id = `label-${index}`;
      base.accessibility.tab_index = tab_index;
      const saved = visualToIR({ ...visualFromIR(base), title: `Edited ${index}` }, base);
      return visualFromIR(saved);
    });
    const canvas = { background_color: '#ffffff', height: 400, width: 600 };
    const plan = renderPlanForPresentation({ canvas, pbi_backgrounds: true, visuals });
    expect(plan.visuals.map((item) => item.tab_order)).toEqual([2, -1, 1]);
    const payload = { plan: { ...plan, metadata: { pbi_backgrounds: true } }, results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {} } };
    const fetchImpl = async () => ({ json: async () => payload, ok: true, status: 200, statusText: 'OK' });
    const view = render(<App endpoint="/api/versions/v1/runtime" fetchImpl={fetchImpl} />);
    await view.findByText('Edited 2');
    expect([...view.container.querySelectorAll('article')].map((node) => [node.textContent, node.tabIndex]))
      .toEqual([['Edited 2', 0], ['Edited 0', 0], ['Edited 1', -1]]);
  });

  it('carries author typography through editing and the runtime schema for every plan that has it', async () => {
    const display_style = { bold: true, font_size_pt: 18, italic: true, text_align: 'right', text_color: '#FFCC00' };
    const base = imported('text_box', [], { display_style });
    const visual = visualFromIR({ ...base, title: 'Caption' });
    expect(visualToIR(visual, base).properties.display_style).toEqual(display_style);
    const canvas = { background_color: '#222431', height: 400, width: 600 };
    for (const enabled of [false, true]) {
      const plan = renderPlanForPresentation({ canvas, pbi_backgrounds: enabled, visuals: [visual] });
      expect(plan.visuals[0].properties).toMatchObject(display_style);
      const article = await shown({ ...plan, metadata: { page_backgrounds: { [plan.visuals[0].page!]: '#222431' }, pbi_backgrounds: enabled } }, 'Caption');
      expect(['color', 'size', 'weight', 'style', 'align'].map((name) => article.style.getPropertyValue(`--pbi-${name}`)))
        .toEqual(['#FFCC00', '18pt', '700', 'italic', 'right']);
      cleanup();
    }
  });

  it('draws the runs and the border of an imported text zone from the editor plan', async () => {
    const paragraphs = [
      { align: 'center', runs: [{ bold: true, color: '#333333', font_size_pt: 36, text: 'Big ' }, { color: '#C00000', font_size_pt: 18, italic: true, text: 'note' }] },
      { runs: [{ color: '#333333', font_size_pt: 36, text: 'Second line' }] },
    ];
    const base = imported('text_box', [], { display_style: { bold: true, font_family: 'Georgia', font_size_pt: 36, text_color: '#333333', underline: true }, paragraphs });
    base.title = 'Big note\nSecond line';
    base.style = { ...base.style, border_color: '#4E79A7', border_width_px: 3 };
    const canvas = { background_color: '#ffffff', height: 400, width: 600 };
    const article = await shown(renderPlanForPresentation({ canvas, visuals: [visualFromIR(base)] }), 'note');
    const run = (text: string) => within(article).getByText(text).style;
    expect(run('Big').fontWeight).toBe('700');
    expect(run('Big').fontSize).toBe('');
    expect([run('note').color, run('note').fontSize, run('note').fontStyle, run('note').fontWeight]).toEqual(['rgb(192, 0, 0)', '0.5em', 'italic', '400']);
    expect(within(article).getByText('Big').parentElement!.style.textAlign).toBe('center');
    expect(article.style.getPropertyValue('--pbi-font')).toContain('Georgia');
    expect(article.style.getPropertyValue('--pbi-line')).toBe('underline');
    expect(article.querySelector('[data-zone-border] [stroke="#4E79A7"]')?.getAttribute('stroke-width')).toBe('3');
  });

  it('shows and saves the new text once the author edits a title with runs', () => {
    const base = imported('text_box', [], { paragraphs: [{ runs: [{ bold: true, text: 'Old' }] }] });
    base.title = 'Old';
    const visual = visualFromIR(base);
    const canvas = { background_color: '#ffffff', height: 400, width: 600 };
    const look = (title: string) => renderPlanForPresentation({ canvas, visuals: [{ ...visual, title }] }).visuals[0].look;
    expect(look('Old')?.paragraphs).toHaveLength(1);
    expect(look('New')?.paragraphs).toBeUndefined();
    expect(visualToIR(visual, base).properties).toHaveProperty('paragraphs');
    expect(visualToIR({ ...visual, title: 'New' }, base).properties).not.toHaveProperty('paragraphs');
  });

  it('gives the editor the colors, scales and axes of the saved visual and nothing to a visual without them', () => {
    const chosen = {
      axes: { second: { reversed: true }, value: { reversed: true, show: false } }, axis_ranges: { y_axis: { end: 1200, start: 700 } }, reference_lines: [{ compute: 'constant', value: 5 }], line_type: 'step_after', shared_axis: ['y_axis', 'y_axis_2'], category_colors: { Labs: '#E15759' }, color_scale: { max_color: '#49525E', min_color: '#AE123A' }, series_colors: { East: '#AD631E' },
    };
    const base = imported('bar', [['y_axis', 'Region'], ['x_axis', 'Sales']], { ...chosen, display_style: { color: '#D0DBE8' } });
    base.style = { ...base.style, color_palette: ['#1F77B4', '#FF7F0E'] };
    expect(visualFromIR(base).look).toEqual({ ...chosen, color: '#D0DBE8', color_palette: ['#1F77B4', '#FF7F0E'] });
    expect(visualFromIR(imported('bar', [['y_axis', 'Region'], ['x_axis', 'Sales']])).look).toBeUndefined();
  });

  it('replaces only colors below 3:1 on stacked white surfaces', () => {
    expect(importedText({ text_color: '#949494' })).toEqual({ '--pbi-color': '#949494' });
    expect(importedText({ text_color: '#959595' })).toEqual({ '--pbi-color': '#959595', '--pbi-phone': '#172536' });
    expect(importedText({ font_size_pt: -2, text_align: 'bad', text_color: 'red' })).toEqual({});
  });

  it('drops an author color that vanishes on a known surface and keeps it over pictures and tints', () => {
    const rect = { height: 100, left: 0, top: 0, width: 100 };
    const label = { background: 'transparent', id: 'label', rect };
    const color = (background: unknown, ...under: Partial<Parameters<typeof backdrops>[0][number]>[]) => importedText(
      { font_size_pt: 18, text_color: '#FFFFFF' }, background,
      backdrops([...under.map((item, index) => ({ background: 'transparent', id: String(index), rect, ...item })), label]).get('label'),
    )['--pbi-color'];
    expect(color('transparent')).toBeUndefined();
    expect(color('#F5F5F5')).toBeUndefined();
    expect(color('#112233')).toBe('#FFFFFF');
    expect(color('transparent', { figure: { fill: '#112233' } })).toBe('#FFFFFF');
    expect(color('transparent', { picture: true })).toBe('#FFFFFF');
    expect(color('transparent', { figure: { fill: '#112233', fill_opacity: 0.5 } })).toBe('#FFFFFF');
    expect(color('#1122334D')).toBe('#FFFFFF');
  });

  it('paints axes and legends with the author color and lets it win over the dark surface', () => {
    const labels = (label_color: string, background: unknown) => importedText(undefined, background, undefined, { label_color });
    expect(labels('#B4B4B4', '#3E566D')).toEqual({ '--dv-axis-text': '#B4B4B4', '--dv-text': '#B4B4B4' });
    expect(labels('#FFFFFF', '#FAFAFA')).toEqual({});
    expect(labels('red', '#3E566D')).toEqual({});
  });

  it.each([['#3E566D', '#cbd5e1'], ['#F5F5F5', '']])('reads the labels of an imported chart on %s', async (background_color, color) => {
    const spec = { data_roles: {}, geometry: { height: 100, width: 100, x: 0, y: 0 }, kind: 'text_box', name: 'a', page: 'p', properties: { background_color }, title: 'Label' };
    const visual = await shown({ metadata: {}, schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [spec] } as unknown as RenderPlan, 'Label');
    expect(visual.style.getPropertyValue('--dv-axis-text')).toBe(color);
  });

  it('uses the top opaque shape under the text center in drawing order on a white page', async () => {
    const geometry = { height: 100, width: 100, x: 0, y: 0 };
    const spec = { data_roles: {}, kind: 'shape', page: 'p', properties: { background_color: 'transparent' } };
    const shape = (name: string, z_index: number, fill: string, width = 100, fill_opacity = 1) => ({
      ...spec, geometry: { ...geometry, width, z_index }, name, shape: { fill, fill_opacity, form: 'rectangle' },
    });
    const plan = {
      metadata: { pbi_backgrounds: true, page_backgrounds: { p: '#FFFFFF' } },
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals: [
        { ...spec, geometry: { ...geometry, z_index: 4 }, kind: 'text_box', name: 'label', title: 'Label' },
        shape('above', 5, '#FFFFFF'), shape('dark', 1, '#112233'), shape('base', 0, '#FFFFFF'),
        shape('partial', 2, '#FFFFFF', 20), shape('tint', 3, '#FFFFFF', 100, 0.25),
      ],
    };
    const payload = { plan, results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {} } };
    const fetchImpl = async () => ({ json: async () => payload, ok: true, status: 200, statusText: 'OK' });
    const { container, findByText } = render(<App endpoint="/api/versions/v1/runtime" fetchImpl={fetchImpl} />);
    await findByText('Label');
    expect(container.querySelector<HTMLElement>('.dv-canvas')!.style.background).toBe('rgb(255, 255, 255)');
    expect(container.querySelector<HTMLElement>('[data-visual="label"]')!.style.getPropertyValue('--dv-ink')).toBe('#f1f5f9');
  });

  it('paints transparent, tinted and dark Power BI backgrounds with readable ink over page backdrops', async () => {
    const spec = { data_roles: {}, geometry: { height: 100, width: 100, x: 0, y: 0 }, kind: 'kpi', page: 'dark' };
    const plan = {
      metadata: { pbi_backgrounds: true, page_backgrounds: { dark: '#222431' } },
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals: [
        { ...spec, name: 'clear', properties: { background_color: 'transparent' }, title: 'Clear' },
        { ...spec, name: 'tinted', properties: { background_color: '#E6E6E64D' }, title: 'Tinted' },
        { ...spec, name: 'coal', properties: { background_color: '#292929' }, title: 'Coal' },
        { ...spec, name: 'default', title: 'Default' },
      ],
    };
    const payload = { plan, results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {} } };
    const fetchImpl = async () => ({ json: async () => payload, ok: true, status: 200, statusText: 'OK' });
    const { container, findByText } = render(<App endpoint="/api/versions/v1/runtime" fetchImpl={fetchImpl} />);
    await findByText('Clear');
    const canvas = container.querySelector<HTMLElement>('.dv-canvas')!;
    expect(canvas.style.background).toBe('rgb(34, 36, 49)');
    const article = (name: string) => container.querySelector<HTMLElement>(`[data-visual="${name}"]`)!;
    expect(article('clear').dataset.visualBg).toBe('transparent');
    expect(article('clear').style.backgroundColor).toBe('transparent');
    expect(article('clear').style.getPropertyValue('--dv-card-bg')).toBe('transparent');
    expect(article('clear').style.getPropertyValue('--dv-ink')).toBe('#f1f5f9');
    expect(article('tinted').dataset.visualBg).toBe('tinted');
    expect(article('tinted').style.getPropertyValue('--dv-card-bg')).toBe('transparent');
    expect(article('coal').dataset.visualBg).toBe('solid');
    expect(article('coal').style.getPropertyValue('--dv-card-bg')).toBe('#292929');
    expect(article('coal').style.getPropertyValue('--dv-ink')).toBe('#f1f5f9');
    expect(article('default').dataset.visualBg).toBeUndefined();
    expect(article('default').style.getPropertyValue('--dv-ink')).toBe('');
  });

  it('round-trips transparent and tinted backgrounds through authoring without breaking the color picker', () => {
    const base = imported('bar', [['x_axis', 'Region'], ['y_axis', 'Sales']], { display_style: { background_color: 'transparent' } });
    base.style.background_color = 'transparent';
    const clear = visualFromIR(base);
    expect(clear.format_settings.background_color).toBe('transparent');
    expect(visualToIR(clear, base).properties.display_style).toEqual({ background_color: 'transparent' });
    const { view } = panel(clear);
    const picker = view.container.querySelector<HTMLInputElement>('input[type="color"][aria-label*="Fondo"], input[type="color"]')!;
    expect(picker.value).toMatch(/^#[0-9a-f]{6}$/);
    cleanup();
    const tinted = visualFromIR({ ...base, style: { ...base.style, background_color: '#E6E6E64D' } });
    expect(tinted.format_settings.background_color).toBe('#E6E6E64D');
  });
});

describe('legend of a layered chart', () => {
  it('names the measures of a layered chart by their caption', () => {
    const ref = `measure:${CALC}`;
    const [visual] = new RenderPlanInterpreter({ schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: { trend: { 'field:Region': ['Norte', 'Sur'], [ref]: [1, 2] } } }).interpret({
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals: [{
        custom_spec: { layers: [{ axis: 'left', mark: 'area', x_role: 'x_axis', y_role: 'y_axis' }], max_data_points: 100, schema_version: '2.0.0' },
        data_roles: { x_axis: 'field:Region', y_axis: ref }, kind: 'custom_visual', name: 'trend', role_labels: { [ref]: 'Margin' },
      }],
    });
    const { container } = render(<CustomVisual visual={visual} />);
    expect(container.textContent).toContain('Margin');
    expect(container.textContent).not.toContain('Calculation_');
  });
});

test('keeps the data of a sheet whose name ends in a space', () => {
  const [visual] = new RenderPlanInterpreter({ schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: { 'Heatmap ': { 'field:Region': ['Norte'] } } }).interpret({
    schema_version: RENDER_PLAN_SCHEMA_VERSION,
    visuals: [{ data_roles: { row: 'field:Region' }, kind: 'heatmap', name: 'Heatmap ' }],
  });
  expect(visual.roles.row.data).toEqual(['Norte']);
  expect(visual.title).toBe('Heatmap');
});
