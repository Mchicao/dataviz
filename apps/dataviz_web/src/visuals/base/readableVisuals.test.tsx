import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { InterpretedVisual, RenderPlan } from '../../runtime/types';
import { MatrixVisual } from '../advanced/MatrixVisual';
import { PageTooltipOverlay } from '../advanced/PageTooltip';
import { renderPlan } from './registry';
import { TableVisual } from './TableVisual';
import { TextVisual } from './TextVisual';

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  document.documentElement.lang = '';
});

const visual = (kind: string, title: string, roles: InterpretedVisual['roles'] = {}): InterpretedVisual => ({ geometry: {}, kind, name: 'v', roles, supported: true, title });
const roles = { category: { data: ['A'], ref: 'field:Category' }, product: { data: ['B'], ref: 'field:Product' } };
const widths = (scroll: number, client: number) => {
  vi.spyOn(HTMLElement.prototype, 'scrollWidth', 'get').mockReturnValue(scroll);
  vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(client);
};

describe('tables wider than their space', () => {
  it.each([['es', 'Ver más columnas', 'Ver columnas anteriores'], ['en', 'Show more columns', 'Show previous columns']])('offers buttons to reach the hidden columns (%s)', (lang, more, back) => {
    document.documentElement.lang = lang;
    widths(500, 200);
    const { container } = render(<TableVisual visual={visual('table', 'Products', roles)} />);
    const frame = container.querySelector('figure');
    expect(frame?.tabIndex).toBe(0);
    expect(screen.getByRole('table', { name: 'Products' })).toBeTruthy();
    const state = () => [back, more].map((name) => screen.getByRole('button', { name }).getAttribute('aria-disabled'));
    expect(state()).toEqual(['true', 'false']);
    fireEvent.click(screen.getByRole('button', { name: more }));
    expect(frame?.scrollLeft).toBe(160);
    act(() => { if (frame) {frame.scrollLeft = 300; fireEvent.scroll(frame);} });
    expect(state()).toEqual(['false', 'true']);
  });

  it('adds nothing when every column fits, and serves matrices too', () => {
    const { unmount } = render(<TableVisual visual={visual('table', 'Products', roles)} />);
    expect(screen.queryByRole('button')).toBeNull();
    unmount();
    widths(500, 200);
    render(<MatrixVisual visual={visual('matrix', 'Pivot', { columns: roles.product, rows: roles.category, value: { data: [1], ref: 'measure:Sales' } })} />);
    expect(screen.getAllByRole('button')).toHaveLength(2);
  });
});

