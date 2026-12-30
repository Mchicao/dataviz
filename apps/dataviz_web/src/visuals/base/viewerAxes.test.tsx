import { cleanup, render } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';

import { presentationFromIR, visualFromIR } from '../../authoring/presentationReader';
import { presentationToIR, updatePresentationIRFromSnapshot } from '../../authoring/presentationBridge';
import { RenderPlanInterpreter } from '../../runtime/interpreter';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../../runtime/types';
import type { InterpretedVisual, RenderPlan, RuntimeResults, Scalar } from '../../runtime/types';
import { CartesianVisual, reduceTemporalDensity } from './CartesianVisual';
import { ComboVisual } from './ComboVisual';
import { SmallMultiples } from './SmallMultiples';
import { CircleViewVisual } from '../extended/PlotVisuals';

afterEach(cleanup);

const visual = (kind: string, roles: Record<string, [string, Scalar[]]>, extra: Partial<InterpretedVisual> = {}): InterpretedVisual => ({
  geometry: { height: 320, width: 520 },
  kind,
  name: 'test',
  properties: {},
  roles: Object.fromEntries(Object.entries(roles).map(([name, [ref, data]]) => [name, { data, ref }])),
  supported: true,
  title: 'Test',
  ...extra,
});

const texts = (container: Element) => [...container.querySelectorAll('svg text')].map((node) => node.textContent ?? '');

