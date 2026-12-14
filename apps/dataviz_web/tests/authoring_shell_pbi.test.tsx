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

describe('Barra de páginas estilo Power BI', () => {
  it('agrega una página desde la barra inferior y la activa', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey="pages-add" />);
    fireEvent.click(screen.getByRole('button', { name: 'Agregar página' }));

    const saved = loadDraft(window.localStorage, 'pages-add')!;
    expect(getHeadVersion(saved).presentation_ir.pages).toHaveLength(2);
    expect(getHeadVersion(saved).presentation_ir.pages[1].display_name).toBe('Página 2');
    expect(screen.getByRole('tab', { name: 'Página 2' }).getAttribute('aria-selected')).toBe('true');
    expect(screen.getByText(/Head v2/)).toBeTruthy();
  });

  it('renomina una página con doble clic y conserva la versión previa', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey="pages-rename" />);
    const tab = screen.getByRole('tab', { name: 'Canvas' });
    fireEvent.doubleClick(tab);
    const input = screen.getByRole('textbox', { name: 'Nombre de la página' }) as HTMLInputElement;
    expect(input.value).toBe('Canvas');
    fireEvent.change(input, { target: { value: 'Vista General' } });
    fireEvent.keyDown(input, { key: 'Enter' });

    const saved = loadDraft(window.localStorage, 'pages-rename')!;
    expect(getHeadVersion(saved).presentation_ir.pages[0].display_name).toBe('Vista General');
    expect(screen.getByRole('tab', { name: 'Vista General' })).toBeTruthy();
    expect(screen.getByText(/Head v2/)).toBeTruthy();
  });
});

describe('HUD de zoom y barra de herramientas limpia', () => {
  it('el HUD está abajo a la derecha con Ajustar, +/- y porcentaje', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    const hud = document.querySelector('.dv-zoom-hud')!;
    expect(hud).toBeTruthy();
    expect(within(hud as HTMLElement).getByRole('button', { name: 'Fit to available space' })).toBeTruthy();
    expect(within(hud as HTMLElement).getByRole('slider', { name: 'Canvas zoom' }).getAttribute('max')).toBe('200');

    fireEvent.click(within(hud as HTMLElement).getByRole('button', { name: 'Zoom in' }));
    expect(within(hud as HTMLElement).getByText('90%')).toBeTruthy();
  });

});

describe('Asistente minimizable', () => {
  it('colapsa a una tira y conserva el texto al expandir', async () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    const prompt = await screen.findByRole('textbox', { name: 'Describe el dashboard' });
    const panel = screen.getByRole('region', { name: 'Asistente de diseño' });
    fireEvent.change(prompt, { target: { value: 'crea un resumen' } });

    fireEvent.click(within(panel).getByRole('button', { name: 'Minimizar asistente' }));
    expect(within(screen.getByRole('button', { name: 'Expandir asistente' })).queryByRole('textbox', { name: 'Describe el dashboard' })).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: 'Expandir asistente' }));
    const expanded = screen.getByRole('region', { name: 'Asistente de diseño' });
    expect((within(expanded).getByRole('textbox', { name: 'Describe el dashboard' }) as HTMLInputElement).value).toBe('crea un resumen');
  });

  it('los paneles laterales ajustan su ancho arrastrando el borde', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    const resizer = [...document.querySelectorAll('.dv-pane-resizer')][0] as HTMLElement;
    const panes = document.querySelector('.dv-right-panes') as HTMLElement;
    const paneWidth = () => Number(panes.style.getPropertyValue('--w-visual').replace('px', ''));
    const initialWidth = paneWidth();
    expect(Number.isFinite(initialWidth)).toBe(true);
    fireEvent.pointerDown(resizer, { clientX: 100 });
    fireEvent.pointerMove(window, { clientX: 40 });
    fireEvent.pointerUp(window, { clientX: 40 });

    expect(paneWidth()).toBe(initialWidth + 60);
  });

  it('permite ampliar el asistente más allá de 480 px sin perder el límite del viewport', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    const resizer = [...document.querySelectorAll('.dv-pane-resizer')].at(-1)!;
    fireEvent.pointerDown(resizer, { clientX: 900 });
    fireEvent.pointerMove(window, { clientX: 300 });
    fireEvent.pointerUp(window);
    const panes = document.querySelector('.dv-right-panes') as HTMLElement;
    expect(panes.style.getPropertyValue('--w-agent')).toBe('840px');
  });
});
