import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import { createAuthoringDocument } from '../src/authoring/seed';
import { getHeadVersion } from '../src/authoring/versioning';
import { loadDraft } from '../src/authoring/storage';
import { FiltersPanel } from '../src/authoring/FiltersPanel';
import { validateCanonicalSemanticModel } from '../src/authoring/types';

beforeEach(() => { window.localStorage.setItem('dataviz-demo-lang', 'es'); });

afterEach(() => {
  cleanup();
  window.localStorage.clear();
});

const inspector = () => screen.getByRole('complementary', { name: 'Propiedades y modelo' });

function headFilters(storageKey: string) {
  const saved = loadDraft(window.localStorage, storageKey)!;
  return getHeadVersion(saved).model.filters;
}

async function addReportFilter(storageKey: string) {
  render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey={storageKey} />);
  const filtros = screen.getByRole('region', { name: 'Filtros' }) as HTMLElement;
  const campo = await within(filtros).findByLabelText('Campo del filtro') as HTMLSelectElement;
  fireEvent.click(campo, { target: { value: 'sales.Region' } } as never);
  const form = filtros.querySelector('.dv-filter-form')!;
  fireEvent.change(campo, { target: { value: 'sales.Region' } });
  fireEvent.change(within(form as HTMLElement).getByLabelText('Operador del filtro'), { target: { value: 'eq' } });
  fireEvent.change(within(form as HTMLElement).getByLabelText('Valor del filtro'), { target: { value: 'Norte' } });
  const reportSection = within(filtros).getByText('Filtros de todas las páginas').closest('details')!;
  fireEvent.click(within(reportSection as HTMLElement).getByRole('button', { name: 'Agregar campos de datos…' }));
  return filtros;
}

