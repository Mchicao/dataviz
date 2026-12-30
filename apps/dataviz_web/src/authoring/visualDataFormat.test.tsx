import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { RenderPlan, VisualSpec } from '../runtime/types';
import { FORMAT_KINDS, IMPORTED_MEASURE_ROLES, SORT_KINDS, VisualDataFormat } from './VisualDataFormat';
import { VisualAuthoringEditor } from './VisualAuthoringEditor';
import { compileLocalRuntimePayload } from './localRuntime';
import { visualFromIR, visualToIR } from './presentationBridge';
import { renderPlanForPresentation } from './presentationPlan';
import { sampleResultsFor } from './samplePreview';
import { createAuthoringDocument, createSeedModel, createVisual } from './seed';
import { loadDraft } from './storage';
import type { CanonicalVisualPresentation, VisualLayoutSpec } from './types';
import { getHeadVersion } from './versioning';
import { renderPlan } from '../visuals/base/registry';

afterEach(() => {
  cleanup();
  window.localStorage.clear();
});

const canvas = { background_color: '#ffffff', height: 760, width: 1200 };
const MARK = '"~"#,##0.00';

function planOf(visual: VisualLayoutSpec): RenderPlan {
  return renderPlanForPresentation({ canvas, visuals: [visual] }, createSeedModel());
}

async function drawn(visual: VisualLayoutSpec, change: Partial<VisualSpec> = {}): Promise<string> {
  const plan = planOf(visual);
  const view = render(<>{renderPlan({ ...plan, visuals: [{ ...plan.visuals[0], ...change }] }, sampleResultsFor([visual], createSeedModel()))}</>);
  await waitFor(() => expect(view.container.querySelector('[aria-busy]')).toBeNull());
  const text = view.container.textContent ?? '';
  view.unmount();
  return text;
}

const named = (kind: string, roles = createVisual(kind, 0).data_roles): VisualLayoutSpec => {
  const visual = createVisual(kind, 0);
  return { ...visual, data_roles: roles, geometry: { ...visual.geometry, height: 500, width: 900 } };
};

const grid = { row: 'field:Region', column: 'field:Segment', value: 'measure:Sales' };
const ROLES: Record<string, Record<string, string>> = {
  combo: { category: 'field:Region', value: 'measure:Sales', comparison_metric: 'measure:Profit' },
  matrix: grid,
  sankey: grid,
  scatter: { x_axis: 'measure:Profit', value: 'measure:Sales', category: 'field:Region' },
  stacked_bar: { category: 'field:Region', value: 'measure:Sales', series: 'field:Segment' },
  stacked_column: { category: 'field:Region', value: 'measure:Sales', series: 'field:Segment' },
};

const nameOf = (ref: string) => ref.slice(ref.indexOf(':') + 1);

