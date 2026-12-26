import React from 'react';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import { render } from '@testing-library/react';

import { RenderPlanInterpreter } from '../src/runtime/interpreter';
import type { InterpretedVisual, RenderPlan } from '../src/runtime/types';
import { renderVisual } from '../src/visuals/base/registry';
import { BoxPlotVisual } from '../src/visuals/base/BoxPlotVisual';
import { BulletVisual } from '../src/visuals/base/BulletVisual';
import { ComboVisual } from '../src/visuals/base/ComboVisual';
import { FunnelVisual } from '../src/visuals/base/FunnelVisual';
import { GaugeVisual } from '../src/visuals/base/GaugeVisual';
import { HeatmapVisual } from '../src/visuals/base/HeatmapVisual';
import { HistogramVisual } from '../src/visuals/base/HistogramVisual';
import { ParetoVisual } from '../src/visuals/base/ParetoVisual';
import { PackedBubblesVisual } from '../src/visuals/base/PackedBubblesVisual';
import { GanttVisual } from '../src/visuals/base/GanttVisual';
import { CircularVisual } from '../src/visuals/base/CircularVisual';
import { TableVisual } from '../src/visuals/base/TableVisual';
import { TreemapVisual } from '../src/visuals/base/TreemapVisual';
import { MatrixVisual } from '../src/visuals/advanced/MatrixVisual';

function makeVisual(
  kind: string,
  roles: Record<string, unknown[] | number>,
  name = 'test_visual',
): InterpretedVisual {
  return {
    geometry: {},
    kind,
    name,
    roles: Object.fromEntries(Object.entries(roles).map(([role, data]) => [
      role,
      { data, ref: `measure:${role}` },
    ])),
    supported: true,
    title: name,
  };
}