describe('missing values', () => {
  it.each([
    ['zero', 1, 3, null],
    ['connect', 1, 2, null],
    ['break', 2, 2, null],
    ['count', 2, 2, '1 sin valor'],
  ] as const)('draws %s as Tableau does', (missing, lines, points, note) => {
    const chart = visual('line', {
      x_axis: ['field:Month', ['Jan', 'Feb', 'Mar']],
      y_axis: ['measure:Profit', [4, null, 6]],
    }, { look: { axis_ranges: { y_axis: { missing } } } });
    const { container } = render(<CartesianVisual variant="line" visual={chart} />);
    const drawn = [...container.querySelectorAll('polyline')].map((line) => (line.getAttribute('points') ?? '').split(' ').length);
    expect(drawn).toHaveLength(lines);
    expect(drawn.reduce((sum, count) => sum + count, 0)).toBe(points);
    expect(container.querySelector('.dv-density-note')?.textContent ?? null).toBe(note);
  });

  const dates = (count: number) => Array.from({ length: count }, (_, day) => new Date(Date.UTC(2000, 0, 1 + day)).toISOString().slice(0, 10));
  const titles = (container: Element, marks: string) => [...container.querySelectorAll(`${marks} title`)].map((node) => node.textContent ?? '');
  const look = (missing: 'count' | 'zero', role = 'y_axis') => ({ axis_ranges: { [role]: { missing } } });

  it.each(['line', 'bar', 'column', 'lollipop', 'scatter'] as const)('places a missing value at zero in a %s without calling it zero', (variant) => {
    const [category, value] = variant === 'bar' ? ['y_axis', 'x_axis'] : ['x_axis', 'y_axis'];
    const chart = visual(variant, {
      [category]: ['field:Month', ['Jan', 'Feb', 'Mar']],
      [value]: ['measure:Profit', [4, null, 0]],
    }, { look: look('zero', value) });
    const { container } = render(<CartesianVisual onDataSelect={() => {}} variant={variant} visual={chart} />);
    const shown = titles(container, variant === 'bar' || variant === 'column' ? '.dv-bar' : 'circle');
    expect(shown).toHaveLength(3);
    expect(shown[1]).toMatch(/^Feb.*sin valor$/);
    expect(shown[2]).toMatch(/^Mar.* 0$/);
  });

  it('labels a real zero but not a missing value', () => {
    const zeros = (values: Scalar[]) => {
      const chart = visual('line', {
        x_axis: ['field:Month', ['Jan', 'Feb', 'Mar']],
        y_axis: ['measure:Profit', values],
      }, { look: look('zero') });
      const { container } = render(<CartesianVisual variant="line" visual={chart} />);
      return texts(container).filter((text) => text === '0').length;
    };
    expect(zeros([4, 0, 6])).toBe(zeros([4, null, 6]) + 1);
  });

  it.each(['zero', 'count'] as const)('leaves rows without series or value out of %s', (missing) => {
    const chart = visual('line', {
      color: ['field:Region', ['East', 'West', null, 'East', 'West']],
      x_axis: ['field:Month', ['Jan', 'Jan', 'Feb', 'Mar', 'Mar']],
      y_axis: ['measure:Profit', [4, 5, null, 6, 7]],
    }, { look: look(missing) });
    const { container } = render(<CartesianVisual onDataSelect={() => {}} variant="line" visual={chart} />);
    expect(titles(container, 'circle')).toHaveLength(4);
    expect(container.querySelector('.dv-density-note')).toBeNull();
  });

  it('counts the missing values of a scatter without drawing them', () => {
    const chart = visual('scatter', {
      x_axis: ['measure:Time', [5, 6, 7]],
      y_axis: ['measure:Profit', [4, null, 6]],
    }, { look: look('count') });
    const { container } = render(<CartesianVisual variant="scatter" visual={chart} />);
    expect(container.querySelectorAll('circle')).toHaveLength(2);
    expect(container.querySelector('.dv-density-note')?.textContent).toBe('1 sin valor');
  });

  it('keeps the scale of a scatter when its axis only says how to draw missing values', () => {
    const places = (own: InterpretedVisual['look']) => {
      const chart = visual('scatter', {
        x_axis: ['measure:Time', [500, 600, 700]],
        y_axis: ['measure:Profit', [4, 5, 6]],
      }, { look: own });
      const { container } = render(<CartesianVisual variant="scatter" visual={chart} />);
      return [...container.querySelectorAll('circle')].map((mark) => mark.getAttribute('cx'));
    };
    const plain = places(undefined);
    expect(places(look('count', 'x_axis'))).toEqual(plain);
    expect(places({ axis_ranges: { x_axis: { include_zero: true } } })).not.toEqual(plain);
  });

  it('keeps the gaps and the count of a sampled line', () => {
    const days = dates(5200);
    const chart = visual('line', {
      x_axis: ['field:Day', days],
      y_axis: ['measure:Profit', days.map((_, day) => (day === 101 || day === 2001 ? null : day + 1))],
    }, { look: look('count') });
    const { container } = render(<CartesianVisual variant="line" visual={chart} />);
    expect(container.querySelectorAll('polyline')).toHaveLength(3);
    expect(container.querySelector('.dv-density-note')?.textContent).toMatch(/^Muestra · .* · 2 sin valor$/);
  });

  it('keeps gaps between sampled marks within the point budget', () => {
    const points = dates(41).map((x, i) => ({ i, label: null, series: null, x, y: [3, 4, 39, 40].includes(i) ? null : i }));
    const kept = reduceTemporalDensity(points, 5, true).points;
    expect(kept.map(({ i }) => i)).toEqual([0, 10, 20, 30, 40]);
    expect(kept.filter(({ gapBefore }) => gapBefore).map(({ i }) => i)).toEqual([10, 40]);
    expect(reduceTemporalDensity(points, 5).points.some(({ gapBefore }) => gapBefore)).toBe(false);
  });
});

