import React from 'react';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';

import { DEFAULT_CSV_LIMITS } from '../src/authoring/dataset';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import { applyOps, getHeadVersion } from '../src/authoring/versioning';
import { createAuthoringDocument, createVisual } from '../src/authoring/seed';
import { loadDraft } from '../src/authoring/storage';
import { loadLocalDataset } from '../src/authoring/datasetStorage';
import { visualToIR } from '../src/authoring/presentationBridge';

afterEach(() => {
  cleanup();
  window.localStorage.clear();
});

function csvFile(text: string, name = 'ventas.csv'): File {
  const file = new File([text], name, { type: 'text/csv' });
  Object.defineProperty(file, 'text', { configurable: true, value: async () => text });
  return file;
}

describe('CSV authoring flow', () => {
  it('checks canonical bindings even when the editor roles are empty', async () => {
    const doc = createAuthoringDocument();
    const ir = getHeadVersion(doc).presentation_ir;
    const visual = visualToIR(createVisual('bar', 0));
    visual.properties.editor_data_roles = {};
    const otherPage = { ...ir.pages[0], page_id: 'other', name: 'Other', display_name: 'Other', visuals: [visual] };
    const initialDocument = applyOps(doc, [], { presentation_ir: { ...ir, pages: [...ir.pages, otherPage] } });
    render(<VisualAuthoringEditor initialDocument={initialDocument} />);
    fireEvent.change(screen.getByLabelText('Importar archivo CSV local'), { target: { files: [csvFile('Quantity\n5')] } });
    expect((await screen.findByRole('alert')).textContent).toContain('Other');
  });

  it('refuses replacement before it can invalidate visual bindings on another page', async () => {
    const storageKey = 'csv-pages';
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey={storageKey} />);
    const upload = (text: string) => fireEvent.change(screen.getByLabelText('Importar archivo CSV local'), {
      target: { files: [csvFile(text)] },
    });
    upload('Amount\n42');
    await screen.findByText('Sum_Amount');
    fireEvent.click(screen.getByRole('button', { name: 'Agregar página' }));
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    fireEvent.click(screen.getByRole('tab', { name: 'Canvas' }));
    const head = () => getHeadVersion(loadDraft(window.localStorage, storageKey)!);
    const before = head();
    expect(before.presentation_ir.pages[1].visuals).toHaveLength(1);
    upload('Quantity\n5');
    expect((await screen.findByRole('alert')).textContent).toMatch(/otra página/i);
    expect(head().number).toBe(before.number);
    expect(head().presentation_ir.pages).toEqual(before.presentation_ir.pages);
    expect(screen.getByText('Sum_Amount')).toBeTruthy();
    upload('Amount,Quantity\n6,5');
    await screen.findByText('Sum_Quantity');
    expect(head().presentation_ir.pages[1]).toEqual(before.presentation_ir.pages[1]);
  });

  it('clears the active page on import without removing empty pages', async () => {
    const storageKey = 'csv-active-page';
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey={storageKey} />);
    fireEvent.click(screen.getByRole('button', { name: 'Agregar página' }));
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    fireEvent.change(screen.getByLabelText('Importar archivo CSV local'), { target: { files: [csvFile('Quantity\n5')] } });
    await screen.findByText('Sum_Quantity');
    await waitFor(() => {
      const head = getHeadVersion(loadDraft(window.localStorage, storageKey)!);
      expect(head.presentation_ir.pages.map(page => page.visuals)).toEqual([[], []]);
    });
  });

  it('imports local data transactionally, binds new visuals and persists the snapshot', async () => {
    render(
      <VisualAuthoringEditor
        initialDocument={createAuthoringDocument()}
        storageKey="csv-project"
      />,
    );

    fireEvent.change(screen.getByLabelText('Importar archivo CSV local'), {
      target: { files: [csvFile('Región,Monto\nNorte,10\nSur,25')] },
    });

    await expect(screen.findByText('ventas.csv · 2 filas')).resolves.toBeTruthy();
    expect(screen.getByText('ventas.csv · 2 filas')).toBeTruthy();
    expect(screen.getByText('Sum_Monto')).toBeTruthy();
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
    await waitFor(() => expect(loadLocalDataset(window.localStorage, 'csv-project.dataset')?.source_filename).toBe('ventas.csv'));

    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    await expect(screen.findByRole('figure', { name: /35/ })).resolves.toBeTruthy();
    expect(screen.getByRole('button', { name: /Editar Sum Monto/ })).toBeTruthy();

    const filters = screen.getByRole('region', { name: 'Filtros' });
    const field = await within(filters).findByLabelText('Campo del filtro');
    expect((field as HTMLSelectElement).selectedOptions[0].textContent).toBe('Region');
    fireEvent.change(within(filters).getByLabelText('Valor del filtro'), { target: { value: 'Norte' } });
    const pageFilters = within(filters).getByText('Filtros de esta página').closest('details') as HTMLElement;
    fireEvent.click(within(pageFilters).getByRole('button', { name: 'Agregar campos de datos…' }));
    await expect(screen.findByRole('figure', { name: /10/ })).resolves.toBeTruthy();
    expect(screen.queryByRole('figure', { name: /35/ })).toBeNull();
  });

  it('keeps the current document and dataset unchanged when parsing fails', async () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    fireEvent.change(screen.getByLabelText('Importar archivo CSV local'), {
      target: { files: [csvFile('A,B\n1')] },
    });

    expect((await screen.findByRole('alert')).textContent).toMatch(/fila 2/i);
    expect(screen.getByText(/Versión de trabajo v1/)).toBeTruthy();
    expect(screen.getByText(/0 visuales · 3 métricas/)).toBeTruthy();
  });

  it('rejects oversized files before reading them into memory', async () => {
    let read = false;
    const file = csvFile('A\n1');
    Object.defineProperty(file, 'size', { value: DEFAULT_CSV_LIMITS.maxBytes + 1 });
    Object.defineProperty(file, 'text', {
      value: async () => {
        read = true;
        return 'A\n1';
      },
    });
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    fireEvent.change(screen.getByLabelText('Importar archivo CSV local'), {
      target: { files: [file] },
    });

    expect((await screen.findByRole('alert')).textContent).toMatch(/supera el límite/);
    expect(read).toBe(false);
    expect(screen.getByText(/Versión de trabajo v1/)).toBeTruthy();
  });

  it('warns and blocks governed publication requests when the dataset behind the head version is missing', () => {
    const stale = applyOps(createAuthoringDocument(), [], {
      datasetFingerprint: 'csv1|ventas|inexistente',
      message: 'Importar CSV local ventas.csv',
    });
    render(<VisualAuthoringEditor initialDocument={stale} onRequestPublication={() => {}} storageKey="missing-dataset" />);

    expect(screen.getByTestId('dataset-missing-banner').textContent)
      .toMatch(/Datos importados no disponibles/);
    const request = screen.getByRole('button', { name: /Solicitar publicación v2/ });
    expect(request.hasAttribute('disabled')).toBe(true);
  });
});