describe('text boxes with links', () => {
  it('places one verified measure in its styled run without replacing literal ellipses', () => {
    const ref = 'measure:Rate';
    const paragraphs = [{ runs: [{ text: '… Rate ' }, { text: '…', measure_ref: ref, bold: true }, { text: ' today' }] }];
    const note = (data: number | number[] | null | string, binding = ref) => ({
      ...visual('text_box', '… Rate … today', { value: { data, ref: binding } }),
      look: { paragraphs }, role_formats: { [ref]: '0%' },
    });
    const view = render(<TextVisual visual={note(0.25)} />);
    expect(view.container.textContent).toBe('… Rate 25% today');
    expect(screen.getByText('25%').style.fontWeight).toBe('700');
    for (const input of [note(null), note([1, 2]), note(10, 'measure:Other')]) {
      view.rerender(<TextVisual visual={input} />);
      expect(view.container.textContent).toBe('… Rate … today');
    }
    view.rerender(<TextVisual visual={note('https://example.com')} />);
    expect(view.container.textContent).toBe('… Rate https://example.com today');
    expect(screen.queryByRole('link')).toBeNull();
  });

  it('places multiple distinct measures by exact measure_ref regardless of role order with per-role formats and styles', () => {
    const paragraphs = [
      {
        align: 'center' as const,
        runs: [
          { font_size_pt: 12, text: '… Revenue ' },
          { bold: true, color: '#112233', font_family: 'Georgia', font_size_pt: 18, measure_ref: 'measure:Revenue', text: '…' },
          { font_size_pt: 12, text: ' (' },
          { italic: true, measure_ref: 'measure:Margin', text: '…' },
          { font_size_pt: 12, text: ')' },
        ],
      },
      {
        align: 'right' as const,
        runs: [
          { font_size_pt: 12, text: 'Orders ' },
          { measure_ref: 'measure:Orders', text: '…', underline: true },
          { font_size_pt: 12, text: ' · ' },
          { measure_ref: 'measure:Note', text: '…' },
          { font_size_pt: 12, text: ' · https://docs.example.com' },
        ],
      },
    ];
    const multi: InterpretedVisual = {
      ...visual('text_box', '… Revenue … (…)\nOrders … · … · https://docs.example.com', {
        value_3: { data: [42], ref: 'measure:Orders' },
        value_4: { data: ['https://data.example.com'], ref: 'measure:Note' },
        value_2: { data: [0.25], ref: 'measure:Margin' },
        value: { data: [1250], ref: 'measure:Revenue' },
      }),
      format_string: '$#,##0',
      look: { paragraphs },
      role_formats: { 'measure:Margin': '0%', 'measure:Revenue': '$#,##0' },
    };
    const { container } = render(<TextVisual visual={multi} />);
    expect(container.textContent).toBe('… Revenue $1,250 (25%)Orders 42 · https://data.example.com · https://docs.example.com');
    const revenue = screen.getByText('$1,250');
    expect([revenue.style.fontWeight, revenue.style.color, revenue.style.fontSize]).toEqual(['700', 'rgb(17, 34, 51)', '1.5em']);
    expect(revenue.style.fontFamily).toContain('Georgia');
    expect(revenue.parentElement?.style.textAlign).toBe('center');
    expect(screen.getByText('25%').style.fontStyle).toBe('italic');
    expect(screen.getByText('42').style.textDecoration).toBe('underline');
    expect(screen.getByText('42').parentElement?.style.textAlign).toBe('right');
    expect(screen.getAllByRole('link').map((link) => link.getAttribute('href'))).toEqual(['https://docs.example.com']);
    expect(container.querySelector('[data-link-only]')).toBeNull();
  });

  it('supports eight distinct measures and leaves blank scalars as placeholders without guessing', () => {
    const names = Array.from({ length: 8 }, (_, index) => `M${index + 1}`);
    const paragraphs = [{
      runs: names.flatMap((name, index) => [
        { text: `${index ? ' ' : ''}${name}:` },
        { bold: index % 2 === 0, measure_ref: `measure:${name}`, text: '…' },
      ]),
    }];
    const build = (values: (number | null | string)[]) => ({
      ...visual(
        'text_box',
        names.map((name) => `${name}:…`).join(' '),
        Object.fromEntries(names.map((name, index) => [
          index === 0 ? 'value' : `value_${index + 1}`,
          { data: [values[index]], ref: `measure:${name}` },
        ]).reverse()),
      ),
      look: { paragraphs },
      role_formats: { 'measure:M1': '$#,##0', 'measure:M8': '0.0%' },
    });
    const view = render(<TextVisual visual={build([0, 2, 3, 4, 5, 6, 7, 0.125])} />);
    expect(view.container.textContent).toBe('M1:$0 M2:2 M3:3 M4:4 M5:5 M6:6 M7:7 M8:12.5%');
    view.rerender(<TextVisual visual={build([10, null, '', 4, 5, 6, 7, 0.5])} />);
    expect(view.container.textContent).toBe('M1:$10 M2:… M3:… M4:4 M5:5 M6:6 M7:7 M8:50.0%');
  });

  it('fails closed on duplicate, missing, extra, non-measure, or non-scalar bindings', () => {
    const two = [{ runs: [{ text: 'A=' }, { measure_ref: 'measure:A', text: '…' }, { text: ' B=' }, { measure_ref: 'measure:B', text: '…' }] }];
    const duplicateSlots = [{ runs: [{ text: 'A=' }, { measure_ref: 'measure:A', text: '…' }, { text: ' B=' }, { measure_ref: 'measure:A', text: '…' }] }];
    const invalidSlot = (measure_ref: string) => [{ runs: [{ text: 'A=' }, { measure_ref, text: '…' }, { text: ' B=' }, { measure_ref: 'measure:B', text: '…' }] }];
    const cases: InterpretedVisual[] = [
      { ...visual('text_box', 'A=… B=…', { value: { data: [1], ref: 'measure:A' } }), look: { paragraphs: duplicateSlots } },
      { ...visual('text_box', 'A=… B=…', { value: { data: [1], ref: 'measure:A' }, value_2: { data: [2], ref: 'measure:A' } }), look: { paragraphs: duplicateSlots } },
      { ...visual('text_box', 'A=… B=…', { value: { data: [1], ref: 'measure:A' }, value_2: { data: [2], ref: 'measure:A' } }), look: { paragraphs: two } },
      { ...visual('text_box', 'A=… B=…', { value: { data: [1], ref: 'measure:A' } }), look: { paragraphs: two } },
      { ...visual('text_box', 'A=… B=…', { value: { data: [1], ref: 'measure:A' }, value_2: { data: [2], ref: 'measure:B' }, value_3: { data: [3], ref: 'measure:C' } }), look: { paragraphs: two } },
      { ...visual('text_box', 'A=… B=…', { value: { data: [1], ref: 'measure:A' }, value_2: { data: [2], ref: 'measure:Other' } }), look: { paragraphs: two } },
      { ...visual('text_box', 'A=… B=…', { value: { data: [1], ref: 'field:A' }, value_2: { data: [2], ref: 'measure:B' } }), look: { paragraphs: invalidSlot('field:A') } },
      { ...visual('text_box', 'A=… B=…', { value: { data: [1], ref: 'measure:' }, value_2: { data: [2], ref: 'measure:B' } }), look: { paragraphs: invalidSlot('measure:') } },
      { ...visual('text_box', 'A=… B=…', { value: { data: [1], ref: '' }, value_2: { data: [2], ref: 'measure:B' } }), look: { paragraphs: invalidSlot('') } },
      { ...visual('text_box', 'A=… B=…', { value: { data: [1], ref: 'measure:A' }, value_2: { data: [2, 3], ref: 'measure:B' } }), look: { paragraphs: two } },
      { ...visual('text_box', 'A=… B=…', { value: { data: [1], ref: 'measure:A' }, value_2: { data: undefined, ref: 'measure:B' } }), look: { paragraphs: two } },
      { ...visual('text_box', 'A=… B=…', { value: { data: [1], ref: 'measure:A' }, value_2: { data: [], ref: 'measure:B' } }), look: { paragraphs: two } },
      { ...visual('text_box', 'A=… B=…', { value: { data: [1], ref: 'measure:A' }, value_2: { data: [{ unrelated: 7 }], ref: 'measure:B' } }), look: { paragraphs: two } },
    ];
    for (const input of cases) {
      const { container, unmount } = render(<TextVisual visual={input} />);
      expect(container.textContent).toBe('A=… B=…');
      unmount();
    }
  });

  it('renders a compiled multi-measure text box plan through renderPlan with per-role formatting', () => {
    const plan: RenderPlan = {
      metadata: { origin: 'power_bi' },
      schema_version: '2.1.0',
      visuals: [{
        data_roles: { value: 'measure:Sales', value_2: 'measure:Margin' },
        kind: 'text_box',
        look: {
          paragraphs: [{
            runs: [
              { text: 'Sales ' },
              { bold: true, measure_ref: 'measure:Sales', text: '…' },
              { text: ' at ' },
              { italic: true, measure_ref: 'measure:Margin', text: '…' },
            ],
          }],
        },
        name: 'summary',
        role_formats: { 'measure:Margin': '0.0%', 'measure:Sales': '$#,##0' },
        title: 'Sales … at …',
      }],
    };
    const { container } = render(<>{renderPlan(plan, {
      schema_version: '2.0.0',
      visuals: { summary: { 'measure:Margin': ['0.185'], 'measure:Sales': ['2400'] } },
    })}</>);
    expect(container.textContent).toBe('Sales $2,400 at 18.5%');
    expect(screen.getByText('$2,400').style.fontWeight).toBe('700');
    expect(screen.getByText('18.5%').style.fontStyle).toBe('italic');
  });

  it('places ranked value_ref winners verbatim or formatted alongside plain measures', () => {
    const plan: RenderPlan = {
      metadata: { origin: 'power_bi' },
      schema_version: '2.1.0',
      visuals: [{
        data_roles: { value: 'field:__inline_1', value_2: 'field:__inline_2', value_3: 'measure:Total' },
        kind: 'text_box',
        look: {
          paragraphs: [{
            runs: [
              { bold: true, text: '…', value_ref: 'field:__inline_1' },
              { text: ' had the highest Close % for a manager at ' },
              { italic: true, text: '…', value_ref: 'field:__inline_2' },
              { text: ' out of ' },
              { measure_ref: 'measure:Total', text: '…' },
            ],
          }],
        },
        name: 'winner',
        query: {
          from_datasource: 'Sales',
          group_by: [],
          select: [
            { alias: '__inline_1', expression: { kind: 'modify', name: 'add_filter', children: [] } },
            { alias: '__inline_2', expression: { kind: 'modify', name: 'add_filter', children: [] } },
            { alias: 'Total', expression: { kind: 'measure_ref', name: 'Total' } },
          ],
        },
        role_formats: { 'field:__inline_2': '0.0%', 'measure:Total': '$#,##0' },
        title: '… had the highest Close % for a manager at … out of …',
      }],
    };
    const renderWith = (values: Record<string, string | number | null | (string | number | null)[]>) => render(<>{renderPlan(plan, {
      schema_version: '2.0.0',
      visuals: { winner: values },
    })}</>);
    const first = renderWith({ 'field:__inline_1': 'Peyton Davis', 'field:__inline_2': '0.692', 'measure:Total': '4500' });
    expect(first.container.textContent).toBe('Peyton Davis had the highest Close % for a manager at 69.2% out of $4,500');
    expect(screen.getByText('Peyton Davis').style.fontWeight).toBe('700');
    expect(screen.getByText('69.2%').style.fontStyle).toBe('italic');
    expect(first.container.innerHTML).not.toContain('__inline_');
    first.unmount();

    const leadingZero = renderWith({ 'field:__inline_1': '007', 'field:__inline_2': '6.92e-1', 'measure:Total': 100 });
    expect(leadingZero.container.textContent).toBe('007 had the highest Close % for a manager at 69.2% out of $100');
    leadingZero.unmount();

    const linkWinner = renderWith({ 'field:__inline_1': 'https://example.com', 'field:__inline_2': null, 'measure:Total': '' });
    expect(linkWinner.container.textContent).toBe('https://example.com had the highest Close % for a manager at … out of …');
    expect(screen.queryByRole('link')).toBeNull();
    linkWinner.unmount();

    const tooltip = render(<PageTooltipOverlay
      sourceSpec={plan.visuals[0]}
      state={{ isVisible: true, position: { x: 10, y: 10 }, sourceVisualId: 'winner', targetPageId: 'Details', tooltipId: 'tt_winner' }}
      targetResults={{ schema_version: '2.0.0', visuals: { winner: { 'field:__inline_1': 'Peyton Davis', 'measure:Total': 4500 } } }}
    />);
    expect(tooltip.container.textContent).not.toContain('__inline_');
    expect(tooltip.container.textContent).toContain('Total');
    tooltip.unmount();
  });

  it('fails closed atomically on invalid, ambiguous, or non-scalar value_ref bindings', () => {
    const pair = [{ runs: [{ text: '…', value_ref: 'field:__inline_1' }, { text: ' / ' }, { measure_ref: 'measure:B', text: '…' }] }];
    const withRun = (run: Record<string, unknown>) => [{ runs: [run as { text: string }, { text: ' / ' }, { measure_ref: 'measure:B', text: '…' }] }];
    const cases: InterpretedVisual[] = [
      { ...visual('text_box', '… / …', { value: { data: '007', ref: 'field:__inline_1' }, value_2: { data: 2, ref: 'measure:B' } }), look: { paragraphs: withRun({ measure_ref: 'measure:A', text: '…', value_ref: 'field:__inline_1' }) } },
      { ...visual('text_box', '… / …', { value: { data: '007', ref: 'field:Manager' }, value_2: { data: 2, ref: 'measure:B' } }), look: { paragraphs: withRun({ text: '…', value_ref: 'field:Manager' }) } },
      { ...visual('text_box', '… / …', { value: { data: '007', ref: 'field:__inline_0' }, value_2: { data: 2, ref: 'measure:B' } }), look: { paragraphs: withRun({ text: '…', value_ref: 'field:__inline_0' }) } },
      { ...visual('text_box', '… / …', { value: { data: '007', ref: 'field:__inline_9' }, value_2: { data: 2, ref: 'measure:B' } }), look: { paragraphs: withRun({ text: '…', value_ref: 'field:__inline_9' }) } },
      { ...visual('text_box', '… / …', { value: { data: '007', ref: 'field:__inline_1' }, value_2: { data: '008', ref: 'field:__inline_1' } }), look: { paragraphs: [{ runs: [{ text: '…', value_ref: 'field:__inline_1' }, { text: ' / ' }, { text: '…', value_ref: 'field:__inline_1' }] }] } },
      { ...visual('text_box', '… / …', { value: { data: ['A', 'B'], ref: 'field:__inline_1' }, value_2: { data: 2, ref: 'measure:B' } }), look: { paragraphs: pair } },
      { ...visual('text_box', '… / …', { value: { data: undefined, ref: 'field:__inline_1' }, value_2: { data: 2, ref: 'measure:B' } }), look: { paragraphs: pair } },
      { ...visual('text_box', '… / …', { value: { data: [], ref: 'field:__inline_1' }, value_2: { data: 2, ref: 'measure:B' } }), look: { paragraphs: pair } },
      { ...visual('text_box', '… / …', { value: { data: [{ unrelated: 'x' }], ref: 'field:__inline_1' }, value_2: { data: 2, ref: 'measure:B' } }), look: { paragraphs: pair } },
      { ...visual('text_box', '… / …', { value: { data: [['A']] as never, ref: 'field:__inline_1' }, value_2: { data: 2, ref: 'measure:B' } }), look: { paragraphs: pair } },
      { ...visual('text_box', '… / …', { value: { data: { status: 'data_unavailable' } as never, ref: 'field:__inline_1' }, value_2: { data: 2, ref: 'measure:B' } }), look: { paragraphs: pair } },
    ];
    for (const input of cases) {
      const { container, unmount } = render(<TextVisual visual={input} />);
      expect(container.textContent).toBe('… / …');
      unmount();
    }
  });

  it('opens a safe link and covers the text it repeats', () => {
    const { container } = render(<TextVisual visual={visual('text_box', 'www.example.com')} />);
    const link = screen.getByRole('link', { name: 'www.example.com' });
    expect([link.getAttribute('href'), link.getAttribute('rel'), link.getAttribute('target')]).toEqual(['https://www.example.com', 'noopener noreferrer', '_blank']);
    expect(container.querySelector('[data-link-only]')).not.toBeNull();
  });

  it('keeps the words around a link and never links other schemes', () => {
    const { container } = render(<TextVisual visual={visual('text_box', 'See https://example.com/a. Or javascript:alert(1)')} />);
    expect(screen.getAllByRole('link').map((link) => link.getAttribute('href'))).toEqual(['https://example.com/a']);
    expect(container.textContent).toBe('See https://example.com/a. Or javascript:alert(1)');
    expect(container.querySelector('[data-link-only]')).toBeNull();
  });
});

