import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { InterpretedVisual, RenderPlan } from '../../runtime/types';
import { MatrixVisual } from '../advanced/MatrixVisual';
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
      metadata: { diagnostics: diagnostic ? [{ kind: 'visual', name: 'other', reason: 'opaque expression' }, { kind: 'visual', name: 'v', reason: diagnostic }] : [] },
      schema_version: '2.1.0', visuals: [{ data_roles: {}, kind: 'bar', name: 'v', title: 'Sales' }],
    } as unknown as RenderPlan;
    const { container, unmount } = render(<>{renderPlan(plan, { schema_version: '2.0.0', visuals: { v: { reason, status: 'data_unavailable' } } } as never)}</>);
    const text = container.querySelector('[role="note"] p span')?.textContent;
    expect(container.querySelector('p')?.title).toBe(`Sales: ${text}`);
    unmount();
    return text;
  };

  it.each([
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
