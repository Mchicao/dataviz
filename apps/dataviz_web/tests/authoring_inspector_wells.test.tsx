import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import { createAuthoringDocument } from '../src/authoring/seed';
import { getHeadVersion } from '../src/authoring/versioning';
import { loadDraft } from '../src/authoring/storage';
import { createSeedModel } from '../src/authoring/seed';
import { initDocument } from '../src/authoring/versioning';

afterEach(() => {
  cleanup();
  window.localStorage.clear();
});

const inspector = () => screen.getByRole('complementary', { name: 'Propiedades y modelo' });

function setupSelectedBar(storageKey: string) {
  render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey={storageKey} />);
  fireEvent.click(within(inspector()).getByRole('button', { name: 'Barras' }));
  const frame = screen.getByRole('button', { name: /Editar Ventas por región/ });
  fireEvent.click(frame);
  return frame as HTMLElement;
}

describe('Galería de visuales y pozos de campos en el inspector', () => {
  it('shows the caption but saves the internal field name in model filters', () => {
    const model = createSeedModel();
    const name = 'Calculation_123456';
    model.entities[0].fields.push({ name, description: 'Market', data_type: 'string' });
    const storageKey = 'caption-filter';
    render(<VisualAuthoringEditor initialDocument={initDocument(model, { doc_id: storageKey })} storageKey={storageKey} />);
    const panel = within(inspector());
    fireEvent.click(panel.getByRole('tab', { name: 'Modelo' }));
    const option = panel.getByRole('option', { name: 'Market' });
    fireEvent.change(option.closest('select')!, { target: { value: `sales.${name}` } });
    fireEvent.change(panel.getByPlaceholderText('SoloNorte'), { target: { value: 'North' } });
    fireEvent.click(panel.getByRole('button', { name: 'Crear filtro' }));
    expect(getHeadVersion(loadDraft(window.localStorage, storageKey)!).model.filters[0]?.target)
      .toEqual({ kind: 'field_ref', entity: 'sales', name });
  });

  it.each(['Título', 'Ancho'])('keeps redo and the current version on unchanged %s blur', async (label) => {
    const key = `blur-${label}`;
    setupSelectedBar(key);
    const title = await within(inspector()).findByLabelText('Título');
    fireEvent.change(title, { target: { value: '  Revenue  ' } });
    fireEvent.blur(title);
    const head = () => getHeadVersion(loadDraft(window.localStorage, key)!);
    expect(head().presentation.visuals[0].title).toBe('Revenue');
    fireEvent.keyDown(window, { key: 'z', ctrlKey: true });
    fireEvent.click(screen.getByRole('button', { name: /Editar Ventas por región/ }));
    const version = head().number;
    fireEvent.blur(await within(inspector()).findByLabelText(label));
    expect(head().number).toBe(version);
    fireEvent.keyDown(window, { key: 'y', ctrlKey: true });
    expect(head().presentation.visuals[0].title).toBe('Revenue');
  });

  it('agrega un visual desde la galería del panel derecho', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey="picker-draft" />);
    fireEvent.click(within(inspector()).getByRole('button', { name: 'Torta' }));

    expect(screen.getByRole('button', { name: /Editar Participación por región/ })).toBeTruthy();
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  });

  it('agrupa los campos del pozo por tabla y permite asignar la serie', async () => {
    const frame = setupSelectedBar('wells-draft');
    const categoryWell = await within(inspector()).findByLabelText('Eje Y · categoría');
    const groups = [...categoryWell.querySelectorAll('optgroup')].map((group) => group.getAttribute('label'));
    expect(groups).toContain('sales');

    fireEvent.change(within(inspector()).getByLabelText('Serie · leyenda'), {
      target: { value: 'field:Segment' },
    });

    const saved = loadDraft(window.localStorage, 'wells-draft')!;
    expect(getHeadVersion(saved).presentation.visuals[0].data_roles.series).toBe('field:Segment');
    expect(frame.getAttribute('aria-pressed')).toBe('true');
  });

  it('el pozo de valores ofrece métricas y campos numéricos', async () => {
    setupSelectedBar('wells-values');
    const valueWell = await within(inspector()).findByLabelText('Eje X · valores');
    const groups = [...valueWell.querySelectorAll('optgroup')].map((group) => group.getAttribute('label'));
    expect(groups).toEqual(['Métricas', 'Campos numéricos']);
  });

  it('keeps numeric fields with the same name addressable by table', async () => {
    const model = createSeedModel();
    model.entities.push({ name: 'actuals', fields: [{ name: 'Sales', data_type: 'decimal' }] });
    const storageKey = 'qualified-well';
    render(<VisualAuthoringEditor initialDocument={initDocument(model, { doc_id: storageKey })} storageKey={storageKey} />);
    fireEvent.click(within(inspector()).getByRole('button', { name: 'Barras' }));
    const well = await within(inspector()).findByLabelText('Eje X · valores');
    const options = [...well.querySelectorAll<HTMLOptionElement>('optgroup[label="Campos numéricos"] option')];
    expect(options.filter((option) => option.value.endsWith('.Sales')).map((option) => option.value))
      .toEqual(['field:sales.Sales', 'field:actuals.Sales']);
    fireEvent.change(well, { target: { value: 'field:actuals.Sales' } });
    const saved = loadDraft(window.localStorage, storageKey)!;
    expect(getHeadVersion(saved).presentation.visuals[0].data_roles.value).toBe('field:actuals.Sales');
  });

  it('el zoom admite más de 100% y escala el lienzo uniformemente', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    const slider = screen.getByRole('slider', { name: 'Canvas zoom' });
    expect(slider.getAttribute('max')).toBe('200');

    fireEvent.change(slider, { target: { value: '150' } });
    const canvas = document.querySelector('.dv-authoring-canvas') as HTMLElement;
    expect(canvas.style.transform).toBe('scale(1.5)');
    expect(screen.getByText('150%')).toBeTruthy();
  });
});
