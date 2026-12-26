import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import {
  VisualAuthoringEditor,
  addVisual,
  applyOps,
  createAuthoringDocument,
  createVisual,
  getHeadVersion,
  loadDraft,
  materializeVisuals,
  planAgentProposal,
} from '../src/authoring';

afterEach(() => {
  cleanup();
  window.localStorage.clear();
});

describe('Atajos y mensajes del editor', () => {
  it('los atajos del canvas no editan desde controles de otros paneles', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    for (const control of [
      screen.getByRole('button', { name: 'Minimizar datos' }),
      screen.getByRole('button', { name: 'Barras' }),
      screen.getByRole('tab', { name: 'Canvas' }),
    ]) {
      fireEvent.keyDown(control, { key: 'Delete' });
      fireEvent.keyDown(control, { key: 'ArrowDown' });
    }
    expect(screen.getByRole('button', { name: /Editar Ventas totales/ })).toBeTruthy();
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  });

  it('elimina sólo el visual seleccionado con Supr y conserva una versión recuperable', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey="shortcut-draft" />);
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    fireEvent.click(screen.getByRole('button', { name: 'Barras' }));
    const selected = screen.getByRole('button', { name: /Editar Ventas totales/ });
    fireEvent.click(selected);
    fireEvent.keyDown(selected, { key: 'Delete' });

    expect(screen.queryByRole('button', { name: /Editar Ventas totales/ })).toBeNull();
    expect(screen.getAllByRole('button', { name: /Editar / })).toHaveLength(1);
    const saved = loadDraft(window.localStorage, 'shortcut-draft')!;
    expect(getHeadVersion(saved).presentation.visuals).toHaveLength(1);
    expect(saved.versions.at(-2)?.presentation.visuals).toHaveLength(2);
  });

  it('respeta campos de texto, controles, modificadores y composición al pulsar Supr', async () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    const selected = screen.getByRole('button', { name: /Editar Ventas totales/ });
    const inspector = screen.getByRole('complementary', { name: 'Propiedades y modelo' });
    for (const target of [
      await within(inspector).findByLabelText('Título'),
      await screen.findByRole('textbox', { name: 'Describe el dashboard' }),
      screen.getByRole('slider', { name: 'Canvas zoom' }),
    ]) {
      fireEvent.keyDown(target, { key: 'Delete' });
      expect(screen.getAllByRole('button', { name: /Editar / })).toHaveLength(1);
    }
    for (const modifier of [{ ctrlKey: true }, { metaKey: true }, { altKey: true }, { shiftKey: true }, { isComposing: true }]) {
      fireEvent.keyDown(selected, { key: 'Delete', ...modifier });
      expect(screen.getAllByRole('button', { name: /Editar / })).toHaveLength(1);
    }
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  });

  it('Supr no cambia una propuesta pendiente', async () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Diseña un resumen ejecutivo' }));
    const selected = screen.getByRole('button', { name: /Editar Ventas totales/ });
    fireEvent.click(selected);
    fireEvent.keyDown(selected, { key: 'Delete' });
    expect(screen.getAllByRole('button', { name: /Editar / })).toHaveLength(4);
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Aplicar propuesta' })).toBeTruthy();
  });

  it('Supr no elimina un visual sin permiso de autoría', () => {
    const seed = createAuthoringDocument();
    const document = applyOps(seed, [], {
      presentation: materializeVisuals(getHeadVersion(seed).presentation, [addVisual(createVisual('card', 0))]),
    });
    render(<VisualAuthoringEditor initialDocument={document} permissions={['consume']} />);
    const selected = screen.getByRole('button', { name: /Editar Ventas totales/ });
    fireEvent.click(selected);
    fireEvent.keyDown(selected, { key: 'Delete' });
    expect(screen.getAllByRole('button', { name: /Editar / })).toHaveLength(1);
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  });

  it.each([{}, { ctrlKey: true }, { metaKey: true }])('Enter envía la petición y sólo previsualiza %j', async (modifier) => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    const prompt = await screen.findByRole('textbox', { name: 'Describe el dashboard' });
    fireEvent.change(prompt, { target: { value: 'Muestra la tendencia mensual de ventas' } });
    const allowDefault = fireEvent.keyDown(prompt, { key: 'Enter', ...modifier });

    expect(allowDefault).toBe(false);
    expect(screen.getAllByRole('button', { name: /Editar / })).toHaveLength(1);
    expect(screen.getByRole('button', { name: 'Aplicar propuesta' })).toBeTruthy();
    expect(screen.getByText(/Versión de trabajo v1/)).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Aplicar propuesta' }));
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  });

  it.each([{ shiftKey: true }, { isComposing: true }, { repeat: true }])('Enter no envía con %j', async (modifier) => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    const prompt = await screen.findByRole('textbox', { name: 'Describe el dashboard' });
    fireEvent.change(prompt, { target: { value: 'Muestra la tendencia mensual de ventas' } });
    expect(fireEvent.keyDown(prompt, { key: 'Enter', ...modifier })).toBe(true);
    expect(screen.queryByRole('button', { name: 'Aplicar propuesta' })).toBeNull();
    expect(screen.queryAllByRole('button', { name: /Editar / })).toHaveLength(0);
  });

  it('responde a hola sin crear ni bloquear visuales, y permite enviar otra petición', async () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    const prompt = await screen.findByRole('textbox', { name: 'Describe el dashboard' });
    fireEvent.change(prompt, { target: { value: 'hola' } });
    fireEvent.keyDown(prompt, { key: 'Enter' });

    expect(within(screen.getByRole('region', { name: 'Asistente de diseño' })).getByRole('status').textContent).toMatch(/hola/i);
    expect(screen.queryByRole('button', { name: 'Aplicar propuesta' })).toBeNull();
    expect(screen.getAllByRole('button', { name: /Editar / })).toHaveLength(1);
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Barras' }));
    expect(screen.getByText(/Versión de trabajo v3/)).toBeTruthy();
    fireEvent.change(prompt, { target: { value: 'Muestra la tendencia mensual de ventas' } });
    fireEvent.keyDown(prompt, { key: 'Enter' });
    expect(screen.getByRole('button', { name: 'Aplicar propuesta' })).toBeTruthy();
  });

  it.each(['hola', '¡HOLA!', 'gracias', '¿Qué puedes hacer?', 'xyz123', '', `${'Detalle '.repeat(30)}\u0000`])('no inventa operaciones para %s', (prompt) => {
    const document = createAuthoringDocument();
    const proposal = planAgentProposal(document, prompt);
    expect(proposal.visual_ops).toEqual([]);
    expect(proposal.semantic_ops).toEqual([]);
    expect(proposal.visual_changes).toEqual([]);
    expect(getHeadVersion(document).number).toBe(1);
  });
});
