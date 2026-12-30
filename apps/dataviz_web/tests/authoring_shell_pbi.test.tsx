import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import LocalViewerEntry from '../src/authoring/LocalViewerEntry';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import { createAuthoringDocument } from '../src/authoring/seed';
import { getHeadVersion } from '../src/authoring/versioning';
import { readDraft } from '../src/authoring/draftReader';
import { loadDraft } from '../src/authoring/storage';

afterEach(() => {
  cleanup();
  window.localStorage.clear();
});

const inspector = () => screen.getByRole('complementary', { name: 'Propiedades y modelo' });

describe('Barra de páginas estilo Power BI', () => {
  it('converts a legacy draft only when needed and preserves corrupt draft recovery', async () => {
    const key = 'legacy-viewer';
    const document = createAuthoringDocument();
    localStorage.setItem(key, JSON.stringify(document));
    expect(readDraft(localStorage, key)).toEqual(loadDraft(localStorage, key));
    const legacy = JSON.stringify(document, (name, value) => name === 'presentation_ir' ? undefined : value);
    localStorage.setItem(key, legacy);
    expect(readDraft(localStorage, key)).toBe('legacy');
    render(<LocalViewerEntry storageKey={key} />);
    await expect(screen.findByText('Sin visuales.')).resolves.toBeTruthy();
    expect(localStorage.getItem(key)).toBe(legacy);
    expect(localStorage.getItem(`${key}.corrupt`)).toBeNull();
    localStorage.setItem(key, '{');
    expect(readDraft(localStorage, key)).toBeNull();
    expect(localStorage.getItem(`${key}.corrupt`)).toBe('{');
  });

  it('opens every saved page in the local viewer, including an empty page', async () => {
    const storageKey = 'pages-viewer';
    const editor = render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey={storageKey} />);
    fireEvent.click(screen.getByRole('button', { name: 'Agregar barras' }));
    fireEvent.click(screen.getByRole('button', { name: 'Agregar página' }));
    fireEvent.click(screen.getByRole('button', { name: 'Agregar un KPI' }));
    fireEvent.click(screen.getByRole('button', { name: 'Agregar página' }));
    editor.unmount();

    render(<LocalViewerEntry storageKey={storageKey} />);
    const nav = within(await screen.findByRole('navigation', { name: 'Páginas del reporte' }));
    expect(screen.getByRole('region', { name: 'Canvas' }).querySelector('[data-visual-kind="bar"]')).toBeTruthy();
    fireEvent.click(nav.getByRole('button', { name: 'Página 2' }));
    expect(screen.getByRole('region', { name: 'Página 2' }).querySelector('[data-visual-kind="card"]')).toBeTruthy();
    expect(within(screen.getByRole('region', { name: 'Página 2' })).getByText('Ventas totales')).toBeTruthy();
    expect(screen.queryByRole('region', { name: 'Canvas' })).toBeNull();
    fireEvent.click(nav.getByRole('button', { name: 'Página 3' }));
    expect(screen.getByRole('region', { name: 'Página 3' }).querySelector('article')).toBeNull();
  });

  it('agrega una página desde la barra inferior y la activa', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey="pages-add" />);
    fireEvent.click(screen.getByRole('button', { name: 'Agregar página' }));

    const saved = loadDraft(window.localStorage, 'pages-add')!;
    expect(getHeadVersion(saved).presentation_ir.pages).toHaveLength(2);
    expect(getHeadVersion(saved).presentation_ir.pages[1].display_name).toBe('Página 2');
    expect(screen.getByRole('tab', { name: 'Página 2' }).getAttribute('aria-selected')).toBe('true');
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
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
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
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