describe('Nuevos kinds nativos — comportamiento observable', () => {
  it('allocates the whole treemap by grouped value and ignores zeroes', () => {
    const visual = makeVisual('treemap', { value: [2, 3, 3, 2, 0] });
    visual.roles.label = { ref: 'field:Region', data: ['A', 'B', 'A', 'C', 'D'] };
    const { container } = render(<TreemapVisual visual={visual} />);
    const tiles = [...container.querySelectorAll<HTMLElement>('.dv-treemap__tile')];
    expect(tiles).toHaveLength(3);
    for (const [index, portion] of [0.5, 0.3, 0.2].entries()) {
      const { width, height } = tiles[index].style;
      expect(Number(width.replace('%', '')) * Number(height.replace('%', '')) / 10000).toBeCloseTo(portion);
    }
  });

  it('funnel: ordena etapas por valor y expone conteo de etapas', () => {
    const funnelVisual: InterpretedVisual = {
      ...makeVisual('funnel', {}),
      roles: {
        category: { data: ['Inicio', 'Cierre', 'Propuesta'], ref: 'field:stage' },
        value: { data: [120, 400, 240], ref: 'measure:count' },
      },
    };
    const { container } = render(<FunnelVisual visual={funnelVisual} />);
    const stages = [...container.querySelectorAll('.dv-funnel-stage')];
    expect(stages).toHaveLength(3);
    expect(stages[0]?.dataset.funnelStage).toBe('Cierre');
    expect(container.querySelector('[data-funnel-stages]')?.dataset.funnelStages).toBe('3');
  });

  it('gauge: expone valor, objetivo y techo; supera el objetivo', () => {
    const gaugeVisual: InterpretedVisual = {
      ...makeVisual('gauge', {}),
      roles: {
        target_metric: { data: 100, ref: 'measure:target' },
        value: { data: 84, ref: 'measure:value' },
      },
    };
    const { container } = render(<GaugeVisual visual={gaugeVisual} />);
    const section = container.querySelector('.dv-gauge');
    expect(section?.dataset.gaugeValue).toBe('84');
    expect(section?.dataset.gaugeTarget).toBe('100');
    expect(container.querySelector('.dv-gauge-target')).not.toBeNull();
  });

  it('heatmap: agrega pares fila×columna y dibuja la cuadrícula completa', () => {
    const heatmapVisual: InterpretedVisual = {
      ...makeVisual('heatmap', {}),
      roles: {
        column: { data: ['Tech', 'Tech', 'Home', 'Home'], ref: 'field:category' },
        row: { data: ['Norte', 'Sur', 'Norte', 'Sur'], ref: 'field:region' },
        value: { data: [10, 5, 20, 8], ref: 'measure:sales' },
      },
    };
    const { container } = render(<HeatmapVisual visual={heatmapVisual} />);
    const cells = [...container.querySelectorAll('.dv-heatmap-cell')];
    expect(cells).toHaveLength(4);
    const norteTech = cells.find((cell) => cell.dataset.heatmapCell === 'Norte:Tech');
    expect(norteTech).toBeDefined();
    expect(container.querySelector('[data-heatmap-rows]')?.dataset.heatmapRows).toBe('2');
  });

  it('histogram: binning local con ancho declarado y conteo de bins', () => {
    const histogramVisual: InterpretedVisual = {
      ...makeVisual('histogram', {}),
      roles: { value: { data: [1, 2, 3, 4, 5, 6, 7, 8, 9], ref: 'measure:price' } },
    };
    const { container } = render(<HistogramVisual visual={histogramVisual} />);
    const bins = [...container.querySelectorAll('.dv-histogram-bin')];
    expect(bins.length).toBeGreaterThanOrEqual(4);
    expect(bins.every((bin) => bin.querySelector('title')?.textContent.includes('valores'))).toBe(true);
    const desc = container.querySelector('desc')?.textContent ?? '';
    expect(desc).toContain('9 elementos');
    expect(container.querySelector('[data-bin-count]')).not.toBeNull();
  });

  it('box_plot: una caja por categoría con mediana accesible', () => {
    const boxVisual: InterpretedVisual = {
      ...makeVisual('box_plot', {}),
      roles: {
        category: { data: ['A', 'A', 'A', 'A', 'B', 'B', 'B', 'B'], ref: 'field:group' },
        value: { data: [1, 2, 3, 10, 4, 5, 6, 7], ref: 'measure:price' },
      },
    };
    const { container } = render(<BoxPlotVisual visual={boxVisual} />);
    const groups = [...container.querySelectorAll('[data-boxplot-group]')];
    expect(groups.map((group) => group.dataset.boxplotGroup)).toEqual(['A', 'B']);
    expect(container.querySelector('[data-boxplot-median="A"]')).not.toBeNull();
  });

  it('pareto: barras ordenadas + línea de acumulado y guía 80%', () => {
    const paretoVisual: InterpretedVisual = {
      ...makeVisual('pareto', {}),
      roles: {
        category: { data: ['X', 'Y', 'Z'], ref: 'field:region' },
        value: { data: [100, 50, 50], ref: 'measure:sales' },
      },
    };
    const { container } = render(<ParetoVisual visual={paretoVisual} />);
    expect(container.querySelector('.dv-pareto-line')?.dataset.paretoCumulative).toBe('true');
    expect(container.querySelector('[data-pareto-guide="80"]')).not.toBeNull();
    expect(container.querySelectorAll('.dv-bar')).toHaveLength(3);
  });

  it('bullet: marca el objetivo por fila y el estado on-target', () => {
    const bulletVisual: InterpretedVisual = {
      ...makeVisual('bullet', {}),
      roles: {
        category: { data: ['Norte', 'Sur'], ref: 'field:region' },
        comparison_metric: { data: [100, 100], ref: 'measure:target' },
        value: { data: [120, 80], ref: 'measure:sales' },
      },
    };
    const { container } = render(<BulletVisual visual={bulletVisual} />);
    expect(container.querySelector('[data-bullet-target="Norte"]')).not.toBeNull();
    expect(container.querySelector('[data-bullet-row="Norte"] .dv-bullet-bar')?.dataset.bulletOnTarget).toBe('true');
    expect(container.querySelector('[data-bullet-row="Sur"] .dv-bullet-bar')?.dataset.bulletOnTarget).toBe('false');
  });

  it('waterfall: acumulado con signos y conector entre pasos', () => {
    const visual = makeVisual('waterfall', {});
    const { container } = render(renderVisual({
      ...visual,
      roles: {
        category: { data: ['A', 'B', 'C'], ref: 'field:stage' },
        value: { data: [100, -30, 50], ref: 'measure:delta' },
      },
    }));
    const bars = [...container.querySelectorAll('[data-waterfall-sign]')];
    expect(bars.map((bar) => bar.dataset.waterfallSign)).toEqual(['up', 'down', 'up']);
    expect(container.querySelector('[data-waterfall-min]')?.dataset.waterfallMin).toBe('0');
  });

  it('stacked_column: apila segmentos de serie dentro de cada categoría', () => {
    const visual = makeVisual('stacked_column', {});
    const { container } = render(renderVisual({
      ...visual,
      roles: {
        category: { data: ['Q1', 'Q1', 'Q2', 'Q2'], ref: 'field:quarter' },
        series: { data: ['Tech', 'Home', 'Tech', 'Home'], ref: 'field:segment' },
        value: { data: [100, 50, 80, 60], ref: 'measure:sales' },
      },
    }));
    const marks = container.querySelector('[data-rendered-mark-count]')?.dataset.renderedMarkCount;
    expect(marks).toBe('4');
    expect(container.querySelectorAll('.dv-bar')).toHaveLength(4);
  });

  it('lollipop: un tallo y cabeza por punto', () => {
    const visual = makeVisual('lollipop', {});
    const { container } = render(renderVisual({
      ...visual,
      roles: {
        category: { data: ['A', 'B'], ref: 'field:region' },
        value: { data: [10, 20], ref: 'measure:sales' },
      },
    }));
    expect(container.querySelectorAll('.dv-lollipop-head')).toHaveLength(2);
  });

  it('percent_stacked_column: normaliza cada categoría a 100%', () => {
    const visual = makeVisual('percent_stacked_column', {});
    const { container } = render(renderVisual({
      ...visual,
      roles: {
        category: { data: ['Q1', 'Q1', 'Q2', 'Q2'], ref: 'field:quarter' },
        series: { data: ['Tech', 'Home', 'Tech', 'Home'], ref: 'field:segment' },
        value: { data: [80, 20, 40, 60], ref: 'measure:sales' },
      },
    }));
    const segments = [...container.querySelectorAll<HTMLElement | SVGElement>('.dv-bar--percent')];
    expect(segments).toHaveLength(4);
    const share = (title: string) => segments.find((segment) => segment.querySelector('title')?.textContent?.startsWith(title))?.dataset.percentShare;
    expect(share('Q1 / Tech')).toBe('80%');
    expect(share('Q2 / Home')).toBe('60%');
    expect(container.textContent).toContain('100%');
  });

  it('stacked_area: una banda por serie con acumulado', () => {
    const visual = makeVisual('stacked_area', {});
    const { container } = render(renderVisual({
      ...visual,
      roles: {
        category: { data: ['Ene', 'Ene', 'Feb', 'Feb'], ref: 'field:month' },
        series: { data: ['A', 'B', 'A', 'B'], ref: 'field:segment' },
        value: { data: [10, 20, 30, 10], ref: 'measure:sales' },
      },
    }));
    const bands = [...container.querySelectorAll('.dv-stacked-area-band')];
    expect(bands).toHaveLength(2);
    expect(container.querySelector<HTMLElement | SVGElement>('[data-stacked-area-series]')?.dataset.stackedAreaSeries).toBe('2');
  });

  it('ribbon: bandas conectoras entre categorías y columnas rankeadas', () => {
    const visual = makeVisual('ribbon', {});
    const { container } = render(renderVisual({
      ...visual,
      roles: {
        category: { data: ['Q1', 'Q1', 'Q2', 'Q2'], ref: 'field:quarter' },
        series: { data: ['Tech', 'Home', 'Tech', 'Home'], ref: 'field:segment' },
        value: { data: [80, 20, 30, 70], ref: 'measure:sales' },
      },
    }));
    expect(container.querySelectorAll('.dv-ribbon-band').length).toBeGreaterThan(0);
    expect(container.querySelectorAll('.dv-ribbon-column')).toHaveLength(4);
    expect(container.querySelector<HTMLElement | SVGElement>('[data-ribbon-categories]')?.dataset.ribbonCategories).toBe('2');
  });

  it('packed_bubbles: una burbuja por categoría con área proporcional', () => {
    const bubbleVisual: InterpretedVisual = {
      ...makeVisual('packed_bubbles', {}),
      roles: {
        category: { data: ['A', 'B', 'C'], ref: 'field:region' },
        value: { data: [100, 50, 25], ref: 'measure:sales' },
      },
    };
    const { container } = render(<PackedBubblesVisual visual={bubbleVisual} />);
    const bubbles = [...container.querySelectorAll<SVGElement>('.dv-bubble')];
    expect(bubbles).toHaveLength(3);
    const first = bubbles[0]?.dataset.bubble;
    expect(first).toBe('A');
    const largest = Math.max(...bubbles.map((bubble) => Number(bubble.getAttribute('r'))));
    expect(largest).toBeGreaterThan(Number(bubbles[2]?.getAttribute('r')));
  });

  it('gantt: barras por fila desde fechas y duración; sin fechas degrada explícito', () => {
    const ganttVisual: InterpretedVisual = {
      ...makeVisual('gantt', {}),
      roles: {
        category: { data: ['T1', 'T2'], ref: 'field:task' },
        value: { data: [30, 45], ref: 'measure:days' },
        x_axis: { data: ['2025-01-01', '2025-02-01'], ref: 'field:start' },
      },
    };
    const { container } = render(<GanttVisual visual={ganttVisual} />);
    expect(container.querySelectorAll('.dv-gantt-bar')).toHaveLength(2);
    expect(container.querySelector<HTMLElement | SVGElement>('[data-gantt-rows]')?.dataset.ganttRows).toBe('2');

    const noDates: InterpretedVisual = {
      ...makeVisual('gantt', {}),
      roles: {
        category: { data: ['T1'], ref: 'field:task' },
        value: { data: [30], ref: 'measure:days' },
        x_axis: { data: ['nada'], ref: 'field:start' },
      },
    };
    const { container: emptyContainer } = render(<GanttVisual visual={noDates} />);
    expect(emptyContainer.textContent).toContain('sin fechas');
  });

  it('donut: total compacto al centro', () => {
    const donutVisual: InterpretedVisual = {
      ...makeVisual('donut', {}),
      roles: {
        category: { data: ['A', 'B'], ref: 'field:region' },
        value: { data: [90000, 10000], ref: 'measure:sales' },
      },
    };
    const { container } = render(<CircularVisual visual={donutVisual} variant="donut" />);
    expect(container.querySelector<HTMLElement | SVGElement>('[data-donut-total]')?.dataset.donutTotal).toBe('100,000');
    expect(container.textContent).toContain('100K');
  });

  it('los nuevos kinds sin datos degradan a estado vacío explícito, sin crash', () => {
    for (const kind of ['funnel', 'gauge', 'heatmap', 'histogram', 'box_plot', 'bullet', 'pareto', 'combo', 'waterfall', 'stacked_bar', 'lollipop', 'percent_stacked_bar', 'percent_stacked_column', 'stacked_area', 'ribbon', 'packed_bubbles', 'gantt']) {
      const visual = makeVisual(kind, {});
      const { container } = render(renderVisual(visual));
      expect(container.textContent).toMatch(/no devolvió valores|sin fechas/);
    }
  });
});

