import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import { createAuthoringDocument } from '../src/authoring/seed';
import { getHeadVersion } from '../src/authoring/versioning';
import { loadDraft } from '../src/authoring/storage';
import { FiltersPanel, filterValuesFromDraft, parseFilterOperand } from '../src/authoring/FiltersPanel';

beforeEach(() => { window.localStorage.setItem('dataviz-demo-lang', 'es'); });
afterEach(() => {
  cleanup();
  window.localStorage.clear();
});

describe('parseFilterOperand', () => {
  it('emits typed JSON scalars and keeps zero, false and empty string distinct from null', () => {
    expect(parseFilterOperand('0', 'integer')).toEqual({ ok: true, value: 0 });
    expect(parseFilterOperand('false', 'boolean')).toEqual({ ok: true, value: false });
    expect(parseFilterOperand('', 'string')).toEqual({ ok: true, value: '' });
    expect(parseFilterOperand('0.10', 'decimal')).toEqual({ ok: true, value: 0.1 });
    expect(parseFilterOperand('-0.0', 'decimal')).toEqual({ ok: true, value: 0 });
    expect(parseFilterOperand('2024-02-29', 'date')).toEqual({ ok: true, value: '2024-02-29' });
  });

  it('rejects inputs that would otherwise be sent untyped or lose precision', () => {
    for (const [text, type] of [
      ['', 'integer'],
      ['1.5', 'integer'],
      ['9007199254740993', 'integer'],
      ['1e3', 'decimal'],
      ['0.1000000000000000055', 'decimal'],
      ['2026-02-30', 'date'],
      ['2026-1-01', 'date'],
      ['yes', 'boolean'],
      ['2026-01-01T00:00:00', 'datetime'],
    ] as const) {
      expect(parseFilterOperand(text, type).ok, `${type}:${text}`).toBe(false);
    }
  });

  it('validates range order and keeps list items verbatim', () => {
    expect(filterValuesFromDraft('between', ['10', '2'], 'integer')).toHaveProperty('error');
    expect(filterValuesFromDraft('between', ['2026-01-01', '2026-03-31'], 'date')).toEqual({ values: ['2026-01-01', '2026-03-31'] });
    expect(filterValuesFromDraft('not_in', ['Norte', 'Sur, Este'], 'string')).toEqual({ values: ['Norte', 'Sur, Este'] });
    expect(filterValuesFromDraft('is_null', ['ignored'], 'decimal')).toEqual({ values: [] });
  });
});

function headFilters(storageKey: string) {
  return getHeadVersion(loadDraft(window.localStorage, storageKey)!).model.filters;
}

async function filtersRegion(storageKey: string) {
  render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey={storageKey} />);
  const region = screen.getByRole('region', { name: 'Filtros' }) as HTMLElement;
  await within(region).findByLabelText('Campo del filtro');
  return region;
}

const addToReport = (region: HTMLElement) => within(
  within(region).getByText('Filtros de todas las páginas').closest('details') as HTMLElement,
).getByRole('button', { name: 'Agregar campos de datos…' }) as HTMLButtonElement;