describe('fixed axis range', () => {
  const fixed = { end: 1200, start: 700 };
  const look = {
    axes: { value: { reversed: true } },
    axis_ranges: { comparison_metric: fixed, y_axis: fixed },
    reference_lines: [600, 700, 950, 1200, 1300].map((value) => ({ compute: 'constant' as const, value })),
  };
  const roles: Record<string, [string, Scalar[]]> = {
    x_axis: ['field:Month', ['Jan', 'Feb', 'Mar']],
    y_axis: ['measure:Pressure', [600, 950, 1400]],
  };

  it('clips crossing lines and keeps visible references on a reversed scale', () => {
    const { container } = render(<CartesianVisual variant="line" visual={visual('line', roles, { look })} />);
    expect(container.querySelector('polyline')?.closest('[clip-path]')?.getAttribute('clip-path')).toMatch(/^xywh.* view-box$/);
    const lines = [...container.querySelectorAll<SVGGElement>('[data-reference-line]')];
    expect(lines.map((line) => line.dataset.referenceLine)).toEqual(['700', '950', '1200']);
    const [start, middle, end] = lines.map((line) => Number(line.querySelector('line')?.getAttribute('y1')));
    expect(start).toBeLessThan(end);
    expect(middle).toBeCloseTo((start + end) / 2);
  });

  it('bounds reversed bars at both ends and suppresses off-scale labels', () => {
    const chart = visual('bar', {
      x_axis: roles.y_axis, y_axis: roles.x_axis,
    }, { look: { ...look, axis_ranges: { x_axis: fixed } } });
    const { container } = render(<CartesianVisual variant="bar" visual={chart} />);
    const bars = [...container.querySelectorAll('rect.dv-bar')];
    const widths = bars.map((bar) => Number(bar.getAttribute('width')));
    expect(widths[0]).toBe(0);
    expect(widths[1]).toBeCloseTo(widths[2] / 2);
    expect(Number(bars[2].getAttribute('x'))).toBeLessThan(Number(bars[1].getAttribute('x')));
    expect(texts(container)).not.toContain('1,400');
  });

  it('clips scatter marks along both axes', () => {
    const chart = visual('scatter', { ...roles, x_axis: ['measure:Time', [0, 1, 2]] }, {
      look: { ...look, axis_ranges: { ...look.axis_ranges, x_axis: { end: 1.5, start: 0.5 } } },
    });
    const { container } = render(<CartesianVisual variant="scatter" visual={chart} />);
    expect(container.querySelector('circle')?.closest('[clip-path]')).toBeTruthy();
    expect(container.querySelectorAll('[data-reference-line]')).toHaveLength(3);
  });

  it('clips combo bars and lines to the same reversed range', () => {
    const chart = visual('combo', { ...roles, comparison_metric: ['measure:Goal', [600, 900, 1500]] }, { look });
    const { container } = render(<ComboVisual visual={chart} />);
    const bars = [...container.querySelectorAll('rect.dv-bar')];
    expect(bars).toHaveLength(2);
    expect(container.querySelectorAll('[data-combo-line] circle')).toHaveLength(1);
    const lines = [...container.querySelectorAll('[data-reference-line] line')];
    expect(lines).toHaveLength(3);
    const [top, , bottom] = lines.map((line) => Number(line.getAttribute('y1')));
    expect(Number(bars[1].getAttribute('y'))).toBeCloseTo(top);
    expect(Number(bars[1].getAttribute('height'))).toBeCloseTo(bottom - top);
  });

  it('keeps the nonzero extent across small multiples', () => {
    const chart = visual('line', { ...roles, row: ['field:Group', ['A', 'B', 'B']] }, {
      look: { axis_ranges: { y_axis: { include_zero: false } } },
    });
    const { container } = render(<SmallMultiples chart={(props) => <CartesianVisual {...props} variant="line" />} visual={chart} />);
    const plots = [...container.querySelectorAll('svg')];
    expect(plots).toHaveLength(2);
    for (const plot of plots) {
      expect(texts(plot)).not.toContain('0');
      expect(texts(plot)).toContain('600');
    }
  });

  it('honors a fixed range on CircleViewVisual and clips marks outside it', () => {
    const chart = visual('circle_view', {
      value: ['measure:Pressure', [890, 0]],
      x_axis: ['field:Tank', ['Tank 1', 'Tank 2']],
    }, {
      look: { axis_ranges: { value: { end: 1200, start: 700 } } },
    });
    const { container } = render(<CircleViewVisual visual={chart} />);
    const shown = texts(container);
    expect(shown).toContain('700');
    expect(shown).toContain('1,200');
    expect(shown).not.toContain('0');
    const dots = container.querySelectorAll('circle.dv-circle-mark');
    expect(dots).toHaveLength(1);
    expect(dots[0]?.querySelector('title')?.textContent).toContain('890');
  });

  it('honors a fixed range on CartesianVisual line and bar charts', () => {
    const line = visual('line', {
      x_axis: ['field:Month', ['Jan', 'Feb', 'Mar']],
      y_axis: ['measure:Pressure', [850, 910, 980]],
    }, {
      look: { axis_ranges: { y_axis: { end: 1200, start: 700 } } },
      properties: { show_data_labels: false },
    });
    const shown = texts(render(<CartesianVisual variant="line" visual={line} />).container);
    expect(shown).toContain('700');
    expect(shown).toContain('1,200');
    expect(shown).not.toContain('0');

    const bar = visual('bar', {
      x_axis: ['measure:Pressure', [850, 1100]],
      y_axis: ['field:Tank', ['Tank 1', 'Tank 2']],
    }, {
      look: { axis_ranges: { x_axis: { end: 1200, start: 700 } } },
      properties: { show_data_labels: false },
    });
    const barView = render(<CartesianVisual variant="bar" visual={bar} />);
    const barTexts = texts(barView.container);
    expect(barTexts).toContain('800');
    expect(barTexts).toContain('1,200');
    expect(barTexts).not.toContain('0');
    const widths = [...barView.container.querySelectorAll('rect.dv-bar')].map((rect) => Number(rect.getAttribute('width')));
    expect(widths[1]).toBeGreaterThan(widths[0]);
  });
});