describe('Panel de filtros con alcances y permisos', () => {
  it('agrega un filtro de reporte con campo, operador y valor', async () => {
    await addReportFilter('filters-report');

    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
    const [filter] = headFilters('filters-report');
    expect(filter.name).toBe('Region_eq_report');
    expect(filter.operator).toBe('eq');
    expect(filter.values).toEqual(['Norte']);
    expect(filter.applies_to).toEqual([]);
  });

  it('un filtro del visual seleccionado queda alcanzado por applies_to', async () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey="filters-visual" />);
    fireEvent.click(within(inspector()).getByRole('button', { name: 'Barras' }));
    const filtros = screen.getByRole('region', { name: 'Filtros' }) as HTMLElement;
    await within(filtros).findByLabelText('Campo del filtro');
    const visualSection = within(filtros).getByText('Filtros de este visual').closest('details')!;
    fireEvent.click(within(visualSection as HTMLElement).getByRole('button', { name: 'Agregar campos de datos…' }));

    const [filter] = headFilters('filters-visual');
    expect(filter.applies_to).toEqual(['visual:visual-1']);
  });

  it('el ojo y el candado alteran los permisos del visualizador con versiones', async () => {
    await addReportFilter('filters-flags');
    const filtros = screen.getByRole('region', { name: 'Filtros' }) as HTMLElement;
    const eye = within(filtros).getByRole('button', { name: /Visibilidad del filtro Region_eq_report/ });
    const lock = within(filtros).getByRole('button', { name: /Bloqueo del filtro Region_eq_report/ });
    expect(eye.getAttribute('aria-pressed')).toBe('true');
    expect(lock.getAttribute('aria-pressed')).toBe('false');

    fireEvent.click(eye);
    fireEvent.click(lock);

    const [filter] = headFilters('filters-flags');
    expect(filter.viewer_hidden).toBe(true);
    expect(filter.viewer_locked).toBe(true);
    expect(screen.getByText(/Versión de trabajo v4/)).toBeTruthy();
  });

  it('ocultar o bloquear un filtro de contexto conserva su marca', () => {
    const { model } = getHeadVersion(createAuthoringDocument());
    const filter = {
      applies_to: [], context: true, name: 'recent', operator: 'eq' as const,
      target: { entity: 'sales', kind: 'field_ref' as const, name: 'Region' }, values: ['Norte'],
    };
    const marked = validateCanonicalSemanticModel({ ...model, filters: [filter] });
    const onUpdateFilter = vi.fn();
    render(<FiltersPanel
      activePageId={null}
      canAuthor
      model={marked}
      onAddFilter={vi.fn()}
      onRemoveFilter={vi.fn()}
      onUpdateFilter={onUpdateFilter}
      selectedVisualId={null}
    />);
    fireEvent.click(screen.getByRole('button', { name: /Bloqueo del filtro recent/ }));
    expect(onUpdateFilter).toHaveBeenCalledWith({ ...filter, viewer_locked: true });
    expect(() => validateCanonicalSemanticModel({ ...model, filters: [{ ...filter, context: 'true' }] }))
      .toThrow('filter.context must be a boolean');
  });

  it('sin permiso de autoría no se pueden agregar filtros ni alternar permisos', async () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} permissions={['consume']} />);
    const filtros = screen.getByRole('region', { name: 'Filtros' }) as HTMLElement;
    const campo = await within(filtros).findByLabelText('Campo del filtro') as HTMLSelectElement;
    expect(campo.disabled).toBe(true);
    const reportSection = within(filtros).getByText('Filtros de todas las páginas').closest('details')!;
    expect((within(reportSection as HTMLElement).getByRole('button', { name: 'Agregar campos de datos…' }) as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByText(/Versión de trabajo v1/)).toBeTruthy();
  });

  it('carga FiltersPanel solo al expandir, soporta error/reintento y preserva el borrador al minimizar y reabrir', async () => {
    let calls = 0;
    const loadFiltersPanel = vi.fn(() => {
      calls += 1;
      if (calls === 1) {
        return Promise.reject(new Error('network error'));
      }
      return Promise.resolve({ FiltersPanel });
    });

    render(
      <VisualAuthoringEditor
        defaultCollapsedPanes={['filters']}
        initialDocument={createAuthoringDocument()}
        loadFiltersPanel={loadFiltersPanel}
      />,
    );
    expect(loadFiltersPanel).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole('button', { name: 'Expandir filtros' }));
    expect(loadFiltersPanel).toHaveBeenCalledOnce();

    const filtros = screen.getByRole('region', { name: 'Filtros' }) as HTMLElement;
    await waitFor(() => expect(within(filtros).getByRole('alert').textContent).toContain('No se pudo cargar el panel de filtros.'));

    fireEvent.click(within(filtros).getByRole('button', { name: 'Reintentar' }));
    expect(loadFiltersPanel).toHaveBeenCalledTimes(2);

    const valorInput = await within(filtros).findByLabelText('Valor del filtro') as HTMLInputElement;
    const operadorSelect = within(filtros).getByLabelText('Operador del filtro') as HTMLSelectElement;
    fireEvent.change(operadorSelect, { target: { value: 'contains' } });
    fireEvent.change(valorInput, { target: { value: 'Borrador persistente' } });

    fireEvent.click(screen.getByRole('button', { name: 'Minimizar filtros' }));
    expect(screen.queryByRole('region', { name: 'Filtros' })).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: 'Expandir filtros' }));
    const reopened = screen.getByRole('region', { name: 'Filtros' }) as HTMLElement;
    expect((within(reopened).getByLabelText('Operador del filtro') as HTMLSelectElement).value).toBe('contains');
    expect((within(reopened).getByLabelText('Valor del filtro') as HTMLInputElement).value).toBe('Borrador persistente');
    expect(loadFiltersPanel).toHaveBeenCalledTimes(2);
  });
});

describe('Paneles minimizables y zoom con Ctrl+rueda', () => {
  it('minimiza y expande los paneles de datos, filtros y visualizaciones', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    const panes = document.querySelector('.dv-right-panes')!;

    fireEvent.click(screen.getByRole('button', { name: 'Minimizar datos' }));
    expect(within(panes as HTMLElement).getByRole('button', { name: 'Expandir datos' })).toBeTruthy();
    fireEvent.click(within(panes as HTMLElement).getByRole('button', { name: 'Expandir datos' }));
    expect(within(panes as HTMLElement).getByRole('button', { name: 'Minimizar datos' })).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Minimizar filtros' }));
    fireEvent.click(within(panes as HTMLElement).getByRole('button', { name: 'Expandir filtros' }));
    expect(within(panes as HTMLElement).getByRole('button', { name: 'Minimizar filtros' })).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Minimizar visualizaciones' }));
    fireEvent.click(within(panes as HTMLElement).getByRole('button', { name: 'Expandir visualizaciones' }));
    expect(screen.getByRole('complementary', { name: 'Propiedades y modelo' })).toBeTruthy();
  });

  it('Ctrl+rueda sobre el lienzo cambia el zoom', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    const viewport = document.querySelector('.dv-authoring-canvas-viewport')!;
    expect(screen.getByText('80%')).toBeTruthy();

    fireEvent.wheel(viewport, { ctrlKey: true, deltaY: -100 });
    expect(screen.getByText('88%')).toBeTruthy();

    fireEvent.wheel(viewport, { deltaY: -100 });
    expect(screen.getByText('88%')).toBeTruthy();
  });
});
