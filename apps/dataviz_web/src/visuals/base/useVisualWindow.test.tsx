import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, test, vi } from 'vitest';
import type { InterpretedVisual } from '../../runtime/types';
import type { VisualWindow } from './types';
import { TableVisual } from './TableVisual';

afterEach(cleanup);

const table = (names: readonly string[]): InterpretedVisual => ({
  geometry: {},
  kind: 'table',
  name: 'products',
  roles: { column: { data: [...names], ref: 'field:Product' } },
  supported: true,
  title: 'Products',
});

test('keeps the scroll when a selection brings back the same rows and starts over when they change', () => {
  const paging = { first: {}, hasMore: true, limit: 60, load: vi.fn(() => new Promise(() => {})), spec: {} } as unknown as VisualWindow;
  const names = Array.from({ length: 60 }, (_, index) => `Product ${index}`);
  const view = (rows: readonly string[]) => <TableVisual paging={{ ...paging, first: {} } as unknown as VisualWindow} visual={table(rows)} />;
  const { rerender } = render(view(names));
  const frame = screen.getByRole('figure');
  frame.scrollTop = 600;
  fireEvent.scroll(frame);
  rerender(view(names));
  expect(frame.scrollTop).toBe(600);
  rerender(view([...names].sort()));
  expect(frame.scrollTop).toBe(0);
});