describe('shared axis vs separate panes', () => {
  const measures: Record<string, [string, Scalar[]]> = {
    x_axis: ['field:Order Date (month)', [1, 2, 3]],
    y_axis: ['measure:Sales', [600000, 480000, 950000]],
    y_axis_2: ['measure:Window Avg', [746000, 746000, 746000]],
    y_axis_3: ['measure:Total Avg', [950, 950, 950]],
  };

  it('draws measures with shared_axis on one axis without splitting into panes', () => {
    const { container } = render(
      <CartesianVisual
        variant="line"
        visual={visual('line', measures, { look: { shared_axis: ['y_axis', 'y_axis_2', 'y_axis_3'] } })}
      />,
    );
    expect(container.querySelector('[data-measure-panels]')).toBeNull();
    expect(container.querySelectorAll('svg')).toHaveLength(1);
    expect(container.querySelectorAll('svg polyline')).toHaveLength(3);
  });

  it('keeps measures without shared_axis in separate panes', () => {
    const { container } = render(<CartesianVisual variant="line" visual={visual('line', measures)} />);
    expect(container.querySelector<HTMLElement>('[data-measure-panels]')?.dataset.measurePanels).toBe('3');
    expect(container.querySelectorAll('svg')).toHaveLength(3);
  });

  it('groups only the shared subset when another measure has its own axis', () => {
    const { container } = render(
      <CartesianVisual
        variant="line"
        visual={visual('line', measures, { look: { shared_axis: ['y_axis_2', 'y_axis_3'] } })}
      />,
    );
    expect(container.querySelector<HTMLElement>('[data-measure-panels]')?.dataset.measurePanels).toBe('2');
    const svgs = [...container.querySelectorAll('svg')];
    expect(svgs).toHaveLength(2);
    expect(svgs[0]?.querySelectorAll('polyline')).toHaveLength(1);
    expect(svgs[1]?.querySelectorAll('polyline')).toHaveLength(2);
  });

  it('keeps measure panels separate when a field on the measure axis splits series', () => {
    const spark = visual('line', {
      x_axis: ['field:Quarter', ['2017-01-01', '2017-04-01', '2017-07-01']],
      y_axis: ['field:Category', ['Chairs', 'Chairs', 'Chairs', 'Tables', 'Tables', 'Tables']],
      y_axis_2: ['measure:Sales', [100, 120, 150, 80, 90, 70]],
      y_axis_3: ['measure:Last Sales', [null, null, 150, null, null, 70]],
    }, { look: { shared_axis: ['y_axis_2', 'y_axis_3'] } });
    const { container } = render(<CartesianVisual variant="line" visual={spark} />);
    expect(container.querySelector<HTMLElement>('[data-measure-panels]')?.dataset.measurePanels).toBe('2');
  });
});