describe('number format of a visual', () => {
  it('renders imported narrative measures as local totals with their model formats', async () => {
    const roles = { value: 'measure:Sales', value_2: 'measure:Profit' };
    const base = visualToIR(named('text_box', roles));
    const paragraphs = [{ runs: [
      { text: 'Profit ' }, { measure_ref: roles.value_2, text: '…' },
      { text: ' on sales of ' }, { measure_ref: roles.value, text: '…' },
    ] }];
    const visual = visualFromIR({ ...base, properties: { paragraphs }, title: 'Profit … on sales of …' });
    expect(visual.data_roles).toEqual(roles);
    await expect(drawn(visual)).resolves.toBe('Profit 208,000 on sales of 1,430,000');
    const mixed = { ...named('text_box', { value: 'field:__inline_1', value_2: 'measure:Sales' }), title: 'Winner … on …' };
    expect(sampleResultsFor([mixed], createSeedModel()).visuals[mixed.name]).toEqual({ 'field:__inline_1': null, 'measure:Sales': 1_430_000 });
  });

  it.each([...FORMAT_KINDS])('draws the chosen format on a %s', async (kind) => {
    const visual = named(kind, ROLES[kind]);
    const measures = Object.entries(visual.data_roles).filter(([role, ref]) => /^(?:value|y_axis|comparison_metric)/.test(role) && ref.startsWith('measure:'));
    expect(measures.length).toBeGreaterThan(0);
    for (const [, ref] of measures) {
      await expect(drawn(visual)).resolves.not.toContain('~');
      await expect(drawn({ ...visual, number_formats: { [nameOf(ref)]: MARK } })).resolves.toContain('~');
      const compiled = measures.length === 1 ? { format_string: MARK } : { role_formats: { [ref]: MARK } };
      await expect(drawn(visual, compiled)).resolves.toContain('~');
    }
  });

  it.each(Object.entries(IMPORTED_MEASURE_ROLES))('offers and draws the format of an imported %s with its measure in %s', async (kind, [role, shownAs = role]) => {
    const dimension = role === 'x_axis' ? 'y_axis' : 'category';
    const visual = named(kind, { [dimension]: 'field:Region', [role]: 'measure:Profit' });
    await expect(drawn({ ...visual, number_formats: { Profit: MARK } })).resolves.toContain('~');
    const view = render(<VisualDataFormat formatOf={vi.fn()} isMetric={(name) => name === 'Profit'} labelOf={(name) => name} onChange={vi.fn()}
      selected={{ ...visual, data_roles: { [dimension]: 'field:Region', [shownAs]: 'measure:Profit' } }} />);
    expect(view.getByLabelText('Formato de Profit')).toBeTruthy();
  });
});

describe('order of a visual', () => {
  const totals = { Norte: 423_000, Centro: 533_000, Sur: 198_000, Oriente: 276_000 };
  const byValue = ['Centro', 'Norte', 'Oriente', 'Sur'];
  const byName = Object.keys(totals).sort();
  const orderIn = (text: string) => Object.keys(totals).sort((left, right) => text.lastIndexOf(left) - text.lastIndexOf(right));

  it.each([...SORT_KINDS])('draws a %s in the chosen order', async (kind) => {
    const visual = named(kind, { category: 'field:Region', value: 'measure:Sales' });
    const sorted = async (by: string, direction: 'asc' | 'desc') => orderIn(await drawn({ ...visual, sort: { by, direction } }));
    await expect(sorted('Sales', 'desc')).resolves.toEqual(byValue);
    await expect(sorted('Sales', 'asc')).resolves.toEqual([...byValue].reverse());
    await expect(sorted('Region', 'asc')).resolves.toEqual(byName);
    await expect(sorted('Region', 'desc')).resolves.toEqual([...byName].reverse());
  });
});

describe('format and order in the document', () => {
  const imported = (): CanonicalVisualPresentation => {
    const visual = visualToIR(named('bar', { category: 'field:Month', value: 'measure:Sales', series: 'field:Segment' }));
    const [month, sales, segment] = visual.bindings;
    return {
      ...visual,
      bindings: [
        { ...month, sort_order: 'desc' },
        { ...sales, aggregation: 'sum', format_string: '0.0,"K"' },
        { ...segment, sort_order: 'asc' },
      ],
      properties: { ...visual.properties, query_limit: 500, sort_by_columns: { [month.binding_id]: 'measure:Rank', [segment.binding_id]: 'SegmentOrder' } },
    };
  };

  it('shows the imported values and keeps them when something else changes', () => {
    const base = imported();
    const shown = visualFromIR(base);
    expect(shown.number_formats).toEqual({ Sales: '0.0,"K"' });
    expect(shown.sort).toEqual({ by: 'Rank', direction: 'desc' });
    const saved = visualToIR({ ...shown, title: 'Renamed' }, base);
    expect(saved.bindings).toEqual(base.bindings);
    expect(saved.properties).toMatchObject(base.properties);
  });

  it('changes only the format or the order that was chosen', () => {
    const base = imported();
    const shown = visualFromIR(base);
    const formatted = visualToIR({ ...shown, number_formats: { Sales: '0.0%' } }, base);
    expect(formatted.bindings).toEqual(base.bindings.map((binding) => (binding.field_name === 'Sales' ? { ...binding, format_string: '0.0%' } : binding)));
    const flipped = visualToIR({ ...shown, sort: { by: 'Rank', direction: 'asc' } }, base);
    expect(flipped.bindings.map((binding) => binding.sort_order)).toEqual(['asc', null, 'asc']);
    expect(flipped.properties).toMatchObject(base.properties);
    const chosen = visualToIR({ ...shown, sort: { by: 'Month', direction: 'asc' } }, base);
    expect(chosen.bindings.map((binding) => binding.sort_order)).toEqual(['asc', null, 'asc']);
    expect(chosen.properties.sort_by_columns).toEqual({ [base.bindings[2].binding_id]: 'SegmentOrder' });
    expect(chosen.properties.query_limit).toBe(500);
    expect(visualFromIR(chosen).sort).toEqual({ by: 'Month', direction: 'asc' });
    expect(visualToIR({ ...shown, sort: { by: 'Sales', direction: 'desc' } }, base).bindings.map((binding) => binding.sort_order)).toEqual([null, 'desc', 'asc']);
  });
});

