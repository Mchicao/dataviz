import { cleanup, fireEvent, render, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { RenderPlanInterpreter } from '../src/runtime/interpreter';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../src/runtime/types';
import type { InterpretedVisual, QueryResults, RenderPlan, VisualSpec } from '../src/runtime/types';
import { CustomVisual } from '../src/visuals/custom/CustomVisual';
import { estimateActualCost, estimateStructuralCost, parseCustomVisualSpec, uniqueRolesForSpec } from '../src/visuals/custom/spec';
import { renderPlanForPresentation } from '../src/authoring/presentationPlan';
import { presentationFromIR, presentationToIR, visualFromIR, visualToIR } from '../src/authoring/presentationBridge';
import { createPresentation, getHeadVersion } from '../src/authoring/versioning';
import { createAuthoringDocument, createVisual } from '../src/authoring/seed';
import { validateCanonicalPresentationIR, validateCanonicalVisual } from '../src/authoring/types';
import { AgentPanel } from '../src/authoring/AgentPanel';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import type { AgentProposal, Document } from '../src/authoring/types';

afterEach(cleanup);

const combinedSpec = {
  layers: [
    { mark: 'bar', x_role: 'x_axis', y_role: 'y_axis' },
    { mark: 'line', x_role: 'x_axis', y_role: 'comparison_metric', show_points: true, color: '#f28e2b' },
  ],
  max_data_points: 1000,
  schema_version: '1.0.0',
};

const combinedRoles = {
  comparison_metric: 'measure:Profit',
  x_axis: 'field:Region',
  y_axis: 'measure:Sales',
};

const combinedResults: QueryResults = {
  'field:Region': ['Norte', 'Centro', 'Sur', 'Oriente'],
  'measure:Profit': [24, 31, 22, 44],
  'measure:Sales': [182, 224, 198, 276],
};

function interpretCustom(
  spec: unknown,
  dataRoles: Record<string, string>,
  results: QueryResults,
): InterpretedVisual {
  const specIn: VisualSpec = {
    custom_spec: spec as VisualSpec['custom_spec'],
    data_roles: dataRoles,
    kind: 'custom_visual',
    name: 'combo',
  };
  const plan: RenderPlan = { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [specIn] };
  const interpreter = new RenderPlanInterpreter({
    schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
    visuals: { combo: results },
  });
  const visual = interpreter.interpret(plan)[0];
  expect(visual.supported).toBe(true);
  return visual;
}

describe('CustomVisual — marcas superpuestas', () => {
  it('dibuja barras + línea + puntos de las capas con accesibilidad title/desc', () => {
    const visual = interpretCustom(combinedSpec, combinedRoles, combinedResults);
    const { container } = render(<CustomVisual visual={visual} />);

    const section = container.querySelector('section.dv-custom');
    expect(section).not.toBeNull();
    expect(section?.dataset.renderedMarkCount).toBe('9');
    expect(section?.dataset.sourceMarkCount).toBe('4');
    expect(section?.dataset.truncated).toBe('false');
    expect(container.querySelectorAll('rect.dv-bar')).toHaveLength(4);
    expect(container.querySelectorAll('polyline')).toHaveLength(1);
    expect(container.querySelectorAll('circle')).toHaveLength(4);
    expect(container.querySelector('svg[role="img"] title#dvc-combo-title')).not.toBeNull();
    expect(container.querySelector('desc#dvc-combo-desc')?.textContent).toContain('4 puntos');
    expect(container.querySelector('desc#dvc-combo-desc')?.textContent).toContain('comparison_metric');
  });

  it('muestra el aviso de límite y recorta los datos a max_data_points', () => {
    const limited = { ...combinedSpec, max_data_points: 2 };
    const visual = interpretCustom(limited, combinedRoles, combinedResults);
    const { container } = render(<CustomVisual visual={visual} />);

    expect(container.querySelector('.dv-custom-limit')?.textContent).toBe('Límite · 2 de 4 filas');
    expect(container.querySelector('section.dv-custom')?.dataset.truncated).toBe('true');
    expect(container.querySelectorAll('rect.dv-bar')).toHaveLength(2);
    expect(container.querySelector('desc')?.textContent).toContain('2 puntos de 4');
  });

  it('con spec ausente muestra un alert explícito en vez de renderizar', () => {
    const interpreter = new RenderPlanInterpreter({
      schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
      visuals: { combo: {} },
    });
    const visual = interpreter.interpret({
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals: [{ data_roles: combinedRoles, kind: 'custom_visual', name: 'combo' }],
    })[0];
    expect(visual.custom_spec).toBeUndefined();

    const { container } = render(<CustomVisual visual={visual} />);
    expect(container.querySelector('[role="alert"]')?.textContent).toContain('no es válida');
    expect(container.querySelector('svg')).toBeNull();
  });
});

describe('CustomVisual — presupuesto de render', () => {
  const bigRegions = Array.from({ length: 5001 }, (_, index) => `R${index}`);
  const bigSpec = {
    layers: [{ mark: 'area', x_role: 'x_axis', y_role: 'y_axis' }],
    max_data_points: 20000,
    schema_version: '1.0.0',
  };

  it('bloquea el render sobre el presupuesto con alert, estimación y botón literal', () => {
    const visual = interpretCustom(bigSpec, { x_axis: 'field:Region', y_axis: 'measure:Sales' }, {
      'field:Region': bigRegions,
      'measure:Sales': bigRegions.map(() => 10),
    });
    const { container, getByRole } = render(<CustomVisual visual={visual} />);

    const alert = container.querySelector('[role="alert"]');
    expect(alert).not.toBeNull();
    expect(alert?.dataset.costRenderUnits).toBe('5001');
    expect(alert?.textContent).toContain('5001 / 5000');
    expect(container.querySelector('svg')).toBeNull();
    expect(getByRole('button', { name: 'Renderizar de todas formas' }).textContent)
      .toBe('Renderizar de todas formas');
  });

  it('el click en el override renderiza sólo ese componente; un remount vuelve a bloquear', () => {
    const makeVisual = () => interpretCustom(bigSpec, { x_axis: 'field:Region', y_axis: 'measure:Sales' }, {
      'field:Region': bigRegions,
      'measure:Sales': bigRegions.map(() => 10),
    });

    const first = render(<CustomVisual visual={makeVisual()} />);
    fireEvent.click(first.getByRole('button', { name: 'Renderizar de todas formas' }));
    expect(first.container.querySelector('svg')).not.toBeNull();
    expect(first.container.querySelectorAll('polygon')).toHaveLength(1);
    expect(first.container.querySelectorAll('polyline')).toHaveLength(1);
    first.unmount();

    const second = render(<CustomVisual visual={makeVisual()} />);
    expect(second.container.querySelector('[role="alert"]')).not.toBeNull();
    expect(second.container.querySelector('svg')).toBeNull();
  });
});

describe('AgentPanel — aprobación de costo', () => {
  it('requiere confirmación explícita antes de aplicar una propuesta costosa', () => {
    const highCostSpec = parseCustomVisualSpec({
      layers: [{ mark: 'bar', x_role: 'x_axis', y_role: 'y_axis' }],
      max_data_points: 20000,
      schema_version: '1.0.0',
    });
    const visual = createVisual('custom_visual', 0, {
      custom_spec: highCostSpec,
      data_roles: { x_axis: 'field:Region', y_axis: 'measure:Sales' },
    });
    const proposal: AgentProposal = {
      base_version: 1,
      prompt: 'Crea un visual custom',
      proposal_id: 'high-cost',
      rationale: [],
      semantic_ops: [],
      summary: 'Visual custom propuesto.',
      visual_changes: [{ kind: 'added', visual_id: visual.id, after: visual }],
      visual_ops: [{ kind: 'add', visual_id: visual.id, payload: visual }],
      warnings: [],
    };
    const onApply = vi.fn();
    const renderPanel = (currentProposal: AgentProposal) => (
      <AgentPanel
        onApply={onApply}
        onCollapse={() => {}}
        onPlan={() => false}
        onReject={() => {}}
        proposal={currentProposal}
      />
    );
    const { getByLabelText, getByRole, rerender } = render(renderPanel(proposal));

    const apply = getByRole('button', { name: 'Aplicar propuesta' });
    expect((apply as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(getByLabelText('Permitir este visual de alto costo'));
    expect((apply as HTMLButtonElement).disabled).toBe(false);
    fireEvent.click(apply);
    expect(onApply).toHaveBeenCalledOnce();

    rerender(renderPanel({ ...proposal }));
    expect((getByRole('button', { name: 'Aplicar propuesta' }) as HTMLButtonElement).disabled)
      .toBe(true);
    expect((getByLabelText('Permitir este visual de alto costo') as HTMLInputElement).checked)
      .toBe(false);
  });
});

describe('custom_spec — transporte canónico', () => {
  it('round-trip presentationToIR/presentationFromIR preserva la spec en properties.custom_visual_spec', () => {
    const visual = createVisual('custom_visual', 0, {
      custom_spec: parseCustomVisualSpec(combinedSpec),
      data_roles: combinedRoles,
      id: 'custom-1',
      name: 'Combinado',
      title: 'Ventas y utilidad por región',
    });
    const source = createPresentation([visual]);
    const ir = presentationToIR(source, 'report-1');

    expect(ir.pages[0].visuals[0].intent).toBe('custom_visual');
    expect(ir.pages[0].visuals[0].properties.custom_visual_spec).toEqual(combinedSpec);
    expect(presentationFromIR(ir)).toEqual(source);
  });

  it('validateSafeProperties admite sólo la estructura anidada validada y mantiene el rechazo carrier', () => {
    expect(() => validateCanonicalVisual({
      bindings: [
        { binding_id: 'bx', field_name: 'Region', role: 'x_axis' },
        { binding_id: 'by', field_name: 'Sales', role: 'y_axis' },
        { binding_id: 'bc', field_name: 'Profit', role: 'comparison_metric' },
      ],
      intent: 'custom_visual',
      properties: { custom_visual_spec: combinedSpec },
      visual_id: 'v1',
    })).not.toThrow();
    expect(() => validateCanonicalVisual({
      intent: 'custom_visual',
      properties: { custom_visual_spec: { ...combinedSpec, max_data_points: 0 } },
      visual_id: 'v1',
    })).toThrow(/max_data_points/);
    expect(() => validateCanonicalVisual({
      intent: 'bar',
      properties: { custom_visual_spec: combinedSpec, sql: 'select 1' },
      visual_id: 'v1',
    })).toThrow(/forbidden carrier/);
  });

  it('acopla la spec al intent custom_visual (espejo de la coherencia canónica)', () => {
    expect(() => validateCanonicalVisual({
      intent: 'bar',
      properties: { custom_visual_spec: combinedSpec },
      visual_id: 'v1',
    })).toThrow(/only allowed on custom_visual intent/);
    expect(() => validateCanonicalVisual({ intent: 'custom_visual', visual_id: 'v1' }))
      .not.toThrow();
    expect(() => validateCanonicalVisual({
      bindings: [
        { binding_id: 'bx', field_name: 'Region', role: 'x_axis' },
      ],
      intent: 'custom_visual',
      properties: { custom_visual_spec: combinedSpec },
      visual_id: 'v1',
    })).toThrow(/missing binding role/);
  });

  it('un custom visual desde un IR remoto (MCP/servicio) renderiza con su spec', () => {
    const visual = createVisual('custom_visual', 0, {
      custom_spec: parseCustomVisualSpec(combinedSpec),
      data_roles: combinedRoles,
      id: 'remote-custom',
      name: 'Remoto',
      title: 'Combinado remoto',
    });
    const remoteIR = validateCanonicalPresentationIR({
      doc_id: 'remote-1',
      pages: [{
        page_id: 'canvas',
        name: 'Canvas',
        visuals: [visualToIR(visual)],
      }],
      schema_version: '1.0.0',
    });
    const presentation = presentationFromIR(remoteIR, 'canvas');
    expect(presentation.visuals[0].custom_spec).toEqual(combinedSpec);

    const plan = renderPlanForPresentation(presentation);
    expect(plan.visuals[0].custom_spec).toEqual(combinedSpec);

    const interpreter = new RenderPlanInterpreter({
      schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
      visuals: { Remoto: combinedResults },
    });
    const interpreted = interpreter.interpret(plan)[0];
    const { container } = render(<CustomVisual visual={interpreted} />);
    expect(container.querySelectorAll('rect.dv-bar')).toHaveLength(4);
  });

  it('una spec corrupta en el IR degrada a visual sin spec (nunca renderiza contenido inválido)', () => {
    const ir = presentationToIR(createPresentation([createVisual('custom_visual', 0, {
      custom_spec: parseCustomVisualSpec(combinedSpec),
      data_roles: combinedRoles,
      id: 'broken',
      name: 'Roto',
    })]), 'report-1');
    ir.pages[0].visuals[0].properties.custom_visual_spec = { schema_version: '0.0.1' };

    const presentation = presentationFromIR(ir);
    expect(presentation.visuals[0].custom_spec).toBeUndefined();
    expect(presentation.visuals[0].kind).toBe('custom_visual');
  });
});

const xy = { x_role: 'x_axis', y_role: 'y_axis' };
const v2 = { schema_version: '2.0.0', max_data_points: 10 };
const thresholds = [
  { mark: 'rect', y_min: -1, y_max: 2, label: 'Objetivo' },
  { mark: 'rule', value: 0, label: 'Cero' },
];
const seriesRoles = { ...combinedRoles, series: 'field:Team' };

const arc = { mark: 'arc', theta_role: 'y_axis', color_role: 'x_axis' };

describe('CustomVisual — capas polares v2', () => {
  it('preserva las opciones sin agregar ejes, cuenta theta una vez y cobra etiquetas por fila', () => {
    const raw = { ...v2, axes: { left: { format: 'percent' } }, selection: { role: 'y_axis' }, layers: [
      arc, { ...arc, inner_radius: 0 }, { ...arc, inner_radius: 0.9, label_role: 'label', tooltip_role: 'tooltip' },
    ] };
    const spec = parseCustomVisualSpec(raw);
    expect(spec).toEqual(raw);
    expect(estimateStructuralCost(spec)).toMatchObject({ query_cells: 40, render_units: 40 });
    expect(estimateActualCost(spec, 0).render_units).toBe(0);
    expect(estimateActualCost(spec, 1251)).toMatchObject({ render_units: 5004, within_render_budget: false });
  });

  it('rechaza capas mixtas, versiones y canales incompatibles y radios inválidos', () => {
    expect(() => parseCustomVisualSpec({ ...combinedSpec, layers: [arc] })).toThrow();
    const bar = { ...xy, mark: 'bar' };
    for (const layers of [[arc, bar], [bar, arc], [arc, ...thresholds], Array.from({ length: 7 }, () => arc)]) {
      expect(() => parseCustomVisualSpec({ ...v2, layers })).toThrow();
    }
    for (const layer of [
      { mark: 'arc', theta_role: 'value' }, { mark: 'arc', color_role: 'row' },
      { ...arc, theta_role: 'theta' }, { ...arc, color_role: 'category' }, { ...arc, label_role: 'other' },
      { ...arc, tooltip_role: null }, { ...arc, color: 'red' }, { ...arc, axis: 'left' }, { ...arc, ...xy },
      { ...arc, show_points: false }, { ...arc, position: 'stack' }, { ...arc, series_role: 'series' },
      ...[null, false, '0.5', -0.01, 0.9001, Number.NaN, Infinity].map((inner_radius) => ({ ...arc, inner_radius })),
    ]) {
      expect(() => parseCustomVisualSpec({ ...v2, layers: [layer] })).toThrow();
    }
    expect(() => parseCustomVisualSpec({ ...v2, axes: { top: {} }, layers: [arc] })).toThrow();
  });

  it('omite pesos inválidos sin perder los índices, la leyenda, las etiquetas ni la selección', () => {
    const visual = interpretCustom({ ...v2, selection: { role: 'x_axis' }, palette: 'sequential',
      layers: [{ ...arc, label_role: 'series', tooltip_role: 'comparison_metric' }] }, seriesRoles, {
      'measure:Sales': [null, 1, 0, -1, Number.NaN, Infinity, 3], 'field:Region': ['X', 'Norte', 'X', 'X', 'X', 'X', 'Sur'],
      'field:Team': [null, 'A', null, null, null, null, 'B'], 'measure:Profit': [null, 42],
    });
    const onDataSelect = vi.fn();
    const { container, getAllByRole } = render(<CustomVisual visual={visual} onDataSelect={onDataSelect} />);
    const slices = getAllByRole('button');
    expect(slices).toHaveLength(2);
    expect(slices[0].querySelector('title')?.textContent).toMatch(/Norte.*1.*42/);
    expect(slices[0].getAttribute('fill')).toBe('#164b83');
    expect(slices[1].getAttribute('fill')).toBe('#2069a5');
    expect(container.querySelector('[aria-label="Capas"]')?.textContent).toBe('NorteSur');
    expect(container.querySelectorAll('[data-layer-mark="arc"] text')).toHaveLength(2);
    expect(container.querySelector('[data-axis]')).toBeNull();
    expect(container.querySelector('section')?.dataset.renderedMarkCount).toBe('4');
    fireEvent.click(slices[0]);
    for (const key of ['Enter', ' ', 'Escape']) {fireEvent.keyDown(slices[0], { key });}
    expect(onDataSelect).toHaveBeenCalledTimes(3);
    expect(onDataSelect).toHaveBeenCalledWith(visual, 'field:Region', 'Norte', 1);
  });

  it('cierra círculos completos y representa hasta seis anillos distintos sin desbordar la suma', () => {
    const chart = (layers: unknown[], values: number[]) => <CustomVisual visual={interpretCustom({ ...v2, layers },
      combinedRoles, { 'measure:Sales': values, 'field:Region': ['A', 'B'] })} />;
    const { container, rerender } = render(chart([arc], [1]));
    const paths = () => [...container.querySelectorAll('path')].map((p) => p.getAttribute('d') ?? '');
    expect(paths()[0].match(/A/g)).toHaveLength(2);
    rerender(chart([{ ...arc, inner_radius: 0.5, color: '#Aa00ff' }], [1]));
    expect(paths()[0].match(/A/g)).toHaveLength(4);
    expect(container.querySelector('path')?.getAttribute('fill')).toBe('#Aa00ff');
    rerender(chart(Array.from({ length: 6 }, () => arc), [Number.MAX_VALUE, Number.MAX_VALUE]));
    expect(new Set(paths()).size).toBe(12);
    expect(paths().join('')).not.toMatch(/NaN|Infinity/);
    rerender(chart([arc], [0, -2]));
    expect(container.querySelector('.dv-custom--empty')).toBeTruthy();
  });

  it('mantiene el color fijo en su propio anillo y recorta antes de calcular las proporciones', () => {
    const visual = interpretCustom({ ...v2, max_data_points: 2, layers: [
      { ...arc, theta_role: 'comparison_metric', color: '#012345' }, arc,
    ] }, combinedRoles, combinedResults);
    const { container } = render(<CustomVisual visual={visual} />);
    const slices = [...container.querySelectorAll('path')];
    expect(slices.map((p) => p.getAttribute('fill'))).toEqual(['#012345', '#012345', '#4e79a7', '#f28e2b']);
    expect(slices[0].querySelector('title')?.textContent).toContain('Profit: 24');
    expect(slices[3].querySelector('title')?.textContent).toContain('Sales: 224');
    expect(container.querySelector('section')?.dataset.truncated).toBe('true');
  });
});

describe('CustomVisual — versiones y costo', () => {
  it('normaliza los opcionales null de v1 y rechaza opciones de v2', () => {
    const bar = { ...xy, mark: 'bar' };
    expect(parseCustomVisualSpec({ ...combinedSpec, layers: [{ ...bar, color: null, show_points: null }] }).layers).toEqual([bar]);
    expect(() => parseCustomVisualSpec({ ...combinedSpec, axes: {} })).toThrow();
    expect(() => parseCustomVisualSpec({ ...combinedSpec, layers: thresholds })).toThrow();
  });

  it('cuenta cada rol una vez y cobra las constantes incluso sin filas', () => {
    const spec = parseCustomVisualSpec({ ...v2, layers: [
      ...thresholds,
      { ...xy, mark: 'rect', y2_role: 'comparison_metric' },
      { ...xy, mark: 'area', series_role: 'series', color_role: 'color', size_role: 'size',
        tooltip_role: 'tooltip', label_role: 'label', show_points: true },
    ], selection: { role: 'tooltip' } });
    expect(spec.layers[0]).toEqual({ ...thresholds[0], axis: 'left' });
    expect(uniqueRolesForSpec(spec).sort()).toEqual(['color', 'comparison_metric', 'label', 'series', 'size', 'tooltip', 'x_axis', 'y_axis']);
    expect(estimateStructuralCost(spec)).toMatchObject({ query_cells: 80, render_units: 42 });
    expect(estimateActualCost(spec, 3)).toMatchObject({ query_cells: 24, render_units: 14 });
    expect(estimateActualCost(spec, 0).render_units).toBe(2);
  });

  it('rechaza combinaciones y valores fuera del contrato', () => {
    const bar = { ...xy, mark: 'bar' };
    for (const layer of [
      { ...bar, axis: null }, { ...bar, color: null }, { ...bar, series_role: 'category' },
      { ...bar, position: 'dodge' }, { ...bar, show_points: false }, { ...bar, color: '#abc' },
      { ...bar, mark: 'line', show_points: null }, { ...bar, mark: 'text', position: 'stack' },
      { ...xy, mark: 'rect' }, { ...xy, mark: 'rule', value: 1 },
      { mark: 'rect', y_min: 3, y_max: 2 }, { mark: 'rule', value: Infinity },
      { mark: 'rule', value: 1, label: 'fetch(url)' }, { mark: 'rule', value: 1, label: 'a\nb' },
    ]) {
      expect(() => parseCustomVisualSpec({ ...v2, layers: [layer] })).toThrow();
    }
    for (const options of [
      { selection: { role: 'color' } }, { selection: { role: 'x_axis', extra: true } },
      { palette: 'custom' }, { axes: { top: {} } }, { axes: { left: { format: 'raw' } } },
      ...[' ', 'A'.repeat(81), '<a>', 'select sales', 'site.com'].map((title) => ({ axes: { right: { title } } })),
    ]) {
      expect(() => parseCustomVisualSpec({ ...v2, layers: [bar], ...options })).toThrow();
    }
  });

  it('conserva los roles del MCP sin metadatos del editor y valida los secundarios', () => {
    const raw = visualToIR(createVisual('custom_visual', 0, { data_roles: { ...seriesRoles, value: 'field:Amount' } }));
    raw.properties = { custom_visual_spec: { ...v2, layers: [
      ...thresholds, { ...xy, mark: 'rect', y2_role: 'comparison_metric', series_role: 'series' },
      { mark: 'rule', y_role: 'value' },
    ] } };
    validateCanonicalVisual(raw);
    const restored = visualFromIR(raw);
    expect(restored.data_roles).toEqual({ x_axis: 'field:Region', y_axis: 'field:Sales',
      comparison_metric: 'field:Profit', series: 'field:Team', value: 'field:Amount' });
    expect(visualToIR(restored).bindings.map((binding) => binding.role)).toEqual(raw.bindings.map((binding) => binding.role));
    expect(() => validateCanonicalVisual({ ...raw, bindings: raw.bindings.filter((binding) => binding.role !== 'series') })).toThrow(/missing binding role.*series/);
  });
});

describe('CustomVisual — geometría e interacción', () => {
  it('omite nulos en v1 y corta líneas y áreas sin inventar ceros', () => {
    const spec = { ...combinedSpec, layers: ['bar', 'point', 'line', 'area'].map((mark) => ({ ...xy, mark })) };
    const visual = interpretCustom(spec, combinedRoles, { 'field:Region': ['A', 'B', 'C', 'D', 'E'], 'measure:Sales': [1, 2, null, 3, 4] });
    const { container } = render(<CustomVisual visual={visual} />);
    expect(container.querySelectorAll('.dv-bar')).toHaveLength(4);
    expect(container.querySelectorAll('circle')).toHaveLength(4);
    expect(container.querySelectorAll('polyline')).toHaveLength(4);
    expect(container.querySelectorAll('polygon')).toHaveLength(2);
    for (const line of container.querySelectorAll('polyline')) {
      expect(line.getAttribute('points')?.split(' ')).toHaveLength(2);
    }
  });

  it('separa escalas, intervalos, umbrales, etiquetas y reglas por categoría', () => {
    const visual = interpretCustom({ ...v2, axes: {
      left: { format: 'currency', title: 'Ventas' }, right: { format: 'percent', title: 'Margen' },
    }, layers: [
      ...thresholds, { ...xy, mark: 'rect', y2_role: 'comparison_metric' },
      { ...xy, mark: 'text', label_role: 'series' }, { ...xy, mark: 'rule', label: 'Meta' },
      { ...xy, mark: 'line', axis: 'right', y_role: 'comparison_metric', show_points: true },
    ] }, seriesRoles, { 'field:Region': ['A', 'B', 'C'], 'measure:Sales': [100, null, 50],
      'measure:Profit': [1, 0.5, null], 'field:Team': ['Uno', 'Dos', 'Tres'] });
    const { container, getByText } = render(<CustomVisual visual={visual} />);
    for (const text of ['Ventas', 'Margen', '$100', '100%', 'Objetivo', 'Cero', 'Uno', 'Tres']) {
      expect(getByText(text)).toBeTruthy();
    }
    expect(container.querySelectorAll('[data-layer-mark="rect"] rect')).toHaveLength(2);
    expect(container.querySelectorAll('[data-layer-mark="text"] text')).toHaveLength(2);
    const rules = container.querySelectorAll('[data-layer-mark="rule"] line');
    expect(rules).toHaveLength(3);
    const span = (line: Element) => Number(line.getAttribute('x2')) - Number(line.getAttribute('x1'));
    expect(span(rules[0])).toBeCloseTo(3 * span(rules[1]));
    expect(Number(container.querySelector('circle')?.getAttribute('cy'))).toBeCloseTo(Number(rules[1].getAttribute('y1')));
  });

  it('apila por signo y agrupa o superpone por serie', () => {
    const makeVisual = (position: string) => interpretCustom({ ...v2, layers: [{ ...xy, mark: 'bar', series_role: 'series', position }] },
      seriesRoles, { 'field:Region': ['A', 'A', 'A', 'A'], 'measure:Sales': [4, -2, 6, -3], 'field:Team': ['a', 'b', 'c', 'd'] });
    const { container, rerender } = render(<CustomVisual visual={makeVisual('stack')} />);
    const bars = () => [...container.querySelectorAll('.dv-bar')].map((bar) => ({
      x: Number(bar.getAttribute('x')), y: Number(bar.getAttribute('y')), h: Number(bar.getAttribute('height')),
    }));
    const [a, b, c, d] = bars();
    expect(a.y + a.h).toBeCloseTo(b.y);
    expect(c.y + c.h).toBeCloseTo(a.y);
    expect(b.y + b.h).toBeCloseTo(d.y);
    expect(a.h).toBeCloseTo(2 * b.h);
    expect(new Set(bars().map((bar) => bar.x)).size).toBe(1);
    rerender(<CustomVisual visual={makeVisual('group')} />);
    expect(new Set(bars().map((bar) => bar.x)).size).toBe(4);
    rerender(<CustomVisual visual={makeVisual('overlay')} />);
    expect(bars()[0].y + bars()[0].h).toBeCloseTo(bars()[2].y + bars()[2].h);
    expect(new Set(bars().map((bar) => bar.x)).size).toBe(1);
  });

  it('usa el campo y el índice originales al seleccionar con clic, Enter y espacio', () => {
    const visual = interpretCustom({ ...v2, selection: { role: 'x_axis' }, palette: 'diverging',
      layers: [...thresholds, { ...xy, mark: 'point', color_role: 'series', size_role: 'comparison_metric', tooltip_role: 'series' }] },
    seriesRoles, { ...combinedResults, 'field:Team': ['A', 'B', 'A', 'B'], 'measure:Sales': [null, 7, 9, 4] });
    const onDataSelect = vi.fn();
    const { getAllByRole } = render(<CustomVisual visual={visual} onDataSelect={onDataSelect} />);
    const marks = getAllByRole('button');
    expect(marks).toHaveLength(3);
    expect(marks[0].tabIndex).toBe(0);
    expect(marks[0].getAttribute('fill')).not.toBe(marks[1].getAttribute('fill'));
    expect(Number(marks[0].getAttribute('r'))).toBeGreaterThan(Number(marks[1].getAttribute('r')));
    fireEvent.click(marks[0]);
    for (const key of ['Enter', ' ', 'Escape']) {fireEvent.keyDown(marks[0], { key });}
    expect(onDataSelect).toHaveBeenCalledTimes(3);
    expect(onDataSelect).toHaveBeenCalledWith(visual, 'field:Region', 'Centro', 1);
  });

  it('apila áreas por serie y conserva los colores de la leyenda al superponer una línea fija', () => {
    const visual = interpretCustom({ ...v2, palette: 'sequential', layers: [
      { ...xy, mark: 'area', position: 'stack', series_role: 'series', show_points: true },
      { ...xy, mark: 'line', series_role: 'series', color: '#654321' },
    ] }, seriesRoles, {
      'field:Region': ['A', 'A', 'B', 'B'], 'measure:Sales': [1, 3, 4, 2], 'field:Team': ['a', 'b', 'a', 'b'],
    });
    const { container } = render(<CustomVisual visual={visual} />);
    const areas = [...container.querySelectorAll('polygon')];
    const lines = [...container.querySelectorAll('polyline')];
    expect(areas).toHaveLength(2);
    expect(lines).toHaveLength(4);
    expect(container.querySelectorAll('circle')).toHaveLength(4);
    expect(areas[1].getAttribute('points')?.split(' ').slice(2).reverse()).toEqual(lines[0].getAttribute('points')?.split(' '));
    expect(lines[2].getAttribute('stroke')).toBe('#654321');
    const keys = [...container.querySelectorAll('[aria-label="Capas"] rect')];
    expect(keys.slice(0, 2).map((key) => key.getAttribute('fill'))).toEqual(areas.map((area) => area.getAttribute('fill')));
  });

  it('representa constantes sin datos y formatea miles', () => {
    const visual = interpretCustom({ ...v2, axes: { left: { format: 'compact' } },
      layers: [{ mark: 'rule', value: 10000 }, thresholds[0]] }, {}, {});
    const { container, getByText } = render(<CustomVisual visual={visual} />);
    expect(getByText('10K')).toBeTruthy();
    expect(container.querySelector('section')?.dataset.costRenderUnits).toBe('2');
    expect(container.querySelector('section')?.dataset.costQueryCells).toBe('0');
  });

  it('bloquea por celdas aunque el número de marcas sea bajo', () => {
    const visual = interpretCustom({ ...v2, max_data_points: 4001, layers: [
      { ...xy, mark: 'point', series_role: 'series', color_role: 'color', size_role: 'size' },
    ] }, { ...seriesRoles, color: 'field:Color', size: 'field:Size' }, { 'field:Size': Array.from({ length: 4001 }, () => 5) });
    const { container, getByRole } = render(<CustomVisual visual={visual} />);
    expect(getByRole('alert').dataset.costRenderUnits).toBe('4001');
    expect(getByRole('alert').dataset.costQueryCells).toBe('20005');
    expect(container.querySelector('svg')).toBeNull();
  });

  it('vuelve a pedir permiso al cambiar las filas o el truncamiento', () => {
    const makeVisual = (count: number) => interpretCustom({ ...v2, max_data_points: 5001,
      layers: [...thresholds, { ...xy, mark: 'area' }] }, combinedRoles, { 'measure:Sales': Array.from({ length: count }, () => 3) });
    const { container, getByRole, rerender } = render(<CustomVisual visual={makeVisual(5000)} />);
    for (const count of [5001, 5002]) {
      fireEvent.click(getByRole('button', { name: 'Renderizar de todas formas' }));
      expect(container.querySelector('svg')).toBeTruthy();
      rerender(<CustomVisual visual={makeVisual(count)} />);
      expect(getByRole('alert').dataset.costRenderUnits).toBe('5003');
      expect(container.querySelector('svg')).toBeNull();
    }
  });
});


describe('CustomVisualEditor — edición manual v2 y deshacer', () => {
  it('convierte capas, edita canales polares y solo guarda radios válidos', async () => {
    const { x_axis, ...otherRoles } = seriesRoles;
    const visual = createVisual('custom_visual', 0, { data_roles: { ...otherRoles, category: x_axis }, title: 'Distribución',
      custom_spec: parseCustomVisualSpec({ ...v2, layers: [{ ...xy, mark: 'bar', position: 'stack' }] }) });
    let doc = createAuthoringDocument();
    const { findByLabelText, getByRole } = render(<VisualAuthoringEditor initialDocument={doc} initialVisuals={[visual]}
      onDocumentChange={(next) => { doc = next; }} />);
    fireEvent.click(getByRole('button', { name: /Editar Distribución/ }));
    const editor = within(await findByLabelText('Editor de capas personalizado'));
    const change = (label: string, value: string) => fireEvent.change(editor.getByLabelText(`${label} capa 1`), { target: { value } });
    const spec = () => getHeadVersion(doc).presentation.visuals[0].custom_spec;
    change('Marca', 'arc');
    expect(spec()?.layers).toEqual([arc]);
    const saved = getHeadVersion(doc).presentation.visuals[0];
    expect(saved.data_roles).toEqual(seriesRoles);
    expect(visualFromIR(validateCanonicalVisual(visualToIR(saved))).custom_spec).toEqual(spec());
    expect(editor.queryByLabelText('Eje capa 1')).toBeNull();
    expect(editor.queryByLabelText('Formato eje izquierdo')).toBeNull();
    change('Rol angular', 'comparison_metric');
    change('Rol de color', 'series');
    change('Rol de etiqueta', 'x_axis');
    change('Rol de tooltip', 'y_axis');
    change('Radio interior', '0.95');
    expect(editor.getByRole('alert').textContent).toContain('inner_radius');
    expect(spec()?.layers[0]).not.toHaveProperty('inner_radius');
    change('Radio interior', '0.6');
    expect(spec()?.layers[0]).toEqual({ mark: 'arc', theta_role: 'comparison_metric', color_role: 'series',
      label_role: 'x_axis', tooltip_role: 'y_axis', inner_radius: 0.6 });
    change('Rol de etiqueta', '');
    expect(spec()?.layers[0]).not.toHaveProperty('label_role');
    fireEvent.click(editor.getByRole('button', { name: 'Agregar capa' }));
    expect(spec()?.layers[1].mark).toBe('arc');
    expect(editor.queryByRole('alert')).toBeNull();
    change('Marca', 'line');
    expect(spec()?.layers[0]).toMatchObject({ mark: 'line', axis: 'left', x_role: 'series', y_role: 'comparison_metric' });
    expect(spec()?.layers[1].mark).toBe('line');
    change('Marca', 'arc');
    expect(spec()?.layers.map((layer) => layer.mark)).toEqual(['arc', 'arc']);
  });

  it('agrega, edita, valida, reordena, elimina capas y soporta deshacer en el estudio', async () => {
    const initialSpec = parseCustomVisualSpec({
      axes: { left: { format: 'currency' } },
      layers: [{ axis: 'left', mark: 'bar', x_role: 'x_axis', y_role: 'y_axis' }],
      max_data_points: 500,
      palette: 'categorical',
      schema_version: '2.0.0',
    });
    const customVisual = createVisual('custom_visual', 0, {
      custom_spec: initialSpec,
      data_roles: combinedRoles,
      id: 'cv-edit-1',
      name: 'Personalizado',
      title: 'Personalizado v2',
    });
    let latestDoc: Document = createAuthoringDocument();
    const { findByLabelText, getByRole } = render(
      <VisualAuthoringEditor
        initialDocument={latestDoc}
        initialVisuals={[customVisual]}
        onDocumentChange={(next) => { latestDoc = next; }}
      />,
    );

    fireEvent.click(getByRole('button', { name: /Editar Personalizado v2/ }));
    const editor = await findByLabelText('Editor de capas personalizado');
    expect(within(editor).getByLabelText('Estimación de costo').textContent).toContain('Render: 500 / 5000');

    fireEvent.click(within(editor).getByRole('button', { name: 'Agregar capa' }));
    expect(getHeadVersion(latestDoc).presentation.visuals[0].custom_spec?.layers).toHaveLength(2);
    expect(within(editor).getByLabelText('Estimación de costo').textContent).toContain('Render: 1000 / 5000');

    fireEvent.change(within(editor).getByLabelText('Posición capa 1'), { target: { value: 'stack' } });
    fireEvent.change(within(editor).getByLabelText('Color capa 1'), { target: { value: '#123456' } });
    fireEvent.click(within(editor).getByLabelText('Mostrar puntos capa 2'));
    fireEvent.change(within(editor).getByLabelText('Marca capa 2'), { target: { value: 'rect' } });
    fireEvent.change(within(editor).getByLabelText('Y mínimo capa 2'), { target: { value: '300' } });
    expect(within(editor).getByRole('alert').textContent).toContain('y_min');
    fireEvent.change(within(editor).getByLabelText('Y máximo capa 2'), { target: { value: '400' } });
    expect(within(editor).queryByRole('alert')).toBeNull();

    fireEvent.change(within(editor).getByLabelText('Marca capa 2'), { target: { value: 'rule' } });
    fireEvent.change(within(editor).getByLabelText('Valor constante capa 2'), { target: { value: '250' } });
    fireEvent.change(within(editor).getByLabelText('Paleta de colores'), { target: { value: 'diverging' } });
    fireEvent.change(within(editor).getByLabelText('Formato eje derecho'), { target: { value: 'percent' } });
    fireEvent.change(within(editor).getByLabelText('Rol de selección'), { target: { value: 'x_axis' } });

    const headSpec = getHeadVersion(latestDoc).presentation.visuals[0].custom_spec;
    expect(headSpec?.palette).toBe('diverging');
    expect(headSpec?.axes?.right?.format).toBe('percent');
    expect(headSpec?.selection).toEqual({ role: 'x_axis' });
    expect(headSpec?.layers[0]).toMatchObject({ color: '#123456', mark: 'bar', position: 'stack' });
    expect(headSpec?.layers[1]).toEqual({ axis: 'left', mark: 'rule', value: 250 });

    const versionBeforeInvalid = getHeadVersion(latestDoc).number;
    fireEvent.change(within(editor).getByLabelText('Máximo de puntos'), { target: { value: '0' } });
    expect(within(editor).getByRole('alert').textContent).toContain('max_data_points');
    expect(getHeadVersion(latestDoc).number).toBe(versionBeforeInvalid);

    fireEvent.change(within(editor).getByLabelText('Máximo de puntos'), { target: { value: '200' } });
    expect(within(editor).queryByRole('alert')).toBeNull();
    expect(getHeadVersion(latestDoc).presentation.visuals[0].custom_spec?.max_data_points).toBe(200);

    fireEvent.click(within(editor).getByRole('button', { name: 'Subir capa 2' }));
    expect(getHeadVersion(latestDoc).presentation.visuals[0].custom_spec?.layers[0]).toEqual({ axis: 'left', mark: 'rule', value: 250 });

    fireEvent.click(within(editor).getByRole('button', { name: 'Eliminar capa 1' }));
    expect(getHeadVersion(latestDoc).presentation.visuals[0].custom_spec?.layers).toHaveLength(1);

    fireEvent.click(getByRole('button', { name: /Deshacer|Undo/i }));
    expect(getHeadVersion(latestDoc).presentation.visuals[0].custom_spec?.layers).toHaveLength(2);
    fireEvent.click(getByRole('button', { name: /Editar Personalizado v2/ }));
    const restoredEditor = await findByLabelText('Editor de capas personalizado');
    expect(within(restoredEditor).getByText('2/6')).toBeTruthy();
  });

  it('preserves first and last axis labels when zero lies near an endpoint', () => {
    const lineSpec = {
      layers: [{ mark: 'line', x_role: 'x_axis', y_role: 'y_axis' }],
      max_data_points: 100,
      schema_version: '1.0.0',
    };
    const roles = { x_axis: 'field:Step', y_axis: 'measure:Delta' };

    const nearLow = interpretCustom(lineSpec, roles, {
      'field:Step': ['A', 'B'],
      'measure:Delta': [-1, 100],
    });
    const lowRender = render(<CustomVisual visual={nearLow} />);
    const lowTicks = [...lowRender.container.querySelectorAll('g[data-axis="left"] text')].map((el) => el.textContent);
    expect(lowTicks[0]).toBe('-1');
    expect(lowTicks.at(-1)).toBe('100');
    lowRender.unmount();

    const nearHigh = interpretCustom(lineSpec, roles, {
      'field:Step': ['A', 'B'],
      'measure:Delta': [-100, 1],
    });
    const highRender = render(<CustomVisual visual={nearHigh} />);
    const highTicks = [...highRender.container.querySelectorAll('g[data-axis="left"] text')].map((el) => el.textContent);
    expect(highTicks[0]).toBe('-100');
    expect(highTicks.at(-1)).toBe('1');
    highRender.unmount();

    const centered = interpretCustom(lineSpec, roles, {
      'field:Step': ['A', 'B'],
      'measure:Delta': [-40, 60],
    });
    const centeredRender = render(<CustomVisual visual={centered} />);
    const centeredTicks = [...centeredRender.container.querySelectorAll('g[data-axis="left"] text')].map((el) => el.textContent);
    expect(centeredTicks[0]).toBe('-40');
    expect(centeredTicks.at(-1)).toBe('60');
    expect(centeredTicks).toContain('0');
  });
});