describe('Tableau data label defaults', () => {
  const makePlan = (origin: string | undefined, properties?: RenderPlan['visuals'][number]['properties'], extraRoles: Record<string, string> = {}): RenderPlan => ({
    metadata: origin ? { source: { origin } } : undefined,
    schema_version: RENDER_PLAN_SCHEMA_VERSION,
    visuals: [{
      data_roles: { x_axis: 'field:Month', y_axis: 'measure:Sales', ...extraRoles },
      geometry: { height: 320, width: 520 },
      kind: 'line',
      name: 'v1',
      properties,
      title: 'Sales',
    }],
  });
  const data: RuntimeResults = {
    schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
    visuals: { v1: { 'field:Month': ['Jan', 'Feb', 'Mar'], 'measure:Sales': [120, 240, 180], 'field:Tag': ['A', 'B', 'C'] } },
  };

  it('hides data labels by default for Tableau reports without mark labels or label role', () => {
    const [interpreted] = new RenderPlanInterpreter(data).interpret(makePlan('tableau'));
    expect(interpreted.properties?.show_data_labels).toBe(false);
    const shown = texts(render(<CartesianVisual variant="line" visual={interpreted} />).container);
    expect(shown).not.toContain('$120');
    expect(shown).not.toContain('$240');
  });

  it('shows data labels for Tableau reports when explicitly enabled or bound to a label role', () => {
    const [explicit] = new RenderPlanInterpreter(data).interpret(makePlan('tableau', { show_data_labels: true }));
    expect(explicit.properties?.show_data_labels).toBe(true);
    expect(texts(render(<CartesianVisual variant="line" visual={explicit} />).container)).toContain('$240');

    const [labelled] = new RenderPlanInterpreter(data).interpret(makePlan('tableau', undefined, { label: 'field:Tag' }));
    expect(labelled.properties?.show_data_labels).toBeUndefined();
  });

  it('preserves default-on data labels for non-Tableau reports', () => {
    for (const origin of [undefined, 'power_bi']) {
      const [interpreted] = new RenderPlanInterpreter(data).interpret(makePlan(origin));
      expect(interpreted.properties?.show_data_labels).toBeUndefined();
      expect(texts(render(<CartesianVisual variant="line" visual={interpreted} />).container)).toContain('$240');
    }
  });

  it('defaults show_data_labels to false in presentationFromIR for Tableau and saves toggling it on', () => {
    const base = presentationToIR({
      canvas: { background_color: '#FFFFFF', height: 400, width: 600 },
      visuals: [{
        data_roles: { category: 'field:State', value: 'measure:Sales' },
        format_settings: { accent_color: '#2563EB', background_color: '#FFFFFF', show_category_labels: true, show_data_labels: true, show_title: true, text_color: '#111827' },
        geometry: { height: 300, width: 500, x: 0, y: 0 },
        id: 'bar1',
        kind: 'bar',
        name: 'bar1',
        title: 'Sales Per State',
      }],
    }, 'doc');
    base.metadata = { origin: 'tableau' };
    base.pages[0].visuals[0].properties = {};

    const snapshot = presentationFromIR(base);
    expect(snapshot.visuals[0].format_settings.show_data_labels).toBe(false);
    expect(visualFromIR(base.pages[0].visuals[0], false).format_settings.show_data_labels).toBe(true);

    const toggled = updatePresentationIRFromSnapshot(base, {
      ...snapshot,
      visuals: [{ ...snapshot.visuals[0], format_settings: { ...snapshot.visuals[0].format_settings, show_data_labels: true } }],
    }, 'doc');
    expect(toggled.pages[0].visuals[0].properties.display_style).toMatchObject({ show_data_labels: true });
    expect(presentationFromIR(toggled).visuals[0].format_settings.show_data_labels).toBe(true);
  });
});

describe('isolated and single non-blank points on line charts', () => {
  it('draws dots for multi-series lines where each series has a single non-blank point', () => {
    const sparkLast = visual('line', {
      series: ['field:Category', ['Chairs', 'Chairs', 'Chairs', 'Tables', 'Tables', 'Tables']],
      x_axis: ['field:Quarter', ['2017-01-01', '2017-04-01', '2017-07-01', '2017-01-01', '2017-04-01', '2017-07-01']],
      y_axis: ['measure:Last Sales', [null, null, 150, null, null, 70]],
    });
    const { container } = render(<CartesianVisual variant="line" visual={sparkLast} />);
    const dots = container.querySelectorAll('svg circle');
    expect(dots).toHaveLength(2);
    expect([...dots].map((dot) => dot.querySelector('title')?.textContent)).toEqual([
      expect.stringContaining('150'),
      expect.stringContaining('70'),
    ]);
  });

  it('draws a dot for an isolated point between blanks on a line series', () => {
    const isolated = visual('line', {
      x_axis: ['field:Quarter', ['Q1', 'Q2', 'Q3', 'Q4', 'Q5', 'Q6', 'Q7']],
      y_axis: ['measure:Sales', [10, 20, null, 50, null, 30, 40]],
    }, { properties: { show_data_labels: false } });
    const { container } = render(<CartesianVisual variant="line" visual={isolated} />);
    const dots = container.querySelectorAll('svg circle');
    expect(dots).toHaveLength(1);
    expect(dots[0]?.querySelector('title')?.textContent).toContain('50');
  });
});
