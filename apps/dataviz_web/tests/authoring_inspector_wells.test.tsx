import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import {
  VisualAuthoringEditor,
  createAuthoringDocument,
  getHeadVersion,
  loadDraft,
} from '../src/authoring';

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
  it('agrega un visual desde la galería del panel derecho', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey="picker-draft" />);
    fireEvent.click(within(inspector()).getByRole('button', { name: 'Torta' }));

    expect(screen.getByRole('button', { name: /Editar Participación por región/ })).toBeTruthy();
    expect(screen.getByText(/Head v2/)).toBeTruthy();
  });

  it('agrupa los campos del pozo por tabla y permite asignar la serie', async () => {
    const frame = setupSelectedBar('wells-draft');
    const categoryWell = await within(inspector()).findByLabelText('Eje X · categoría');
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
    const valueWell = await within(inspector()).findByLabelText('Eje Y · valores');
    const groups = [...valueWell.querySelectorAll('optgroup')].map((group) => group.getAttribute('label'));
    expect(groups).toEqual(['Métricas', 'Campos numéricos']);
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
