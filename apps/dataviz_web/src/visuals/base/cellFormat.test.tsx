import { cleanup, fireEvent, render, waitFor } from '@testing-library/react';
import { afterEach, expect, test } from 'vitest';
import type { InterpretedVisual } from '../../runtime/types';
import { MatrixVisual } from '../advanced/MatrixVisual';
import { TableVisual } from './TableVisual';
import { cellFormat } from './cellFormat';

afterEach(cleanup);

const bars = { negative: '#990000', positive: '#008844' };
const scale = { max: '#ffffff', min: '#000000' };
const visual: InterpretedVisual = {
  cell_formats: { 'measure:Units': { bars, scale } },
  geometry: {}, kind: 'table', name: 'items', supported: true, title: 'Items',
  roles: {
    category: { data: [1, 2], ref: 'field:Units' },
    value: { data: [2, 4], ref: 'measure:Units' },
  },
};
const spec = {
  data_roles: { value: 'measure:Units' }, kind: 'table', name: 'items',
  query: { group_by: [], select: [{ alias: 'Units', expression: {} }] },
};

test('shares a zero axis across signs and reverses the direction without flipping the scale', () => {
  const paint = cellFormat({ bars, scale }, [-2, 0, 6]);
  expect(paint(-2)?.backgroundImage).toContain('#990000 0%, #990000 25%');
  expect(paint(6)?.backgroundImage).toContain('#008844 25%, #008844 100%');
  expect(paint(0)?.backgroundImage).toBeUndefined();
  expect(paint(-2)).toMatchObject({ backgroundColor: 'rgb(0, 0, 0)', color: '#ffffff' });
  expect(paint(6)).toMatchObject({ backgroundColor: 'rgb(255, 255, 255)', color: '#172536' });
  const reversed = cellFormat({ bars: { positive: bars.positive, reverse: true } }, [-4, -2]);
  expect(reversed(-2)?.backgroundImage).toContain('to left, transparent 50%, #008844 50%, #008844 100%');
});

test('uses the midpoint for ties, includes only explicit nulls as zero when requested and rejects unsafe colors', () => {
  const paint = cellFormat({ bars, scale }, [null, 2, '2', Infinity]);
  expect(paint('2')?.backgroundColor).toBe('rgb(128, 128, 128)');
  for (const value of [undefined, null, '', false, NaN, Infinity]) {expect(paint(value)).toBeNull();}
  const zero = cellFormat({ bars, scale: { ...scale, null_as_zero: true } }, [null, 2]);
  expect(zero(null)).toEqual({ backgroundColor: 'rgb(0, 0, 0)', color: '#ffffff' });
  expect(zero(undefined)).toBeNull();
  expect(cellFormat({ bars }, [0])(0)).toBeNull();
  expect(cellFormat({ bars: { positive: 'url(bad)' }, scale: { ...scale, min: '#abc' } }, [1])(1)).toBeNull();
});

test('formats only matching detail refs, leaving selection and totals visible', async () => {
  const totalsSource = { first: {}, load: async () => [{ 'measure:Units': [6] }], spec };
  const view = render(<TableVisual selectedFieldRef="field:Units" selectedValue={2} totalsSource={totalsSource}
    visual={{ ...visual, totals: { columns: [], rows: [0] } }} />);
  await view.findByText('6');
  const cells = view.container.querySelectorAll<HTMLTableCellElement>('tbody td');
  expect(cells[1].style.backgroundImage).toContain('linear-gradient');
  expect(cells[1].style.backgroundColor).toBe('rgb(0, 0, 0)');
  expect(cells[0].style.backgroundColor).toBe('');
  expect(cells[3].closest('tr')?.getAttribute('aria-selected')).toBe('true');
  expect(cells[3].style.backgroundColor).toBe('');
  expect(view.getByText('6').style.backgroundImage).toBe('');
});

test('formats a single measure across a simple matrix without requested totals', () => {
  const matrix = { ...visual, kind: 'matrix', roles: {
    row: { data: ['A', 'A'], ref: 'field:Item' },
    column: { data: ['East', 'West'], ref: 'field:Region' },
    value: visual.roles.value,
  } };
  const view = render(<MatrixVisual visual={matrix} />);
  expect(view.getByText('2', { selector: 'tbody td' }).style.backgroundImage).toContain('linear-gradient');
  expect(view.getByText('4', { selector: 'tbody td' }).style.backgroundColor).toBe('rgb(255, 255, 255)');
  expect(view.container.querySelector('tfoot')).toBeNull();
  view.rerender(<MatrixVisual visual={{ ...matrix, cell_formats: {} }} />);
  expect(view.container.querySelector('tfoot')).not.toBeNull();
});

test('layers bars over the existing measure tint and keeps its text contrast', () => {
  const tinted = { ...visual, roles: { ...visual.roles, color: visual.roles.value } };
  const view = render(<TableVisual visual={{ ...tinted, cell_formats: {} }} />);
  const { backgroundColor, color } = view.getByText('4').style;
  expect(backgroundColor).toBeTruthy();
  view.rerender(<TableVisual visual={{ ...tinted, cell_formats: { 'measure:Units': { bars } } }} />);
  const cell = view.getByText('4');
  expect(cell.style.backgroundImage).toContain('linear-gradient');
  expect(cell.style.backgroundColor).toBe(backgroundColor);
  expect(cell.style.color).toBe(color);
});

test('waits for the complete domain before coloring paged results', async () => {
  const limited = { ...visual, row_limited: true };
  const view = render(<TableVisual visual={limited} />);
  const cell = () => view.container.querySelectorAll<HTMLTableCellElement>('tbody td')[3];
  expect(cell().style.backgroundColor).toBe('');
  const load = async () => ({ data: { 'field:Units': [3], 'measure:Units': [6] }, hasMore: false });
  view.rerender(<TableVisual paging={{ first: {}, hasMore: true, limit: 2, load, spec }} visual={limited} />);
  expect(cell().style.backgroundImage).toBe('');
  fireEvent.click(view.getByRole('button'));
  await waitFor(() => expect(cell().style.backgroundColor).toBe('rgb(128, 128, 128)'));
});