describe('Migrated number formats in native kinds', () => {
  const texts = (container: HTMLElement): (string | null)[] => [...container.querySelectorAll('text')].map((node) => node.textContent);
  const signedCombo = (format_string?: string): InterpretedVisual => ({
    ...makeVisual('combo', {}),
    format_string,
    roles: {
      category: { data: ['Ene', 'Feb', 'Mar'], ref: 'field:month' },
      comparison_metric: { data: [20, -30, 10], ref: 'measure:profit' },
      value: { data: [100, -60, 40], ref: 'measure:sales' },
    },
  });

  it('combo: negative columns and line values hang from one shared zero line', () => {
    const { container } = render(<ComboVisual visual={signedCombo()} />);
    const zero = Number(container.querySelector('line[stroke="var(--dv-axis-line, #b9c2cb)"]')?.getAttribute('y1'));
    const bars = [...container.querySelectorAll('rect.dv-bar')].map((rect) => ({
      bottom: Number(rect.getAttribute('y')) + Number(rect.getAttribute('height')), top: Number(rect.getAttribute('y')),
    }));
    expect(bars).toHaveLength(3);
    expect(bars[0]?.bottom).toBeCloseTo(zero, 1);
    expect(bars[0]?.top).toBeLessThan(zero);
    expect(bars[1]?.top).toBeCloseTo(zero, 1);
    expect(bars[1]?.bottom).toBeGreaterThan(zero);
    expect(bars[2]?.bottom).toBeCloseTo(zero, 1);
    const points = (container.querySelector('[data-combo-line] path')?.getAttribute('d')?.slice(1) ?? '')
      .split('L').map((point) => Number(point.split(',')[1]));
    expect(points[0]).toBeLessThan(zero);
    expect(points[1]).toBeGreaterThan(zero);
    expect(points[2]).toBeLessThan(zero);
    expect(texts(container)).toEqual(expect.arrayContaining(['-$100', '$0', '$100']));
  });

  it('combo: applies format_string to the column axis and tooltips', () => {
    const { container } = render(<ComboVisual visual={signedCombo('$#,##0.00')} />);
    expect(texts(container)).toEqual(expect.arrayContaining(['-$100.00', '$0.00', '$100.00']));
    expect(container.querySelector('rect.dv-bar title')?.textContent).toContain('sales: $100.00');
  });

  it('combo: a negative line leaves no empty space under columns of another unit', () => {
    const combo = signedCombo();
    const { container } = render(<ComboVisual visual={{ ...combo, roles: {
      ...combo.roles,
      value: { data: [100, 40, 60], ref: 'measure:sales' },
      comparison_metric: { data: [20, -2, 10], ref: 'measure:margin' },
    } }} />);
    const labels = [...container.querySelectorAll('text')];
    const zero = labels.find((node) => node.textContent === '$0');
    const lowest = labels.find((node) => node.textContent?.startsWith('-'));
    expect(texts(container)).not.toContain('-$25');
    expect(lowest?.getAttribute('y')).toBe(zero?.getAttribute('y'));
  });

  it('combo: measures with the same unit share one axis', () => {
    const combo = signedCombo('$#,##0');
    const { container } = render(<ComboVisual visual={{ ...combo, roles: {
      ...combo.roles,
      value: { data: [100, 40, 60], ref: 'measure:sales' },
      comparison_metric: { data: [80, 90, 70], ref: 'measure:goal' },
    } }} />);
    expect(texts(container).filter((text) => text === '$0')).toHaveLength(1);
    const bar = container.querySelector('rect.dv-bar');
    const dots = [...container.querySelectorAll('circle')].map((dot) => Number(dot.getAttribute('cy')));
    expect(dots[1]).toBeGreaterThan(Number(bar?.getAttribute('y')));
  });

  it('donut: slice labels, legend and centre total use format_string', () => {
    const { container } = render(<CircularVisual variant="donut" visual={{
      ...makeVisual('donut', {}), format_string: '$#,##0.00',
      roles: {
        category: { data: ['A', 'B'], ref: 'field:region' },
        value: { data: [9000.5, 999.25], ref: 'measure:sales' },
      },
    }} />);
    expect(container.querySelector<HTMLElement | SVGElement>('[data-donut-total]')?.dataset.donutTotal).toBe('$9,999.75');
    expect(container.querySelector('.dv-circular-legend')?.textContent).toBe('A($9,000.50 · 90%)B($999.25 · 10%)');
    expect(texts(container)).toContain('$9,000.50 (90%)');
  });

  it('treemap: tile values use format_string', () => {
    const visual = { ...makeVisual('treemap', { value: [1000.5, 2000.25] }), format_string: '#,##0.00' };
    visual.roles.label = { ref: 'field:Region', data: ['A', 'B'] };
    const { container } = render(<TreemapVisual visual={visual} />);
    expect([...container.querySelectorAll('.dv-treemap__tile span')].map((node) => node.textContent)).toEqual(['2,000.25', '1,000.50']);
  });

  it('table: right-aligns numeric columns and applies format_string only to a single measure', () => {
    const table = (roles: InterpretedVisual['roles'], format_string?: string | null): InterpretedVisual => ({
      format_string, geometry: {}, kind: 'table', name: 'orders', roles, supported: true, title: 'Orders',
    });
    const regionOrderSales = {
      category: { data: ['West', 'East'], ref: 'field:Region' },
      order: { data: ['007', '1042'], ref: 'field:Order ID' },
      value: { data: [1234.5, 2500], ref: 'measure:Sales' },
    };
    const cells = (container: HTMLElement, index: number): (string | null)[] =>
      [...container.querySelectorAll(`tr > *:nth-child(${index})`)].map((cell) => cell.textContent);
    const alignment = (container: HTMLElement, index: number): string[] =>
      [...container.querySelectorAll<HTMLElement>(`tr > *:nth-child(${index})`)].map((cell) => cell.style.textAlign);

    const single = render(<TableVisual visual={table(regionOrderSales, '$#,##0.00')} />).container;
    expect(cells(single, 3)).toEqual(['Sales', '$1,234.50', '$2,500.00']);
    expect(alignment(single, 3)).toEqual(['right', 'right', 'right']);
    expect(cells(single, 2)).toEqual(['Order ID', '007', '1042']);
    expect(alignment(single, 2).every((align) => align !== 'right')).toBe(true);
    expect(alignment(single, 1).every((align) => align !== 'right')).toBe(true);

    const twoMeasures = { ...regionOrderSales, units: { data: [3, 4], ref: 'measure:Units' } };
    const several = render(<TableVisual visual={table(twoMeasures, '$#,##0.00')} />).container;
    expect(cells(several, 3)).toEqual(['Sales', '1,234.5', '2,500']);
    expect(cells(several, 4)).toEqual(['Units', '3', '4']);
    expect(alignment(several, 4)).toEqual(['right', 'right', 'right']);
  });

  it('matrix: cells, totals and headers follow format_string with right-aligned numbers', () => {
    const { container } = render(<MatrixVisual visual={{
      format_string: '$#,##0', geometry: {}, kind: 'matrix', name: 'sales_matrix', supported: true, title: 'Sales',
      roles: {
        rows: { data: ['West', 'West', 'East'], ref: 'field:Region' },
        columns: { data: ['2023', '2024', '2023'], ref: 'field:Year' },
        value: { data: [1234.5, 2500, 300], ref: 'measure:Sales' },
      },
    }} />);
    const cellText = (selector: string): (string | null)[] => [...container.querySelectorAll(selector)].map((cell) => cell.textContent);
    expect([...container.querySelectorAll<HTMLElement>('tbody tr td:not(.dataviz-matrix-row-total)')]
      .map((cell) => [cell.textContent, cell.style.textAlign])).toEqual([['$1,235', 'right'], ['$2,500', 'right'], ['$300', 'right'], ['-', '']]);
    expect(cellText('td.dataviz-matrix-row-total')).toEqual(['$3,735', '$300']);
    expect(cellText('td.dataviz-matrix-col-total')).toEqual(['$1,535', '$2,500']);
    expect(cellText('td.dataviz-matrix-grand-total')).toEqual(['$4,035']);
    expect([...container.querySelectorAll<HTMLElement>('th.dataviz-matrix-col-header')].map((cell) => cell.style.textAlign)).toEqual(['right', 'right']);
    const caption = container.querySelector('caption.sr-only');
    expect(caption?.textContent).toContain('Region por Year');
    for (const cssPath of ['src/report/report.css', 'src/authoring/authoring.css']) {
      const css = readFileSync(resolve(process.cwd(), cssPath), 'utf8');
      expect(css).toMatch(/\.sr-only\b[\s\S]*position:\s*absolute[\s\S]*overflow:\s*hidden/);
    }
  });

  it('deferred chart kinds apply visual.format_string across ticks, labels, tooltips and descriptions', () => {
    const fmt = '$#,##0.00';

    const box = render(<BoxPlotVisual visual={{
      ...makeVisual('box_plot', {}), format_string: fmt,
      roles: {
        category: { data: ['A', 'A', 'A', 'A', 'A'], ref: 'field:group' },
        value: { data: [10, 12, 14, 16, 100], ref: 'measure:price' },
      },
    }} />).container;
    expect(texts(box)).toEqual(expect.arrayContaining(['$20.00', '$100.00']));
    expect(box.querySelector('.dv-boxplot-box title')?.textContent).toContain('$14.00');
    expect(box.querySelector('.dv-boxplot-outlier title')?.textContent).toContain('$100.00');
    expect(box.querySelector('desc')?.textContent).toContain('$10.00 – $100.00');

    const bullet = render(<BulletVisual visual={{
      ...makeVisual('bullet', {}), format_string: fmt,
      roles: {
        category: { data: ['Norte'], ref: 'field:region' },
        comparison_metric: { data: [100], ref: 'measure:target' },
        value: { data: [120.5], ref: 'measure:sales' },
      },
    }} />).container;
    expect(texts(bullet)).toContain('$120.50');
    expect(bullet.querySelector('.dv-bullet-bar title')?.textContent).toContain('$120.50 de objetivo $100.00');

    const funnel = render(<FunnelVisual visual={{
      ...makeVisual('funnel', {}), format_string: fmt,
      roles: {
        category: { data: ['Leads', 'Closed'], ref: 'field:stage' },
        value: { data: [400, 125.5], ref: 'measure:value' },
      },
    }} />).container;
    expect(texts(funnel)).toEqual(expect.arrayContaining(['$400.00 · 100%', '$125.50 · 31%']));
    expect(funnel.querySelector('.dv-funnel-stage title')?.textContent).toContain('$400.00');

    const gauge = render(<GaugeVisual visual={{
      ...makeVisual('gauge', {}), format_string: fmt,
      roles: {
        target_metric: { data: 100, ref: 'measure:target' },
        value: { data: 84.5, ref: 'measure:value' },
      },
    }} />).container;
    expect(texts(gauge)).toEqual(expect.arrayContaining(['$84.50', 'objetivo $100.00 · 85%']));
    expect(gauge.querySelector('.dv-gauge-arc title')?.textContent).toContain('$84.50');

    const heatmap = render(<HeatmapVisual visual={{
      ...makeVisual('heatmap', {}), format_string: fmt,
      roles: {
        column: { data: ['Tech', 'Home'], ref: 'field:category' },
        row: { data: ['Norte', 'Norte'], ref: 'field:region' },
        value: { data: [12.5, 25], ref: 'measure:sales' },
      },
    }} />).container;
    expect(texts(heatmap)).toEqual(expect.arrayContaining(['$25.00', '$12.50']));
    expect(heatmap.querySelector('[data-heatmap-cell="Norte:Home"] title')?.textContent).toContain('$25.00');

    const histogram = render(<HistogramVisual visual={{
      ...makeVisual('histogram', {}), format_string: fmt,
      roles: { value: { data: [10, 20, 30, 40, 50], ref: 'measure:price' } },
    }} />).container;
    expect(texts(histogram)).toContain('$10.00');
    expect(histogram.querySelector('.dv-histogram-bin title')?.textContent).toContain('$10.00');
    expect(histogram.querySelector('desc')?.textContent).toContain('$10.00 – $50.00');

    const pareto = render(<ParetoVisual visual={{
      ...makeVisual('pareto', {}), format_string: fmt,
      roles: {
        category: { data: ['X', 'Y'], ref: 'field:region' },
        value: { data: [100, 50], ref: 'measure:sales' },
      },
    }} />).container;
    expect(texts(pareto)).toContain('$100.00');
    expect(pareto.querySelector('.dv-bar title')?.textContent).toContain('$100.00');
    expect(pareto.querySelector('.dv-pareto-line title')?.textContent).toContain('$150.00');

    const bubbles = render(<PackedBubblesVisual visual={{
      ...makeVisual('packed_bubbles', {}), format_string: fmt,
      roles: {
        category: { data: ['A', 'B'], ref: 'field:region' },
        value: { data: [150.25, 50], ref: 'measure:sales' },
      },
    }} />).container;
    expect(bubbles.querySelector('.dv-bubble title')?.textContent).toContain('$150.25');
    expect(bubbles.querySelector('desc')?.textContent).toContain('$150.25');
  });
});

describe('Exact decimals', () => {
  it('turns decimal measures into numbers and keeps text columns intact', () => {
    const plan = {
      interactions: [], schema_version: '2.1.0',
      visuals: [{
        data_roles: { x_axis: 'field:Code', y_axis: 'measure:Revenue', y_axis_2: 'field:Cost', y_axis_3: 'measure:Label' },
        geometry: {}, kind: 'bar', name: 'sales', title: 'Sales',
        query: { from_datasource: 'orders', select: [{ alias: 'Cost', expression: { kind: 'agg', name: 'sum' } }] },
      }],
    } as unknown as RenderPlan;
    const [visual] = new RenderPlanInterpreter({
      schema_version: '2.0.0',
      visuals: { sales: { 'field:Code': ['10', '20'], 'field:Cost': ['1.50', null], 'measure:Label': ['12', 'n/a'], 'measure:Revenue': ['840.00', '-3'] } },
    }).interpret(plan);
    expect(Object.fromEntries(Object.entries(visual.roles).map(([role, value]) => [role, value.data]))).toEqual({
      x_axis: ['10', '20'], y_axis: [840, -3], y_axis_2: [1.5, null], y_axis_3: ['12', 'n/a'],
    });
  });
});
