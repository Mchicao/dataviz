import React, { Profiler } from 'react';
import { cleanup, createEvent, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { InterpretedVisual, Scalar } from '../../runtime/types';
import { keepFocusInside } from '../../keepFocus';
import { MatrixVisual } from '../advanced/MatrixVisual';
import { PivotTable } from '../advanced/PivotTable';
import { TableVisual } from './TableVisual';
import type { SelectedFieldValue, VisualWindow } from './types';

beforeEach(() => {
  document.documentElement.lang = 'en';
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const tabStops = (container: HTMLElement) => [...container.querySelectorAll<Element>('[tabindex="0"]')];

function key(target: Element, name: string, options: KeyboardEventInit = {}) {
  const event = createEvent.keyDown(target, { bubbles: true, cancelable: true, key: name, ...options });
  fireEvent(target, event);
  return event;
}

function focusEl(element: Element) {
  (element as HTMLElement).focus();
  fireEvent.focusIn(element);
}

function describedText(element: Element): string {
  const ids = (element.getAttribute('aria-describedby') ?? '').split(/\s+/).filter(Boolean);
  return ids.map((id) => document.getElementById(id)?.textContent ?? '').join(' ');
}

const matrixVisual: InterpretedVisual = {
  geometry: {},
  kind: 'matrix',
  name: 'sales_matrix',
  roles: {
    column: { data: [2023, 2024, 2023, 2023], ref: 'field:Calendar.Year' },
    row: { data: ['East', 'East', 'West', null], ref: 'field:Stores.Region' },
    value: { data: [10, 20, 30, 5], ref: 'measure:Total' },
  },
  supported: true,
  title: 'Sales Matrix',
};

const pivotVisual: InterpretedVisual = {
  geometry: {},
  kind: 'matrix',
  name: 'pivot_matrix',
  roles: {
    column: { data: [2023, 2023, 2024, 2023], ref: 'field:Year' },
    column_2: { data: ['Q1', 'Q2', 'Q1', 'Q2'], ref: 'field:Quarter' },
    row: { data: ['East', 'East', 'East', 'West'], ref: 'field:Region' },
    row_2: { data: ['Chairs', 'Tables', 'Chairs', 'Chairs'], ref: 'field:Category' },
    value: { data: [100, 80, 150, 90], ref: 'measure:Sales' },
    value_2: { data: [12, 8, 25, 14], ref: 'measure:Profit' },
  },
  supported: true,
  title: 'Detailed Matrix',
};

const tableVisual = (count: number, values?: (Scalar | null)[]): InterpretedVisual => ({
  geometry: {},
  kind: 'table',
  name: 'orders_table',
  roles: {
    category: { data: values ?? Array.from({ length: count }, (_, i) => `Row ${i}`), ref: 'field:Order' },
    value: { data: Array.from({ length: count }, (_, i) => i * 10), ref: 'measure:Sales' },
  },
  supported: true,
  title: 'Orders',
});

describe('table and matrix roving tabindex and arrow navigation', () => {
  it('gives MatrixVisual a single tab stop, preserves grid semantics and hints, and navigates skipping empty and blank cells', () => {
    const onSelect = vi.fn();
    const onEscape = vi.fn();
    const { container, rerender } = render(
      <div onKeyDown={(event) => { if (event.key === 'Escape' && !event.defaultPrevented) {onEscape();} }}>
        <MatrixVisual onDataSelect={onSelect} visual={matrixVisual} />
        <button type="button">After matrix</button>
      </div>,
    );

    const table = screen.getByRole('grid', { name: 'Pivot matrix for Sales Matrix' });
    expect(table.getAttribute('role')).toBe('grid');
    expect(container.querySelector('.dataviz-matrix-container')?.getAttribute('tabindex')).toBeNull();
    expect(tabStops(container.querySelector('.dataviz-matrix-container')!)).toHaveLength(1);
    expect(describedText(table)).toContain('arrow keys');
    expect(table.querySelector('[data-dv-nav-hint="true"]')).toBeNull();

    const col2023 = screen.getByRole('columnheader', { name: 'Select 2023' });
    const col2024 = screen.getByRole('columnheader', { name: 'Select 2024' });
    const eastRow = screen.getByRole('rowheader', { name: 'Select East' });
    const westRow = screen.getByRole('rowheader', { name: 'Select West' });
    const east2023 = container.querySelector<HTMLElement>('td[aria-label="Select East, 2023: 10"]')!;
    const east2024 = container.querySelector<HTMLElement>('td[aria-label="Select East, 2024: 20"]')!;
    const west2023 = container.querySelector<HTMLElement>('td[aria-label="Select West, 2023: 30"]')!;

    expect(tabStops(container.querySelector('.dataviz-matrix-container')!)).toEqual([col2023]);

    focusEl(col2023);
    key(col2023, 'ArrowRight');
    expect(document.activeElement).toBe(col2024);

    key(col2024, 'ArrowDown');
    expect(document.activeElement).toBe(east2024);

    key(east2024, 'Home');
    expect(document.activeElement).toBe(eastRow);

    key(eastRow, 'End');
    expect(document.activeElement).toBe(east2024);

    key(east2024, 'ArrowLeft');
    expect(document.activeElement).toBe(east2023);

    key(east2023, 'ArrowDown');
    expect(document.activeElement).toBe(west2023);

    key(west2023, 'ArrowRight');
    expect(document.activeElement).toBe(west2023);

    key(west2023, 'ArrowLeft');
    expect(document.activeElement).toBe(westRow);

    key(westRow, 'ArrowUp');
    expect(document.activeElement).toBe(eastRow);

    key(eastRow, 'ArrowUp');
    expect(document.activeElement).toBe(col2023);

    key(col2023, 'End', { ctrlKey: true });
    expect(document.activeElement).toBe(west2023);

    key(west2023, 'Home', { ctrlKey: true });
    expect(document.activeElement).toBe(col2023);

    key(col2023, 'ArrowDown');
    expect(document.activeElement).toBe(east2023);
    key(east2023, 'Enter');
    key(east2023, ' ');
    expect(onSelect).toHaveBeenCalledTimes(2);

    const esc = key(east2023, 'Escape');
    expect(esc.defaultPrevented).toBe(false);
    expect(onEscape).toHaveBeenCalledOnce();

    document.documentElement.lang = 'es';
    rerender(
      <div>
        <MatrixVisual onDataSelect={onSelect} visual={matrixVisual} />
        <button type="button">After matrix</button>
      </div>,
    );
    expect(describedText(table)).toContain('flechas');
  });

  it('navigates PivotTable spanning headers, skips repeated row headers and empty cells, and keeps table semantics', () => {
    const { container } = render(<PivotTable onDataSelect={vi.fn()} visual={pivotVisual} />);
    const table = screen.getByRole('table', { name: 'Detailed Matrix' });
    expect(table.getAttribute('role')).toBeNull();
    expect(container.querySelector('figure')?.getAttribute('tabindex')).toBeNull();
    expect(tabStops(container)).toHaveLength(1);
    expect(describedText(table)).toContain('arrow keys');

    const year2023 = screen.getByRole('columnheader', { name: 'Select 2023' });
    const q2 = screen.getByRole('columnheader', { name: 'Select 2023 / Q2' });
    const east = screen.getByRole('rowheader', { name: 'Select East' });
    const tables = screen.getByRole('rowheader', { name: 'Select East / Tables' });
    const west = screen.getByRole('rowheader', { name: 'Select West' });
    const eastChairsQ1Sales = container.querySelector<HTMLElement>('td[aria-label="Select East / Chairs, 2023 / Q1: 100"]')!;
    const eastChairsQ1Profit = container.querySelector<HTMLElement>('td[aria-label="Select East / Chairs, 2023 / Q1: 12"]')!;
    const eastChairs2024Sales = container.querySelector<HTMLElement>('td[aria-label="Select East / Chairs, 2024 / Q1: 150"]')!;
    const eastTablesQ2Profit = container.querySelector<HTMLElement>('td[aria-label="Select East / Tables, 2023 / Q2: 8"]')!;
    const westChairsQ2Profit = container.querySelector<HTMLElement>('td[aria-label="Select West / Chairs, 2023 / Q2: 14"]')!;

    focusEl(east);
    key(east, 'ArrowDown');
    expect(document.activeElement).toBe(west);

    key(west, 'ArrowUp');
    expect(document.activeElement).toBe(east);

    focusEl(eastChairsQ1Profit);
    key(eastChairsQ1Profit, 'ArrowRight');
    expect(document.activeElement).toBe(eastChairs2024Sales);

    key(eastChairs2024Sales, 'ArrowLeft');
    expect(document.activeElement).toBe(eastChairsQ1Profit);

    focusEl(eastTablesQ2Profit);
    key(eastTablesQ2Profit, 'Home');
    expect(document.activeElement).toBe(tables);

    key(tables, 'End');
    expect(document.activeElement).toBe(eastTablesQ2Profit);

    key(eastTablesQ2Profit, 'ArrowUp');
    expect(document.activeElement).toBe(q2);

    key(q2, 'ArrowUp');
    expect(document.activeElement).toBe(year2023);

    key(year2023, 'End', { ctrlKey: true });
    expect(document.activeElement).toBe(westChairsQ2Profit);

    key(westChairsQ2Profit, 'Home', { ctrlKey: true });
    expect(document.activeElement).toBe(year2023);

    focusEl(eastChairsQ1Sales);
    key(eastChairsQ1Sales, 'ArrowUp');
    expect(document.activeElement?.getAttribute('aria-label')).toBe('Select 2023 / Q1');
  });

  it('keeps focus on the activated cell or row across selection re-renders in MatrixVisual, PivotTable, and TableVisual', () => {
    function MatrixHarness() {
      const [selected, setSelected] = React.useState<SelectedFieldValue[]>([]);
      return (
        <div>
          <MatrixVisual
            onDataSelect={(_v, fieldRef, value, _row, extra = []) => {
              const next = [{ fieldRef, value }, ...extra];
              setSelected((cur) => cur.length === next.length
                && cur.every((item, i) => item.fieldRef === next[i].fieldRef && String(item.value) === String(next[i].value))
                ? [] : next);
            }}
            selectedFields={selected}
            visual={matrixVisual}
          />
          <button type="button">Outside</button>
        </div>
      );
    }

    const matrixView = render(<MatrixHarness />);
    const cell = matrixView.container.querySelector<HTMLElement>('td[aria-label="Select East, 2023: 10"]')!;
    focusEl(cell);
    key(cell, 'Enter');
    expect(cell.getAttribute('aria-selected')).toBe('true');
    expect(document.activeElement).toBe(cell);
    key(cell, ' ');
    expect(cell.getAttribute('aria-selected')).toBeNull();
    expect(document.activeElement).toBe(cell);
    matrixView.unmount();

    function PivotHarness() {
      const [selected, setSelected] = React.useState<SelectedFieldValue[]>([]);
      return (
        <PivotTable
          onDataSelect={(_v, fieldRef, value, _row, extra = []) => {
            const next = [{ fieldRef, value }, ...extra];
            setSelected((cur) => cur.length === next.length
              && cur.every((item, i) => item.fieldRef === next[i].fieldRef && String(item.value) === String(next[i].value))
              ? [] : next);
          }}
          selectedFields={selected}
          visual={pivotVisual}
        />
      );
    }

    const pivotView = render(<PivotHarness />);
    const profitCell = pivotView.container.querySelector<HTMLElement>('td[aria-label="Select East / Chairs, 2023 / Q1: 12"]')!;
    focusEl(profitCell);
    key(profitCell, 'Enter');
    expect(profitCell.getAttribute('aria-selected')).toBe('true');
    expect(document.activeElement).toBe(profitCell);
    pivotView.unmount();

    function TableHarness() {
      const [selected, setSelected] = React.useState<{ ref: string; val: string | number } | null>(null);
      return (
        <div>
          <TableVisual
            onDataSelect={(_v, ref, val) => setSelected((cur) => cur?.ref === ref && cur.val === val ? null : { ref, val })}
            selectedFieldRef={selected?.ref}
            selectedValue={selected?.val}
            visual={tableVisual(4)}
          />
          <button type="button">Outside</button>
        </div>
      );
    }

    const tableView = render(<TableHarness />);
    const rows = [...tableView.container.querySelectorAll<HTMLElement>('tbody tr')];
    expect(tabStops(tableView.container)).toEqual([rows[0]]);
    focusEl(rows[0]);
    key(rows[0], 'ArrowDown');
    expect(document.activeElement).toBe(rows[1]);
    key(rows[1], 'Enter');
    expect(rows[1].getAttribute('aria-selected')).toBe('true');
    expect(document.activeElement).toBe(rows[1]);
    const outside = screen.getByRole('button', { name: 'Outside' });
    fireEvent.focusOut(rows[1], { relatedTarget: outside });
    outside.focus();
    expect(tabStops(tableView.container)).toEqual([rows[1]]);
  });

  it('keeps the scroll frame tabbable only when nothing is selectable, and removes it when selectable cells or rows exist', () => {
    const inertTable = render(<TableVisual visual={tableVisual(120)} />);
    expect(inertTable.container.querySelector('figure')?.tabIndex).toBe(0);
    expect(inertTable.container.querySelector('table')?.getAttribute('aria-describedby')).toBeNull();
    inertTable.unmount();

    const nullSelectableTable = render(<TableVisual onDataSelect={vi.fn()} visual={tableVisual(120, Array.from({ length: 120 }, () => null))} />);
    expect(nullSelectableTable.container.querySelector('figure')?.tabIndex).toBe(0);
    nullSelectableTable.unmount();

    const activeTable = render(<TableVisual onDataSelect={vi.fn()} visual={tableVisual(120)} />);
    expect(activeTable.container.querySelector('figure')?.getAttribute('tabindex')).toBeNull();
    expect(tabStops(activeTable.container)).toHaveLength(1);
    activeTable.unmount();

    const inertMatrix = render(<MatrixVisual visual={matrixVisual} />);
    expect(inertMatrix.container.querySelector('.dataviz-matrix-container')?.getAttribute('tabindex')).toBe('0');
    inertMatrix.unmount();

    const largePivot: InterpretedVisual = {
      geometry: {},
      kind: 'matrix',
      name: 'big_pivot',
      roles: {
        column: { data: Array.from({ length: 80 }, () => 2024), ref: 'field:Year' },
        row: { data: Array.from({ length: 80 }, (_, i) => `R${i}`), ref: 'field:Region' },
        row_2: { data: Array.from({ length: 80 }, (_, i) => `C${i}`), ref: 'field:Category' },
        value: { data: Array.from({ length: 80 }, (_, i) => i + 1), ref: 'measure:Sales' },
      },
      supported: true,
      title: 'Big Pivot',
    };
    const inertPivot = render(<PivotTable visual={largePivot} />);
    expect(inertPivot.container.querySelector('figure')?.tabIndex).toBe(0);
    inertPivot.unmount();

    const activePivot = render(<PivotTable onDataSelect={vi.fn()} visual={largePivot} />);
    expect(activePivot.container.querySelector('figure')?.getAttribute('tabindex')).toBeNull();
    expect(tabStops(activePivot.container)).toHaveLength(1);
  });

  it('navigates across windowed rows in PivotTable and TableVisual, clears sticky headers, and never drops focus to document.body on unmount', () => {
    const bigPivot: InterpretedVisual = {
      geometry: {},
      kind: 'matrix',
      name: 'windowed_pivot',
      roles: {
        column: { data: Array.from({ length: 130 }, () => 2024), ref: 'field:Year' },
        row: { data: Array.from({ length: 130 }, (_, i) => `R${String(i).padStart(3, '0')}`), ref: 'field:Region' },
        row_2: { data: Array.from({ length: 130 }, (_, i) => `C${i}`), ref: 'field:Category' },
        value: { data: Array.from({ length: 130 }, (_, i) => i + 1), ref: 'measure:Sales' },
      },
      supported: true,
      title: 'Windowed Pivot',
    };

    const pivotView = render(<PivotTable onDataSelect={vi.fn()} visual={bigPivot} />);
    const pivotFrame = pivotView.container.querySelector<HTMLElement>('figure')!;
    const firstHeader = screen.getByRole('columnheader', { name: 'Select 2024' });
    focusEl(firstHeader);

    key(firstHeader, 'End', { ctrlKey: true });
    expect(document.activeElement?.getAttribute('aria-label')).toContain('R129');
    expect(tabStops(pivotView.container)).toHaveLength(1);

    const topRenderedRowHeader = pivotView.container.querySelector<HTMLElement>('tbody tr:not([aria-hidden]) th[role="rowheader"]')!;
    const topLabelBefore = topRenderedRowHeader.getAttribute('aria-label')!;
    focusEl(topRenderedRowHeader);
    key(topRenderedRowHeader, 'ArrowUp');
    expect(document.activeElement?.tagName).toBe('TH');
    expect(document.activeElement?.getAttribute('role')).toBe('rowheader');
    expect(document.activeElement?.getAttribute('aria-label')).not.toBe(topLabelBefore);

    key(document.activeElement!, 'Home', { ctrlKey: true });
    expect(document.activeElement).toBe(firstHeader);

    const row0Cell = pivotView.container.querySelector<HTMLElement>('td[aria-label="Select R000 / C0, 2024: 1"]')!;
    focusEl(row0Cell);
    pivotFrame.scrollTop = 3000;
    fireEvent.scroll(pivotFrame);
    expect(document.activeElement).not.toBe(document.body);
    expect(pivotView.container.contains(document.activeElement)).toBe(true);
    pivotView.unmount();

    const tableView = render(<TableVisual onDataSelect={vi.fn()} visual={tableVisual(150)} />);
    const tableFrame = tableView.container.querySelector<HTMLElement>('figure')!;
    const stickyTh = tableView.container.querySelector<HTMLElement>('thead th')!;
    const row99 = tableView.container.querySelectorAll<HTMLElement>('tbody tr[data-selectable="true"]')[99];
    focusEl(row99);

    const leftEv = key(row99, 'ArrowLeft');
    expect(leftEv.defaultPrevented).toBe(false);

    key(row99, 'ArrowDown');
    expect(document.activeElement?.textContent).toContain('Row 100');

    tableFrame.scrollTop = 100;
    vi.spyOn(tableFrame, 'getBoundingClientRect').mockReturnValue({ bottom: 150, height: 150, left: 0, right: 300, top: 0, width: 300, x: 0, y: 0, toJSON: () => ({}) });
    vi.spyOn(tableFrame, 'clientHeight', 'get').mockReturnValue(150);
    vi.spyOn(stickyTh, 'getBoundingClientRect').mockReturnValue({ bottom: 30, height: 30, left: 0, right: 300, top: 0, width: 300, x: 0, y: 0, toJSON: () => ({}) });
    const targetRow = [...tableView.container.querySelectorAll<HTMLElement>('tbody tr[data-selectable="true"]')].find((row) => row.textContent?.includes('Row 99'))!;
    vi.spyOn(targetRow, 'getBoundingClientRect').mockReturnValue({ bottom: 40, height: 30, left: 0, right: 300, top: 10, width: 300, x: 0, y: 10, toJSON: () => ({}) });

    key(document.activeElement!, 'ArrowUp');
    expect(document.activeElement).toBe(targetRow);
    expect(tableFrame.scrollTop).toBe(80);

    tableFrame.scrollTop = 4200;
    fireEvent.scroll(tableFrame);
    expect(document.activeElement).not.toBe(document.body);
    expect(tableView.container.contains(document.activeElement)).toBe(true);
  });

  it('loads the next page via useVisualWindow paging when arrowing past the last loaded row and preserves focus', async () => {
    const load = vi.fn<VisualWindow['load']>(async () => ({
      data: { 'field:Order': ['Row 3', 'Row 4'], 'measure:Sales': [30, 40] },
      hasMore: false,
    }));
    const paging: VisualWindow = {
      first: { 'field:Order': ['Row 0', 'Row 1', 'Row 2'], 'measure:Sales': [0, 10, 20] },
      hasMore: true,
      limit: 3,
      load,
      spec: { data_roles: {}, kind: 'table', name: 'orders_table', query: { from_datasource: 'orders', select: [] } },
    };
    const { container } = render(<TableVisual onDataSelect={vi.fn()} paging={paging} visual={tableVisual(3)} />);
    const rows = [...container.querySelectorAll<HTMLElement>('tbody tr[data-selectable="true"]')];
    focusEl(rows[2]);
    key(rows[2], 'ArrowDown');

    await waitFor(() => expect(load).toHaveBeenCalledOnce());
    await waitFor(() => expect(container.querySelectorAll('tbody tr[data-selectable="true"]')).toHaveLength(5));
    expect(document.activeElement?.textContent).toContain('Row 2');

    key(document.activeElement!, 'ArrowDown');
    expect(document.activeElement?.textContent).toContain('Row 3');
  });

  it('keeps a 400+ cell matrix at one tab stop with zero React re-renders per arrow press', () => {
    const rows: string[] = [];
    const cols: string[] = [];
    const vals: number[] = [];
    for (let r = 0; r < 20; r++) {
      for (let c = 0; c < 20; c++) {
        rows.push(`Dept ${r}`);
        cols.push(`M${String(c).padStart(2, '0')}`);
        vals.push(r * 20 + c + 1);
      }
    }
    const largeMatrix: InterpretedVisual = {
      geometry: {},
      kind: 'matrix',
      name: 'employee_hiring_matrix',
      roles: {
        column: { data: cols, ref: 'field:Month' },
        row: { data: rows, ref: 'field:Department' },
        value: { data: vals, ref: 'measure:Hires' },
      },
      supported: true,
      title: 'Employee Hiring',
    };
    const onRender = vi.fn();
    const { container } = render(
      <Profiler id="matrix" onRender={onRender}>
        <MatrixVisual onDataSelect={vi.fn()} visual={largeMatrix} />
      </Profiler>,
    );

    expect(container.querySelectorAll('[data-dv-mark]')).toHaveLength(440);
    expect(tabStops(container)).toHaveLength(1);

    const start = tabStops(container)[0];
    focusEl(start);
    onRender.mockClear();

    for (const move of ['ArrowRight', 'ArrowDown', 'ArrowDown', 'ArrowRight', 'ArrowLeft', 'ArrowUp', 'End', 'Home']) {
      key(document.activeElement!, move);
    }
    key(document.activeElement!, 'End', { ctrlKey: true });
    key(document.activeElement!, 'Home', { ctrlKey: true });

    expect(onRender).not.toHaveBeenCalled();
    expect(tabStops(container)).toHaveLength(1);
  });

  it('converts scaled rects to unscaled scroll offsets on a CSS-scaled canvas, including sticky headers', () => {
    const rect = (left: number, top: number, width: number, height: number): DOMRect => ({
      bottom: top + height,
      height,
      left,
      right: left + width,
      toJSON: () => ({}),
      top,
      width,
      x: left,
      y: top,
    });

    const matrixView = render(<MatrixVisual onDataSelect={vi.fn()} visual={matrixVisual} />);
    const scroller = matrixView.container.querySelector<HTMLElement>('.dataviz-matrix-container')!;
    const col2023 = screen.getByRole('columnheader', { name: 'Select 2023' });
    const col2024 = screen.getByRole('columnheader', { name: 'Select 2024' });
    const west2023 = matrixView.container.querySelector<HTMLElement>('td[aria-label="Select West, 2023: 30"]')!;

    vi.spyOn(scroller, 'offsetHeight', 'get').mockReturnValue(200);
    vi.spyOn(scroller, 'clientHeight', 'get').mockReturnValue(200);
    vi.spyOn(scroller, 'offsetWidth', 'get').mockReturnValue(250);
    vi.spyOn(scroller, 'clientWidth', 'get').mockReturnValue(250);
    vi.spyOn(scroller, 'getBoundingClientRect').mockReturnValue(rect(0, 0, 200, 182));

    vi.spyOn(west2023, 'getBoundingClientRect').mockReturnValue(rect(0, 209.3, 80, 27.3));
    scroller.scrollTop = 0;
    focusEl(col2023);
    key(col2023, 'End', { ctrlKey: true });
    expect(document.activeElement).toBe(west2023);
    expect(scroller.scrollTop).toBe(60);

    scroller.scrollTop = 1000;
    vi.spyOn(col2023, 'getBoundingClientRect').mockReturnValue(rect(0, -910, 80, 27.3));
    key(west2023, 'Home', { ctrlKey: true });
    expect(document.activeElement).toBe(col2023);
    expect(scroller.scrollTop).toBe(0);

    scroller.scrollLeft = 0;
    vi.spyOn(col2024, 'getBoundingClientRect').mockReturnValue(rect(180, 0, 40, 27.3));
    key(col2023, 'ArrowRight');
    expect(document.activeElement).toBe(col2024);
    expect(scroller.scrollLeft).toBe(25);
    matrixView.unmount();

    const tableView = render(<TableVisual onDataSelect={vi.fn()} visual={tableVisual(120)} />);
    const frame = tableView.container.querySelector<HTMLElement>('figure')!;
    const stickyTh = tableView.container.querySelector<HTMLElement>('thead th')!;
    const rows = tableView.container.querySelectorAll<HTMLElement>('tbody tr[data-selectable="true"]');

    vi.spyOn(frame, 'offsetHeight', 'get').mockReturnValue(200);
    vi.spyOn(frame, 'clientHeight', 'get').mockReturnValue(200);
    vi.spyOn(frame, 'getBoundingClientRect').mockReturnValue(rect(0, 0, 300, 100));
    vi.spyOn(stickyTh, 'getBoundingClientRect').mockReturnValue(rect(0, 0, 300, 15));
    vi.spyOn(rows[1], 'getBoundingClientRect').mockReturnValue(rect(0, 5, 300, 15));

    frame.scrollTop = 100;
    focusEl(rows[2]);
    key(rows[2], 'ArrowUp');
    expect(document.activeElement).toBe(rows[1]);
    expect(frame.scrollTop).toBe(80);
  });

  it('keeps focus on a row after End in a paged table, loads at most one page, and allows arrows from a parked container', async () => {
    const load = vi.fn<VisualWindow['load']>(async (_spec, offset) => ({
      data: {
        'field:Order': Array.from({ length: 100 }, (_, i) => `Row ${offset + i}`),
        'measure:Sales': Array.from({ length: 100 }, (_, i) => (offset + i) * 10),
      },
      hasMore: true,
    }));
    const firstRows = Array.from({ length: 500 }, (_, i) => `Row ${i}`);
    const paging: VisualWindow = {
      first: { 'field:Order': firstRows, 'measure:Sales': firstRows.map((_, i) => i * 10) },
      hasMore: true,
      limit: 500,
      load,
      spec: { data_roles: {}, kind: 'table', name: 'orders_table', query: { from_datasource: 'orders', select: [] } },
    };

    const origRemove = Node.prototype.removeChild;
    vi.spyOn(Node.prototype, 'removeChild').mockImplementation(function remove<T extends Node>(this: Node, child: T): T {
      if (child instanceof Element && child.contains(document.activeElement)) {
        fireEvent.focusOut(document.activeElement!, { relatedTarget: null });
      }
      return origRemove.call(this, child) as T;
    });

    function Wrapped({ visual }: { readonly visual: InterpretedVisual }) {
      return (
        <main ref={keepFocusInside}>
          <article className="dv-visual">
            <TableVisual onDataSelect={vi.fn()} paging={paging} visual={visual} />
          </article>
        </main>
      );
    }

    const { container, rerender } = render(<Wrapped visual={tableVisual(500, firstRows)} />);
    const frame = container.querySelector<HTMLElement>('figure')!;
    const rows = container.querySelectorAll<HTMLElement>('tbody tr[data-selectable="true"]');
    expect(rows).toHaveLength(100);

    focusEl(rows[0]);
    key(rows[0], 'ArrowDown');
    key(document.activeElement!, 'ArrowDown');
    expect(document.activeElement?.textContent).toContain('Row 2');

    key(document.activeElement!, 'End');
    expect(document.activeElement?.tagName).toBe('TR');
    expect(document.activeElement?.textContent).toContain('Row 499');
    expect(tabStops(container)).toEqual([document.activeElement]);

    vi.spyOn(frame, 'scrollHeight', 'get').mockReturnValue(15050);
    vi.spyOn(frame, 'clientHeight', 'get').mockReturnValue(300);
    frame.scrollTop = 14700;
    fireEvent.scroll(frame);
    await waitFor(() => expect(load).toHaveBeenCalledOnce());
    await waitFor(() => expect(screen.queryByText('Loading rows…')).toBeNull());
    expect(document.activeElement?.textContent).toContain('Row 499');

    key(document.activeElement!, 'ArrowUp');
    expect(document.activeElement?.textContent).toContain('Row 498');
    key(document.activeElement!, 'Home');
    expect(document.activeElement?.textContent).toContain('Row 0');

    const replaced = Array.from({ length: 10 }, (_, i) => `Batch B ${i}`);
    rerender(<Wrapped visual={tableVisual(10, replaced)} />);
    expect(document.activeElement?.tagName).toBe('TR');
    expect(document.activeElement?.textContent).toContain('Batch B 0');

    rerender(<Wrapped visual={tableVisual(0, [])} />);
    const table = container.querySelector('table')!;
    expect(document.activeElement).toBe(table);

    rerender(<Wrapped visual={tableVisual(5, ['A', 'B', 'C', 'D', 'E'])} />);
    expect(document.activeElement?.tagName).toBe('TR');

    table.setAttribute('tabindex', '-1');
    focusEl(table);
    key(table, 'ArrowDown');
    expect(document.activeElement?.tagName).toBe('TR');
  });
});