describe('FiltersPanel typed authoring', () => {
  it('labels boolean choices in English while keeping the operand values', () => {
    const model = createAuthoringDocument().versions[0].model;
    model.entities[0].fields = [{ name: 'Active', data_type: 'boolean' }];
    const previous = document.documentElement.lang;
    document.documentElement.lang = 'en';
    try {
      render(<FiltersPanel activePageId={null} canAuthor model={model} onAddFilter={vi.fn()}
        onRemoveFilter={vi.fn()} onUpdateFilter={vi.fn()} selectedVisualId={null} />);
      const select = screen.getByLabelText<HTMLSelectElement>('Filter value');
      expect([...select.options].map(option => [option.value, option.text])).toEqual([
        ['', 'Choose…'], ['true', 'true'], ['false', 'false'],
      ]);
    } finally {
      document.documentElement.lang = previous;
    }
  });

  it('blocks an inverted decimal range before any operation and commits typed numbers once fixed', async () => {
    const region = await filtersRegion('typed-range');
    fireEvent.change(within(region).getByLabelText('Campo del filtro'), { target: { value: 'sales.Sales' } });
    fireEvent.change(within(region).getByLabelText('Operador del filtro'), { target: { value: 'between' } });
    fireEvent.change(within(region).getByLabelText('Inicio del rango'), { target: { value: '100.5' } });
    fireEvent.change(within(region).getByLabelText('Fin del rango'), { target: { value: '50' } });

    expect(region.querySelector('#dv-filter-error')?.textContent).toContain('inicio del rango');
    expect(addToReport(region).disabled).toBe(true);
    expect(loadDraft(window.localStorage, 'typed-range')).toBeNull();

    fireEvent.change(within(region).getByLabelText('Fin del rango'), { target: { value: '200' } });
    fireEvent.click(addToReport(region));

    const [filter] = headFilters('typed-range');
    expect(filter.operator).toBe('between');
    expect(filter.values).toEqual([100.5, 200]);
    expect(filter.target).toMatchObject({ entity: 'sales', kind: 'field_ref', name: 'Sales' });
  });

  it('authors null checks without operands and lists with one row per value', async () => {
    const region = await filtersRegion('typed-null-list');
    fireEvent.change(within(region).getByLabelText('Campo del filtro'), { target: { value: 'sales.OrderDate' } });
    fireEvent.change(within(region).getByLabelText('Operador del filtro'), { target: { value: 'is_null' } });
    expect(within(region).queryByLabelText('Valor del filtro')).toBeNull();
    fireEvent.click(addToReport(region));

    fireEvent.change(within(region).getByLabelText('Campo del filtro'), { target: { value: 'sales.Region' } });
    fireEvent.change(within(region).getByLabelText('Operador del filtro'), { target: { value: 'not_in' } });
    fireEvent.change(within(region).getByLabelText('Valor 1 de la lista'), { target: { value: 'Norte' } });
    fireEvent.click(within(region).getByRole('button', { name: 'Agregar valor' }));
    fireEvent.change(within(region).getByLabelText('Valor 2 de la lista'), { target: { value: 'Sur, Este' } });
    fireEvent.click(addToReport(region));

    const filters = headFilters('typed-null-list');
    expect(filters.map(({ operator, values }) => ({ operator, values }))).toEqual([
      { operator: 'is_null', values: [] },
      { operator: 'not_in', values: ['Norte', 'Sur, Este'] },
    ]);
  });

  it('keeps an invalid range draft and its error across collapse', async () => {
    const region = await filtersRegion('typed-collapse');
    fireEvent.change(within(region).getByLabelText('Campo del filtro'), { target: { value: 'sales.OrderDate' } });
    fireEvent.change(within(region).getByLabelText('Operador del filtro'), { target: { value: 'between' } });
    fireEvent.change(within(region).getByLabelText('Inicio del rango'), { target: { value: '2026-03-01' } });

    fireEvent.click(screen.getByRole('button', { name: 'Minimizar filtros' }));
    fireEvent.click(screen.getByRole('button', { name: 'Expandir filtros' }));
    const reopened = screen.getByRole('region', { name: 'Filtros' }) as HTMLElement;
    expect((await within(reopened).findByLabelText('Inicio del rango') as HTMLInputElement).value).toBe('2026-03-01');
    expect(reopened.querySelector('#dv-filter-error')?.textContent).toContain('Falta un valor');
    expect(addToReport(reopened).disabled).toBe(true);
  });
});

describe('FiltersPanel draft retention on refused commits', () => {
  it('keeps typed values through refusal and pending saves, clearing only after canonical confirmation', () => {
    const model = createAuthoringDocument().versions[0].model;
    const results = [false, true];
    const onAddFilter = vi.fn(() => results.shift());
    const { rerender } = render(
      <FiltersPanel activePageId={null} canAuthor model={model} onAddFilter={onAddFilter}
        onRemoveFilter={vi.fn()} onUpdateFilter={vi.fn()} selectedVisualId={null} />,
    );
    const value = screen.getByLabelText('Valor del filtro') as HTMLInputElement;
    fireEvent.change(value, { target: { value: 'Norte' } });
    const add = within(screen.getByText('Filtros de todas las páginas').closest('details') as HTMLElement).getByRole('button', { name: 'Agregar campos de datos…' });

    fireEvent.click(add);
    expect(onAddFilter).toHaveBeenCalledOnce();
    expect((screen.getByLabelText('Valor del filtro') as HTMLInputElement).value).toBe('Norte');

    fireEvent.click(add);
    expect(onAddFilter).toHaveBeenLastCalledWith(expect.objectContaining({ operator: 'eq', values: ['Norte'] }));
    expect((screen.getByLabelText('Valor del filtro') as HTMLInputElement).value).toBe('Norte');
    const saved = onAddFilter.mock.calls[1][0];
    rerender(
      <FiltersPanel activePageId={null} canAuthor model={{ ...model, filters: [...model.filters, saved] }} onAddFilter={onAddFilter}
        onRemoveFilter={vi.fn()} onUpdateFilter={vi.fn()} selectedVisualId={null} />,
    );
    expect((screen.getByLabelText('Valor del filtro') as HTMLInputElement).value).toBe('');
  });
});