describe('format and order controls', () => {
  it('changes the canvas, the draft and the local viewer', async () => {
    const key = 'format-and-order';
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey={key} />);
    const inspector = within(screen.getByRole('complementary', { name: 'Propiedades y modelo' }));
    fireEvent.click(inspector.getByRole('button', { name: 'Barras' }));
    const frame = () => screen.getByRole('button', { name: /Editar Ventas por región/ });
    fireEvent.click(frame());
    fireEvent.change(await inspector.findByLabelText('Formato de Sales'), { target: { value: '0.0%' } });
    fireEvent.change(inspector.getByLabelText('Ordenar por'), { target: { value: '["asc","Sales"]' } });
    const draft = loadDraft(window.localStorage, key)!;
    const [visual] = getHeadVersion(draft).presentation_ir.pages[0].visuals;
    const sales = visual.bindings.find((binding) => binding.field_name === 'Sales');
    expect(sales).toMatchObject({ format_string: '0.0%', sort_order: 'asc' });
    await waitFor(() => expect(frame().textContent).toContain('%'), { timeout: 1500 });
    const payload = compileLocalRuntimePayload(draft, undefined, null, sampleResultsFor);
    const view = render(<>{renderPlan(payload.plan, payload.results)}</>);
    await waitFor(() => expect(view.container.textContent).toContain('2026-02-01'), { timeout: 1500 });
    const text = view.container.textContent!;
    expect(text).toContain('%');
    expect(text.lastIndexOf('2026-03-01')).toBeLessThan(text.lastIndexOf('2026-02-01'));
  });

  const options = (planned: Partial<VisualSpec>, isPowerBi = false, selected = named('bar', { category: 'field:Region', value: 'field:Sales' })) => {
    const view = render(<VisualDataFormat formatOf={vi.fn()} isMetric={() => false} isPowerBi={isPowerBi} labelOf={(name) => name} onChange={vi.fn()}
      planned={{ kind: 'bar', name: 'bar', ...planned }} selected={selected} />);
    const found = [...view.container.querySelectorAll('option:first-child')].map((option) => option.textContent);
    view.unmount();
    return found;
  };
  const select = [{ alias: 'Region', expression: { kind: 'field_ref' } }, { alias: 'Sales', expression: { kind: 'agg' } }];

  it('shows the format and order that only the saved plan knows', () => {
    expect(options({ format_string: '$#,##0', query: { select, sort_by: [{}] } })).toEqual(['Automático · $#,##0', 'Orden original']);
    expect(options({ query: { select: [select[0]], sort_by: [] } })).toEqual(['Sin orden']);
  });

  it('offers no order when the order decides which rows are kept', () => {
    expect(options({ query: { limit: 10, select } })).toEqual(['Automático']);
    expect(options({ query: { limit: 500, select } }, true)).toHaveLength(2);
    expect(options({ query: null })).toEqual([]);
  });
});
