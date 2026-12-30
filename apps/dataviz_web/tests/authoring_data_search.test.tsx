import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import { createAuthoringDocument } from '../src/authoring/seed';

afterEach(cleanup);

describe('Data pane search', () => {
  it('finds fields and metrics without changing the dashboard', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    const pane = within(screen.getByRole('region', { name: 'Datos y campos' }));
    fireEvent.change(pane.getByRole('searchbox', { name: 'Buscar campos y métricas' }), { target: { value: '  pRoFiT  ' } });
    expect(pane.getAllByText('Profit')).toHaveLength(2);
    expect(pane.queryByText('Region')).toBeNull();
    expect(pane.queryByText('Orders')).toBeNull();
    expect(screen.getByText(/Versión de trabajo v1/)).toBeTruthy();
    fireEvent.click(pane.getByRole('button', { name: 'Limpiar búsqueda' }));
    expect(pane.getByText('Region')).toBeTruthy();
    expect(pane.getByText('Orders')).toBeTruthy();
    expect(document.activeElement).toBe(pane.getByRole('searchbox'));
  });

  it('matches accented field names and table names while excluding hidden fields', () => {
    const doc = createAuthoringDocument();
    doc.versions[0].model.entities[0].fields.push(
      { data_type: 'string', name: 'Región' },
      { data_type: 'string', hidden: true, name: 'Region_internal' },
    );
    render(<VisualAuthoringEditor initialDocument={doc} />);
    const pane = within(screen.getByRole('region', { name: 'Datos y campos' }));
    const search = pane.getByRole('searchbox');
    fireEvent.change(search, { target: { value: 'REGION' } });
    expect(pane.getByText('Región')).toBeTruthy();
    expect(pane.queryByText('Region_internal')).toBeNull();
    fireEvent.change(search, { target: { value: 'sales' } });
    expect(pane.getByText('OrderDate')).toBeTruthy();
    expect(pane.queryByText('Region_internal')).toBeNull();
  });

  it('offers recovery for no matches and preserves the query when the pane is minimized', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} permissions={['consume']} />);
    fireEvent.change(screen.getByRole('searchbox'), { target: { value: 'missing field' } });
    expect(screen.getByText('No hay campos ni métricas que coincidan.')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Minimizar datos' }));
    fireEvent.click(screen.getByRole('button', { name: 'Expandir datos' }));
    expect((screen.getByRole('searchbox') as HTMLInputElement).value).toBe('missing field');
    fireEvent.click(screen.getByRole('button', { name: 'Limpiar búsqueda' }));
    expect(screen.queryByText('No hay campos ni métricas que coincidan.')).toBeNull();
  });

  it('supports Escape key to clear search and blur, keeping focus predictable', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    const pane = within(screen.getByRole('region', { name: 'Datos y campos' }));
    const searchbox = pane.getByRole('searchbox', { name: 'Buscar campos y métricas' });
    searchbox.focus();

    fireEvent.change(searchbox, { target: { value: 'Profit' } });
    expect(pane.queryByText('Region')).toBeNull();

    fireEvent.keyDown(searchbox, { key: 'Escape' });
    expect((searchbox as HTMLInputElement).value).toBe('');
    expect(pane.getByText('Region')).toBeTruthy();
    expect(document.activeElement).toBe(searchbox);

    fireEvent.keyDown(searchbox, { key: 'Escape' });
    expect(document.activeElement).not.toBe(searchbox);
  });

  it('provides accessible field disambiguation, type titles, and live status announcement', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    const pane = within(screen.getByRole('region', { name: 'Datos y campos' }));

    const regionItem = pane.getByText('Region').closest('li');
    expect(regionItem?.getAttribute('title')).toBe('sales.Region');
    expect(regionItem?.getAttribute('aria-label')).toBe('Region (sales, texto)');

    const typeBadge = regionItem?.querySelector('.dv-field-type');
    expect(typeBadge?.getAttribute('aria-hidden')).toBe('true');
    expect(typeBadge?.getAttribute('title')).toBe('Texto');

    const searchbox = pane.getByRole('searchbox', { name: 'Buscar campos y métricas' });
    fireEvent.change(searchbox, { target: { value: 'Profit' } });

    const statusLive = pane.getByRole('status');
    expect(statusLive.textContent).toMatch(/1 campo y 1 métrica encontrados/);
  });

  it('names every canonical field type accurately', () => {
    const doc = createAuthoringDocument();
    doc.versions[0].model.entities[0].fields.push(
      { data_type: 'integer', name: 'Qty' },
      { data_type: 'boolean', name: 'Active' },
      { data_type: 'datetime', name: 'Created' },
      { data_type: 'time', name: 'Start' },
      { data_type: 'binary', name: 'Content' },
      { data_type: 'unknown', name: 'MissingType' },
      { data_type: 'variant', name: 'Mixed' },
      { name: 'Unspecified' },
    );
    render(<VisualAuthoringEditor initialDocument={doc} />);
    const pane = within(screen.getByRole('region', { name: 'Datos y campos' }));
    for (const [field, label] of [
      ['Qty', 'número entero'], ['Active', 'booleano'], ['Created', 'fecha y hora'],
      ['Start', 'hora'], ['Content', 'binario'], ['MissingType', 'tipo desconocido'],
      ['Mixed', 'tipo variable'], ['Sales', 'número'], ['OrderDate', 'fecha'],
      ['Region', 'texto'], ['Unspecified', 'tipo desconocido'],
    ]) {
      expect(pane.getByRole('listitem', { name: `${field} (sales, ${label})` })).toBeTruthy();
    }
  });

  it('controls both result sections and keeps the match announcer mounted', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    const pane = within(screen.getByRole('region', { name: 'Datos y campos' }));
    const searchbox = pane.getByRole('searchbox');
    const status = pane.getByRole('status');
    expect(status.textContent).toBe('');
    fireEvent.change(searchbox, { target: { value: 'Orders' } });
    const controlled = searchbox.getAttribute('aria-controls')?.split(/\s+/).map((id) => document.getElementById(id));
    expect(controlled?.every(Boolean)).toBe(true);
    const metric = pane.getByRole('listitem', { name: 'Orders (métrica)' });
    expect(controlled?.some((element) => element?.contains(metric))).toBe(true);
    expect(status.textContent).toBe('0 campos y 1 métrica encontrados.');
    fireEvent.change(searchbox, { target: { value: 'missing field' } });
    expect(pane.getByRole('status')).toBe(status);
    fireEvent.change(searchbox, { target: { value: 'Region' } });
    expect(pane.getByRole('status')).toBe(status);
    const field = pane.getByRole('listitem', { name: 'Region (sales, texto)' });
    expect(controlled?.some((element) => element?.contains(field))).toBe(true);
  });
});
