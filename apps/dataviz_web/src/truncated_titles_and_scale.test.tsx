import { cleanup, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import { createAuthoringDocument } from './authoring/seed';
import { VisualAuthoringEditor } from './authoring/VisualAuthoringEditor';
import { AgentPanel } from './authoring/AgentPanel';
import { HierarchyNavigatorVisual } from './visuals/advanced/HierarchyNavigatorVisual';
import { MapVisualAdvanced } from './visuals/advanced/MapVisualAdvanced';
import { RowLimitHint } from './visuals/base/RowLimitHint';
import { SlicerVisual } from './visuals/base/SlicerVisual';
import { TableVisual } from './visuals/base/TableVisual';
import { RowCards } from './visuals/base/RowCards';
import type { InterpretedVisual } from './runtime/types';

beforeEach(() => { document.documentElement.lang = 'en'; window.localStorage.setItem('dataviz-demo-lang', 'en'); });
afterEach(() => { cleanup(); vi.restoreAllMocks(); window.localStorage.clear(); });

const baseVisual = (overrides: Partial<InterpretedVisual>): InterpretedVisual => ({
  geometry: { height: 240, width: 320, x: 0, y: 0 },
  kind: 'table',
  name: 'v1',
  roles: {},
  supported: true,
  title: 'Long title for narrow viewports',
  ...overrides,
});

test('table cells, captions, compact metrics and row limit hints expose full text via title', () => {
  const longText = 'Very long customer segment name that truncates with ellipsis';
  const { container } = render(
    <RowLimitHint rows={1200}>
      <TableVisual visual={baseVisual({
        roles: { x_axis: { data: [longText], ref: 'field:Segment' } },
        title: 'Customer Segments Breakdown',
      })} />
    </RowLimitHint>,
  );
  expect(container.querySelector('caption')?.getAttribute('title')).toBe('Customer Segments Breakdown');
  expect(screen.getByText(longText).getAttribute('title')).toBe(longText);
  const note = screen.getByRole('note');
  expect(note.getAttribute('title')).toBe(note.textContent);

  cleanup();
  render(<TableVisual visual={baseVisual({
    geometry: { height: 28, width: 120, x: 0, y: 0 },
    title: 'Compact Banner Title',
  })} />);
  expect(screen.getByRole('note').getAttribute('title')).toBe('Compact Banner Title');
});

test('slicer dropdown and parameter checkboxes expose option titles', () => {
  render(<SlicerVisual onFilterChange={vi.fn()} visual={baseVisual({
    kind: 'slicer',
    roles: {
      filter_target: { data: ['North America', 'Latin America'], ref: 'field:Region' },
      value: { data: ['North America'], ref: 'parameter:SelectedRegion' },
    },
    title: 'Region',
  })} />);
  expect(screen.getByText('North America').closest('label')?.getAttribute('title')).toBe('North America');
  expect(screen.getByText('North America').closest('label')?.className).toBe('dv-slicer-option');

  cleanup();
  render(<SlicerVisual onFilterChange={vi.fn()} visual={baseVisual({
    kind: 'slicer',
    roles: { filter_target: { data: ['North', 'South'], ref: 'field:Region' } },
    selection_mode: 'multi',
    slicer_style: 'dropdown',
    title: 'Region',
  })} />);
  expect(screen.getByRole('button', { name: 'Region: All' }).getAttribute('title')).toBe('All');
});

test('hierarchy nodes, map headings, row cards and editor chrome expose full text via title', () => {
  render(<HierarchyNavigatorVisual
    navigator={{
      data: { idField: 'id', labelField: 'name', parentField: 'parent', pathFields: [] },
      geometry: { height: 240, width: 200, x: 0, y: 0 },
      kind: 'hierarchy',
      mode: 'recursive',
      navigationId: 'nav-1',
      pageId: 'Overview',
      pathSeparator: '/',
      searchable: false,
      selectionParameters: { path: [] },
      sourceSelection: { listen: false },
      sourceVisualId: 'v1',
    }}
    onSelect={vi.fn()}
    results={{ 'field:id': ['1'], 'field:name': ['Enterprise Division'], 'field:parent': [''] }}
    sourceRoles={{}}
  />);
  expect(screen.getByRole('button', { name: 'Enterprise Division' }).getAttribute('title')).toBe('Enterprise Division');

  cleanup();
  render(<MapVisualAdvanced initialAtlas={null} visual={baseVisual({
    kind: 'map',
    roles: { entity: { data: [{ location: 'Unknownland' }], ref: 'entity:Places' } },
    title: 'Regional Sales Coverage',
  })} />);
  expect(screen.getByRole('heading', { name: 'Regional Sales Coverage' }).getAttribute('title')).toBe('Regional Sales Coverage');
  const loc = document.querySelector<HTMLElement>('.dataviz-map-placeholder-locations')!;
  expect(loc.getAttribute('title')).toBe(loc.textContent);

  cleanup();
  render(<RowCards visual={baseVisual({
    kind: 'multi_row_card',
    roles: { row: { data: ['East'], ref: 'field:Region' }, value: { data: [120], ref: 'measure:Sales' } },
    title: 'Regional KPI Summary',
  })} />);
  expect(screen.getByRole('heading', { name: 'Regional KPI Summary' }).getAttribute('title')).toBe('Regional KPI Summary');

  cleanup();
  render(<AgentPanel
    onApply={vi.fn()}
    onCollapse={vi.fn()}
    onPlan={vi.fn(() => true)}
    onReject={vi.fn()}
    proposal={null}
    referencedVisual={{ id: 'v1', intent: 'bar', name: 'sales', title: 'Quarterly Revenue by Region' }}
  />);
  const refLabel = document.querySelector<HTMLElement>('.dv-agent-reference-label')!;
  expect(refLabel.getAttribute('title')).toContain('Quarterly Revenue by Region (bar)');

  cleanup();
  const doc = createAuthoringDocument();
  render(<VisualAuthoringEditor initialDocument={doc} projectName="Quarterly Executive Sales Report" />);
  expect(document.querySelector('.dv-document-title strong')?.getAttribute('title')).toBe('Quarterly Executive Sales Report');
  const csvNote = document.querySelector<HTMLElement>('.dv-csv-import small')!;
  expect(csvNote.getAttribute('title')).toBe(csvNote.textContent);
  const canvas = document.querySelector<HTMLElement>('.dv-authoring-canvas')!;
  expect(Number(canvas.style.getPropertyValue('--dv-canvas-scale'))).toBeGreaterThan(0);
});
