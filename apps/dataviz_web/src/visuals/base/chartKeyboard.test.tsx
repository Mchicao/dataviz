import { cleanup, createEvent, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import App from '../../app';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../../runtime/types';
import type { InterpretedVisual } from '../../runtime/types';
import { BoxPlotVisual } from './BoxPlotVisual';
import { BulletVisual } from './BulletVisual';
import { CartesianVisual } from './CartesianVisual';
import { CircularVisual } from './CircularVisual';
import { ComboVisual } from './ComboVisual';
import { FunnelVisual } from './FunnelVisual';
import { GanttVisual } from './GanttVisual';
import { HeatmapVisual } from './HeatmapVisual';
import { HistogramVisual } from './HistogramVisual';
import { PackedBubblesVisual } from './PackedBubblesVisual';
import { ParetoVisual } from './ParetoVisual';
import { RowCards } from './RowCards';
import { TreemapVisual } from './TreemapVisual';
import { MapVisualAdvanced } from '../advanced/MapVisualAdvanced';
import { CustomVisual } from '../custom/CustomVisual';
import { SankeyVisual, SunburstVisual } from '../extended/FlowVisuals';
import { CircleViewVisual, DensityVisual, PolygonVisual } from '../extended/PlotVisuals';
import { MultiRowCardVisual, RadarVisual, WordCloudVisual } from '../extended/RadialAndTextVisuals';

beforeEach(() => {
  document.documentElement.lang = 'en';
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const tabStops = (container: HTMLElement) => [...container.querySelectorAll<Element>('[role="button"][tabindex="0"]')];
const allMarks = (container: HTMLElement) => [...container.querySelectorAll<Element>('[data-dv-mark]')];

function key(target: Element, name: string) {
  const event = createEvent.keyDown(target, { bubbles: true, cancelable: true, key: name });
  fireEvent(target, event);
  return event;
}

function focusMark(mark: Element) {
  (mark as HTMLElement).focus();
  fireEvent.focusIn(mark);
}

const barVisual = (categories = ['East', 'North', 'South', 'West'], values = [40, 30, 20, 10]): InterpretedVisual => ({
  geometry: {},
  kind: 'column',
  name: 'sales_by_region',
  roles: {
    category: { data: categories, ref: 'field:Region' },
    value: { data: values, ref: 'measure:Sales' },
  },
  supported: true,
  title: 'Sales by Region',
});

const stackedVisual = (kind: 'stacked_column' | 'stacked_bar' | 'line' | 'stacked_area' | 'ribbon'): InterpretedVisual => ({
  geometry: {},
  kind,
  name: `${kind}_chart`,
  roles: {
    category: { data: ['Q1', 'Q1', 'Q2', 'Q2', 'Q3', 'Q3'], ref: 'field:Quarter' },
    series: { data: ['A', 'B', 'A', 'B', 'A', 'B'], ref: 'field:Group' },
    value: { data: [10, 20, 30, 40, 50, 60], ref: 'measure:Sales' },
  },
  supported: true,
  title: 'Quarterly Sales',
});

const state = (west: number, south: number, east: number, north: number) => ({
  b: [west, south, east, north] as [number, number, number, number],
  d: `M${west},${-south} L${east},${-south} L${east},${-north} Z`,
  l: 'us_state' as const,
});

const MAP_ATLAS = {
  regions: {
    'US-AK': state(-179, 51, -130, 71),
    'US-CA': state(-124, 32, -114, 42),
    'US-FL': state(-87, 25, -80, 31),
    'US-HI': state(-160, 19, -155, 22),
  },
};

describe('chart roving tabindex and arrow navigation', () => {
  it('uses one tab stop per chart, navigates with arrows/Home/End without scrolling, selects with Enter/Space, and preserves Escape', () => {
    const onSelect = vi.fn();
    const onEscape = vi.fn();
    const { container } = render(
      <div onKeyDown={(event) => { if (event.key === 'Escape' && !event.defaultPrevented) {onEscape();} }}>
        <CartesianVisual onDataSelect={onSelect} variant="column" visual={barVisual()} />
        <button type="button">After chart</button>
      </div>,
    );

    const marks = allMarks(container);
    expect(marks).toHaveLength(4);
    expect(tabStops(container)).toEqual([marks[0]]);
    expect(marks.slice(1).every((mark) => mark.getAttribute('tabindex') === '-1')).toBe(true);

    const group = screen.getByRole('group', { name: 'Sales by Region' });
    const descIds = (group.getAttribute('aria-describedby') ?? '').split(/\s+/).filter(Boolean);
    const descText = descIds.map((id) => document.getElementById(id)?.textContent ?? '').join(' ');
    expect(descText).toContain('arrow keys');

    expect(marks[0].getAttribute('aria-label')).toBe('Select East');

    focusMark(marks[0]);
    expect(document.activeElement).toBe(marks[0]);

    const right = key(marks[0], 'ArrowRight');
    expect(right.defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(marks[1]);
    expect(tabStops(container)).toEqual([marks[1]]);

    const down = key(marks[1], 'ArrowDown');
    expect(down.defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(marks[2]);

    const left = key(marks[2], 'ArrowLeft');
    expect(left.defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(marks[1]);

    const up = key(marks[1], 'ArrowUp');
    expect(up.defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(marks[0]);

    const clampedLeft = key(marks[0], 'ArrowLeft');
    expect(clampedLeft.defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(marks[0]);

    const end = key(marks[0], 'End');
    expect(end.defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(marks[3]);

    const home = key(marks[3], 'Home');
    expect(home.defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(marks[0]);

    key(marks[0], 'ArrowRight');
    const enter = key(marks[1], 'Enter');
    expect(enter.defaultPrevented).toBe(true);
    const space = key(marks[1], ' ');
    expect(space.defaultPrevented).toBe(true);
    expect(onSelect).toHaveBeenCalledTimes(2);
    expect(onSelect).toHaveBeenCalledWith(expect.anything(), 'field:Region', 'North', 1);

    const esc = key(marks[1], 'Escape');
    expect(esc.defaultPrevented).toBe(false);
    expect(onEscape).toHaveBeenCalledOnce();

    const outside = screen.getByRole('button', { name: 'After chart' });
    fireEvent.focusOut(marks[1], { relatedTarget: outside });
    outside.focus();
    expect(tabStops(container)).toEqual([marks[1]]);
  });

  it('keeps the drawing itself out of the Tab order, which Chrome adds when it listens for focus', () => {
    const { container } = render(<CartesianVisual onDataSelect={vi.fn()} variant="bar" visual={barVisual()} />);
    expect(container.querySelector('svg')?.getAttribute('tabindex')).toBe('-1');
  });

  it('exposes the chart navigation hint in Spanish too', () => {
    document.documentElement.lang = 'es';
    render(<CartesianVisual onDataSelect={vi.fn()} variant="column" visual={barVisual()} />);
    const group = screen.getByRole('group', { name: 'Sales by Region' });
    const descIds = (group.getAttribute('aria-describedby') ?? '').split(/\s+/).filter(Boolean);
    const descText = descIds.map((id) => document.getElementById(id)?.textContent ?? '').join(' ');
    expect(descText).toContain('flechas');
  });

  it('enters the chart at the selected mark over last focused or first', () => {
    const onSelect = vi.fn();
    const { container, rerender } = render(
      <div>
        <CartesianVisual onDataSelect={onSelect} selectedFieldRef="field:Region" selectedValue="South" variant="column" visual={barVisual()} />
        <button type="button">Outside</button>
      </div>,
    );
    const marks = allMarks(container);
    expect(tabStops(container)).toEqual([marks[2]]);

    focusMark(marks[2]);
    key(marks[2], 'ArrowRight');
    expect(document.activeElement).toBe(marks[3]);
    expect(tabStops(container)).toEqual([marks[3]]);

    const outside = screen.getByRole('button', { name: 'Outside' });
    fireEvent.focusOut(marks[3], { relatedTarget: outside });
    outside.focus();
    expect(tabStops(container)).toEqual([marks[2]]);

    rerender(
      <div>
        <CartesianVisual onDataSelect={onSelect} variant="column" visual={barVisual()} />
        <button type="button">Outside</button>
      </div>,
    );
    expect(tabStops(container)).toEqual([marks[3]]);
  });

  it('navigates 2D series charts along categories on one axis and between series on the other', () => {
    const { container, unmount } = render(
      <CartesianVisual onDataSelect={vi.fn()} variant="stacked_column" visual={stackedVisual('stacked_column')} />,
    );
    const colMarks = allMarks(container);
    expect(tabStops(container)).toHaveLength(1);
    const q1a = colMarks.find((m) => m.getAttribute('aria-label') === 'Select Q1 / A')!;
    const q2a = colMarks.find((m) => m.getAttribute('aria-label') === 'Select Q2 / A')!;
    const q2b = colMarks.find((m) => m.getAttribute('aria-label') === 'Select Q2 / B')!;
    focusMark(q1a);
    key(q1a, 'ArrowRight');
    expect(document.activeElement).toBe(q2a);
    key(q2a, 'ArrowUp');
    expect(document.activeElement).toBe(q2b);
    key(q2b, 'ArrowDown');
    expect(document.activeElement).toBe(q2a);
    unmount();

    const bar = render(
      <CartesianVisual onDataSelect={vi.fn()} variant="stacked_bar" visual={stackedVisual('stacked_bar')} />,
    );
    const barMarks = allMarks(bar.container);
    const bQ1a = barMarks.find((m) => m.getAttribute('aria-label') === 'Select Q1 / A')!;
    const bQ1b = barMarks.find((m) => m.getAttribute('aria-label') === 'Select Q1 / B')!;
    const bQ2b = barMarks.find((m) => m.getAttribute('aria-label') === 'Select Q2 / B')!;
    focusMark(bQ1a);
    key(bQ1a, 'ArrowRight');
    expect(document.activeElement).toBe(bQ1b);
    key(bQ1b, 'ArrowDown');
    expect(document.activeElement).toBe(bQ2b);
    bar.unmount();

    const hm = render(
      <HeatmapVisual
        onDataSelect={vi.fn()}
        visual={{
          geometry: {},
          kind: 'heatmap',
          name: 'hm',
          roles: {
            column: { data: ['C1', 'C2', 'C1', 'C2'], ref: 'field:Col' },
            row: { data: ['R1', 'R1', 'R2', 'R2'], ref: 'field:Row' },
            value: { data: [1, 2, 3, 4], ref: 'measure:Val' },
          },
          supported: true,
          title: 'Heat',
        }}
      />,
    );
    const hmMarks = allMarks(hm.container);
    expect(tabStops(hm.container)).toHaveLength(1);
    focusMark(hmMarks[0]);
    key(hmMarks[0], 'ArrowRight');
    expect(document.activeElement).toBe(hmMarks[1]);
    key(hmMarks[1], 'ArrowDown');
    expect(document.activeElement).toBe(hmMarks[3]);
    key(hmMarks[3], 'ArrowLeft');
    expect(document.activeElement).toBe(hmMarks[2]);
    key(hmMarks[2], 'ArrowUp');
    expect(document.activeElement).toBe(hmMarks[0]);
  });

  it('keeps focus on the equivalent mark or chart when marks re-render or disappear', () => {
    const onSelect = vi.fn();
    const { container, rerender } = render(
      <CartesianVisual onDataSelect={onSelect} variant="column" visual={barVisual(['East', 'North', 'South', 'West'], [40, 30, 20, 10])} />,
    );
    const south = allMarks(container)[2];
    focusMark(south);
    expect(document.activeElement).toBe(south);

    rerender(
      <CartesianVisual onDataSelect={onSelect} variant="column" visual={barVisual(['North', 'South', 'West'], [30, 20, 10])} />,
    );
    expect(document.activeElement).not.toBe(document.body);
    expect(document.activeElement?.getAttribute('aria-label')).toBe('Select South');

    rerender(
      <CartesianVisual onDataSelect={onSelect} variant="column" visual={barVisual(['North', 'West'], [30, 10])} />,
    );
    expect(document.activeElement).not.toBe(document.body);
    expect(container.contains(document.activeElement)).toBe(true);

    rerender(
      <CartesianVisual onDataSelect={onSelect} variant="column" visual={barVisual([], [])} />,
    );
    expect(document.activeElement).not.toBe(document.body);
    expect(container.contains(document.activeElement)).toBe(true);
  });

  it('keeps focus off document.body across a report page change', async () => {
    const { container } = render(
      <App
        persistBookmarks={false}
        initialPayload={{
          plan: {
            interactions: [{ kind: 'filter', name: 'f1', source: 'bars', target: 'total' }],
            schema_version: RENDER_PLAN_SCHEMA_VERSION,
            visuals: [
              { data_roles: { category: 'field:Region', value: 'measure:Sales' }, kind: 'column', name: 'bars', page: 'P1', query: { from_datasource: 'orders', select: [] }, title: 'Bars' },
              { data_roles: { value: 'measure:Sales' }, kind: 'card', name: 'total', page: 'P1', query: { from_datasource: 'orders', select: [] }, title: 'Total' },
              { data_roles: { value: 'measure:Sales' }, kind: 'card', name: 'p2card', page: 'P2', query: { from_datasource: 'orders', select: [] }, title: 'Other' },
            ],
          },
          results: {
            schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
            visuals: {
              bars: { 'field:Region': ['East', 'West'], 'measure:Sales': [10, 20] },
              p2card: { 'measure:Sales': 99 },
              total: { 'measure:Sales': 30 },
            },
          },
        }}
      />,
    );
    const marks = allMarks(container);
    expect(marks).toHaveLength(2);
    expect(tabStops(container)).toHaveLength(1);
    focusMark(marks[0]);
    expect(document.activeElement).toBe(marks[0]);

    fireEvent.click(screen.getByRole('button', { name: 'P2' }));
    await waitFor(() => expect(document.activeElement).not.toBe(document.body));
  });

  it('covers pie, donut, treemap, scatter, map (with insets), custom visual, base charts, extended visuals and card lists with one shared mechanism', () => {
    const onSelect = vi.fn();
    const cases: readonly { name: string; render: () => HTMLElement }[] = [
      {
        name: 'pie',
        render: () => render(<CircularVisual onDataSelect={onSelect} variant="pie" visual={{ geometry: {}, kind: 'pie', name: 'pie', roles: { category: { data: ['A', 'B', 'C'], ref: 'field:Cat' }, value: { data: [10, 20, 30], ref: 'measure:V' } }, supported: true, title: 'Pie' }} />).container,
      },
      {
        name: 'donut',
        render: () => render(<CircularVisual onDataSelect={onSelect} variant="donut" visual={{ geometry: {}, kind: 'donut', name: 'donut', roles: { category: { data: ['A', 'B', 'C'], ref: 'field:Cat' }, value: { data: [10, 20, 30], ref: 'measure:V' } }, supported: true, title: 'Donut' }} />).container,
      },
      {
        name: 'treemap',
        render: () => render(<TreemapVisual onDataSelect={onSelect} visual={{ geometry: {}, kind: 'treemap', name: 'tm', roles: { label: { data: ['A', 'B', 'C'], ref: 'field:Cat' }, size: { data: [30, 20, 10], ref: 'measure:V' } }, supported: true, title: 'Tree' }} />).container,
      },
      {
        name: 'scatter',
        render: () => render(<CartesianVisual onDataSelect={onSelect} variant="scatter" visual={{ geometry: {}, kind: 'scatter', name: 'sc', roles: { detail: { data: ['A', 'B', 'C'], ref: 'field:Item' }, value: { data: [1, 2, 3], ref: 'measure:Y' }, x_axis: { data: [10, 20, 30], ref: 'measure:X' } }, supported: true, title: 'Scatter' }} />).container,
      },
      {
        name: 'map',
        render: () => render(<MapVisualAdvanced initialAtlas={MAP_ATLAS} onDataSelect={onSelect} visual={{ geometry: {}, kind: 'map', name: 'map', roles: { location: { data: ['California', 'Florida', 'Alaska', 'Hawaii'], ref: 'field:State' }, value: { data: [10, 20, 30, 40], ref: 'measure:V' } }, supported: true, title: 'US Map' }} />).container,
      },
      {
        name: 'custom_visual',
        render: () => render(<CustomVisual onDataSelect={onSelect} visual={{ custom_spec: { layers: [{ axis: 'left', mark: 'bar', x_role: 'x_axis', y_role: 'y_axis' }], max_data_points: 100, schema_version: '2.0.0', selection: { role: 'x_axis' } }, geometry: {}, kind: 'custom_visual', name: 'cv', roles: { x_axis: { data: ['A', 'B', 'C'], ref: 'field:Cat' }, y_axis: { data: [10, 20, 30], ref: 'measure:V' } }, supported: true, title: 'Custom' }} />).container,
      },
      {
        name: 'funnel',
        render: () => render(<FunnelVisual onDataSelect={onSelect} visual={{ geometry: {}, kind: 'funnel', name: 'fn', roles: { category: { data: ['A', 'B', 'C'], ref: 'field:Stage' }, value: { data: [30, 20, 10], ref: 'measure:V' } }, supported: true, title: 'Funnel' }} />).container,
      },
      {
        name: 'bullet',
        render: () => render(<BulletVisual onDataSelect={onSelect} visual={{ geometry: {}, kind: 'bullet', name: 'bl', roles: { category: { data: ['A', 'B'], ref: 'field:Cat' }, target: { data: [50, 60], ref: 'measure:T' }, value: { data: [40, 70], ref: 'measure:V' } }, supported: true, title: 'Bullet' }} />).container,
      },
      {
        name: 'box_plot',
        render: () => render(<BoxPlotVisual onDataSelect={onSelect} visual={{ geometry: {}, kind: 'box_plot', name: 'bp', roles: { category: { data: ['A', 'A', 'B', 'B'], ref: 'field:Cat' }, value: { data: [10, 20, 30, 40], ref: 'measure:V' } }, supported: true, title: 'Box' }} />).container,
      },
      {
        name: 'combo',
        render: () => render(<ComboVisual onDataSelect={onSelect} visual={{ geometry: {}, kind: 'combo', name: 'cb', roles: { category: { data: ['Q1', 'Q2'], ref: 'field:Q' }, comparison_metric: { data: [5, 8], ref: 'measure:M2' }, value: { data: [10, 20], ref: 'measure:M1' } }, supported: true, title: 'Combo' }} />).container,
      },
      {
        name: 'gantt',
        render: () => render(<GanttVisual onDataSelect={onSelect} visual={{ geometry: {}, kind: 'gantt', name: 'gt', roles: { category: { data: ['T1', 'T2'], ref: 'field:Task' }, size: { data: [5, 8], ref: 'measure:Days' }, x_axis: { data: ['2026-01-01', '2026-01-05'], ref: 'field:Start' } }, supported: true, title: 'Gantt' }} />).container,
      },
      {
        name: 'histogram',
        render: () => render(<HistogramVisual onDataSelect={onSelect} visual={{ geometry: {}, kind: 'histogram', name: 'hg', roles: { x_axis: { data: [0, 10, 20], ref: 'field:Bin' }, y_axis: { data: [5, 12, 8], ref: 'measure:Count' } }, supported: true, title: 'Hist' }} />).container,
      },
      {
        name: 'packed_bubbles',
        render: () => render(<PackedBubblesVisual onDataSelect={onSelect} visual={{ geometry: {}, kind: 'packed_bubbles', name: 'pb', roles: { category: { data: ['A', 'B', 'C'], ref: 'field:Cat' }, value: { data: [30, 20, 10], ref: 'measure:V' } }, supported: true, title: 'Bubbles' }} />).container,
      },
      {
        name: 'pareto',
        render: () => render(<ParetoVisual onDataSelect={onSelect} visual={{ geometry: {}, kind: 'pareto', name: 'pa', roles: { category: { data: ['A', 'B', 'C'], ref: 'field:Cat' }, value: { data: [30, 20, 10], ref: 'measure:V' } }, supported: true, title: 'Pareto' }} />).container,
      },
      {
        name: 'sankey',
        render: () => render(<SankeyVisual onDataSelect={onSelect} visual={{ geometry: {}, kind: 'sankey', name: 'sk', roles: { column: { data: ['X', 'Y'], ref: 'field:Dst' }, row: { data: ['A', 'B'], ref: 'field:Src' }, value: { data: [10, 20], ref: 'measure:V' } }, supported: true, title: 'Sankey' }} />).container,
      },
      {
        name: 'sunburst',
        render: () => render(<SunburstVisual onDataSelect={onSelect} visual={{ geometry: {}, kind: 'sunburst', name: 'sb', roles: { category: { data: ['A', 'B'], ref: 'field:L1' }, value: { data: [10, 20], ref: 'measure:V' } }, supported: true, title: 'Sunburst' }} />).container,
      },
      {
        name: 'circle_view',
        render: () => render(<CircleViewVisual onDataSelect={onSelect} visual={{ geometry: {}, kind: 'circle_view', name: 'cl', roles: { category: { data: ['A', 'B'], ref: 'field:Cat' }, value: { data: [10, 20], ref: 'measure:V' } }, supported: true, title: 'Circles' }} />).container,
      },
      {
        name: 'density',
        render: () => render(<DensityVisual onDataSelect={onSelect} visual={{ geometry: {}, kind: 'density', name: 'dn', roles: { detail: { data: ['A', 'B'], ref: 'field:Item' }, x_axis: { data: [1, 2], ref: 'measure:X' }, y_axis: { data: [3, 4], ref: 'measure:Y' } }, supported: true, title: 'Density' }} />).container,
      },
      {
        name: 'polygon',
        render: () => render(<PolygonVisual onDataSelect={onSelect} visual={{ geometry: {}, kind: 'polygon', name: 'pg', roles: { series: { data: ['P1', 'P1', 'P1', 'P2', 'P2', 'P2'], ref: 'field:Shape' }, x_axis: { data: [0, 1, 0, 2, 3, 2], ref: 'measure:X' }, y_axis: { data: [0, 0, 1, 0, 0, 1], ref: 'measure:Y' } }, supported: true, title: 'Polygons' }} />).container,
      },
      {
        name: 'radar',
        render: () => render(<RadarVisual onDataSelect={onSelect} visual={{ geometry: {}, kind: 'radar', name: 'rd', roles: { category: { data: ['A', 'B', 'C'], ref: 'field:Axis' }, value: { data: [10, 20, 30], ref: 'measure:V' } }, supported: true, title: 'Radar' }} />).container,
      },
      {
        name: 'word_cloud',
        render: () => render(<WordCloudVisual onDataSelect={onSelect} visual={{ geometry: {}, kind: 'word_cloud', name: 'wc', roles: { category: { data: ['Alpha', 'Beta', 'Gamma'], ref: 'field:Word' }, value: { data: [30, 20, 10], ref: 'measure:V' } }, supported: true, title: 'Words' }} />).container,
      },
      {
        name: 'multi_row_card',
        render: () => render(<MultiRowCardVisual onDataSelect={onSelect} visual={{ geometry: {}, kind: 'multi_row_card', name: 'mrc', roles: { category: { data: ['A', 'B'], ref: 'field:Cat' }, value: { data: [10, 20], ref: 'measure:V' } }, supported: true, title: 'Cards' }} />).container,
      },
      {
        name: 'row_cards',
        render: () => render(<RowCards onDataSelect={onSelect} visual={{ geometry: {}, kind: 'card', name: 'rc', roles: { row: { data: ['A', 'B'], ref: 'field:Cat' }, value: { data: [10, 20], ref: 'measure:V' } }, supported: true, title: 'Row Cards' }} />).container,
      },
    ];

    for (const item of cases) {
      const container = item.render();
      const marks = allMarks(container);
      expect(marks.length, `${item.name} marks`).toBeGreaterThanOrEqual(2);
      expect(tabStops(container), `${item.name} tab stops`).toHaveLength(1);
      focusMark(marks[0]);
      key(marks[0], 'ArrowRight');
      expect(document.activeElement, `${item.name} ArrowRight`).not.toBe(marks[0]);
      expect(marks, `${item.name} moved inside chart`).toContain(document.activeElement);
      cleanup();
    }
  });
});