describe('visuals without data', () => {
  const note = (reason: string, diagnostic?: string) => {
    const plan = {
      metadata: { [diagnostic?.includes(' ') ? 'diagnostics' : 'query_issues']: diagnostic ? [{ kind: 'visual', name: 'other', reason: 'opaque expression' }, { kind: 'visual', name: 'v', reason: diagnostic }] : [] },
      schema_version: '2.1.0', visuals: [{ data_roles: {}, kind: 'bar', name: 'v', title: 'Sales' }],
    } as unknown as RenderPlan;
    const { container, unmount } = render(<>{renderPlan(plan, { schema_version: '2.0.0', visuals: { v: { reason, status: 'data_unavailable' } } } as never)}</>);
    const text = container.querySelector('[role="note"] p span')?.textContent;
    expect(container.querySelector('p')?.title).toBe(`Sales: ${text}`);
    unmount();
    return text;
  };

  it.each([
    ['query_unavailable', 'measure_influencer_target', 'Key influencers requires a column as its target. This visual uses a measure.', 'El análisis de influencias requiere una columna como objetivo. Este visual usa una medida.'],
    ['query_unavailable', 'unsupported_visual_filter', 'A filter on this visual could not be reproduced.', 'No se pudo reproducir un filtro de este visual.'],
    ['query_unavailable', 'unsupported_sort', 'Its original order could not be reproduced.', 'No se pudo reproducir su orden original.'],
    ['query_unavailable', 'unsupported_fields', 'It uses fields or calculations that could not be converted.', 'Usa campos o cálculos que no se pudieron convertir.'],
    ['query_unavailable', 'missing_relationship', 'The table relationships do not provide a supported join for this grouping.', 'No se pudo determinar cómo combinar las tablas para esta agrupación.'],
    ['query_unavailable', 'sheets that apply a quick table calculation to a value are not shown', 'It uses a quick table calculation that was not converted.', 'Usa un cálculo rápido de tabla que no se convirtió.'],
    ['query_unavailable', 'Executable query unavailable: visual query requires exactly one unambiguous entity', 'The tables it uses lack a single clear relationship.', 'Falta una relación única entre las tablas que usa.'],
    ['opaque_dax_execution_unavailable', undefined, 'It uses a DAX formula that was not converted.', 'Usa una fórmula DAX que no se convirtió.'],
    ['query_unavailable', 'something new with <internal> detail', 'The original query could not be converted.', 'No se pudo convertir la consulta original.'],
    ['query_execution_unavailable', undefined, 'The query failed.', 'La consulta falló.'],
    ['unheard_of', undefined, 'The results of this visual are missing.', 'Faltan los resultados de este visual.'],
  ])('says what is missing for %s / %s', (reason, diagnostic, english, spanish) => {
    document.documentElement.lang = 'en';
    expect(note(reason, diagnostic)).toBe(english);
    document.documentElement.lang = 'es';
    expect(note(reason, diagnostic)).toBe(spanish);
  });
});
