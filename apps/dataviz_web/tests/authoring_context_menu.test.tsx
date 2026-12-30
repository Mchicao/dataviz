import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import { addVisual, materializeVisuals } from '../src/authoring/visualOperations';
import { applyOps, getHeadVersion } from '../src/authoring/versioning';
import { createAuthoringDocument, createVisual } from '../src/authoring/seed';
import { loadDraft } from '../src/authoring/storage';

afterEach(() => {
  cleanup();
  window.localStorage.clear();
  vi.restoreAllMocks();
});

function setupWithBar(storageKey: string) {
  render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey={storageKey} />);
  fireEvent.click(screen.getByRole('button', { name: 'Barras' }));
  const frame = screen.getByRole('button', { name: /Editar Ventas por región/ });
  fireEvent.click(frame);
  return frame as HTMLElement;
}

describe('Selección y menú contextual del visual', () => {
  it('mantiene el menú de una hoja dentro del viewport al abrirlo en la esquina inferior', () => {
    vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(180);
    vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(80);
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    fireEvent.contextMenu(screen.getByRole('tab', { name: 'Canvas' }), {
      clientX: window.innerWidth - 2,
      clientY: window.innerHeight - 2,
    });
    const menu = screen.getByRole('menu');
    expect(Number(menu.style.left.replace('px', '')) + 180).toBeLessThanOrEqual(window.innerWidth - 8);
    expect(Number(menu.style.top.replace('px', '')) + 80).toBeLessThanOrEqual(window.innerHeight - 8);
  });

  it('clic en el lienzo vacío deselecciona el visual', () => {
    setupWithBar('deselect-draft');
    fireEvent.click(document.querySelector('.dv-authoring-canvas')!);
    expect(screen.queryByRole('button', { name: /Editar Ventas por región/ })?.getAttribute('aria-pressed')).toBe('false');
  });

  it('clic derecho sobre un visual abre Duplicar y Eliminar', () => {
    setupWithBar('context-draft');
    const frame = screen.getByRole('button', { name: /Editar Ventas por región/ });
    fireEvent.contextMenu(frame);

    expect(screen.getAllByRole('menuitem', { name: /Referenciar al chatbot/ })).toHaveLength(1);
    fireEvent.click(screen.getByRole('menuitem', { name: 'Duplicar visual' }));
    const saved = loadDraft(window.localStorage, 'context-draft')!;
    expect(getHeadVersion(saved).presentation.visuals).toHaveLength(2);
    expect(getHeadVersion(saved).presentation.visuals[1].title).toBe('Ventas por región copia');
    expect(screen.getByText(/Versión de trabajo v3/)).toBeTruthy();

    fireEvent.contextMenu(frame);
    fireEvent.click(screen.getByRole('menuitem', { name: 'Duplicar visual' }));
    const { visuals } = getHeadVersion(loadDraft(window.localStorage, 'context-draft')!).presentation;
    expect(new Set(visuals.map(visual => visual.name)).size).toBe(3);
    expect(visuals[2].title).toBe('Ventas por región copia 2');
  });

  it('el menú contextual permite eliminar el visual', () => {
    setupWithBar('context-delete');
    const frame = screen.getByRole('button', { name: /Editar Ventas por región/ });
    fireEvent.contextMenu(frame);
    fireEvent.click(screen.getByRole('menuitem', { name: 'Eliminar visual' }));

    expect(screen.queryByRole('button', { name: /Editar Ventas por región/ })).toBeNull();
    expect(screen.getByText(/Versión de trabajo v3/)).toBeTruthy();
  });

  it('las páginas se duplican con clic derecho', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey="page-dup" />);
    fireEvent.contextMenu(screen.getByRole('tab', { name: 'Canvas' }));
    fireEvent.click(screen.getByRole('menuitem', { name: 'Duplicar página' }));

    const saved = loadDraft(window.localStorage, 'page-dup')!;
    expect(getHeadVersion(saved).presentation_ir.pages).toHaveLength(2);
    expect(getHeadVersion(saved).presentation_ir.pages[1].display_name).toBe('Canvas (copia)');
    expect(screen.getByRole('tab', { name: 'Canvas (copia)' })).toBeTruthy();
  });

  it('la última página no se puede eliminar', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey="page-del" />);
    fireEvent.contextMenu(screen.getByRole('tab', { name: 'Canvas' }));
    expect((screen.getByRole('menuitem', { name: 'Eliminar página' }) as HTMLButtonElement).disabled).toBe(true);
  });

  it('los visuales preexistente sin permiso no muestran acciones del menú', () => {
    const seed = createAuthoringDocument();
    const document = applyOps(seed, [], {
      presentation: materializeVisuals(getHeadVersion(seed).presentation, [addVisual(createVisual('bar', 0))]),
    });
    render(<VisualAuthoringEditor initialDocument={document} permissions={['consume']} />);
    fireEvent.contextMenu(screen.getByRole('button', { name: /Editar Ventas por región/ }));
    expect((screen.getByRole('menuitem', { name: 'Duplicar visual' }) as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByRole('menuitem', { name: 'Eliminar visual' }) as HTMLButtonElement).disabled).toBe(true);
  });

  it('el menú contextual recibe el foco en el primer ítem y lo devuelve al disparador', () => {
    setupWithBar('context-focus');
    const frame = screen.getByRole('button', { name: /Editar Ventas por región/ });
    frame.focus();
    fireEvent.contextMenu(frame);
    expect(document.activeElement).toBe(screen.getByRole('menuitem', { name: 'Referenciar al chatbot' }));

    fireEvent.keyDown(window, { key: 'Escape' });
    expect(screen.queryByRole('menu')).toBeNull();
    expect(document.activeElement).toBe(frame);
  });

  it('las pestañas de página navegan con flechas y usan tabindex itinerante', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey="page-arrows" />);
    const first = screen.getByRole('tab', { name: 'Canvas' });
    expect(first.getAttribute('tabindex')).toBe('0');
    fireEvent.keyDown(first, { key: 'ArrowRight' });
    expect(screen.getByRole('tab', { name: 'Canvas' }).getAttribute('aria-selected')).toBe('true');

    fireEvent.contextMenu(screen.getByRole('tab', { name: 'Canvas' }));
    fireEvent.click(screen.getByRole('menuitem', { name: 'Duplicar página' }));
    const canvas = screen.getByRole('tab', { name: 'Canvas' });
    const copy = screen.getByRole('tab', { name: 'Canvas (copia)' });
    expect(canvas.getAttribute('tabindex')).toBe('-1');
    expect(copy.getAttribute('tabindex')).toBe('0');

    fireEvent.keyDown(copy, { key: 'ArrowLeft' });
    expect(screen.getByRole('tab', { name: 'Canvas' }).getAttribute('aria-selected')).toBe('true');
    expect(document.activeElement).toBe(screen.getByRole('tab', { name: 'Canvas' }));
  });

  it('scrolls overflowing page tabs locally and hides scroll controls when they fit', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey="page-scroll" />);
    expect(screen.queryByRole('button', { name: 'Mostrar páginas siguientes' })).toBeNull();
    const list = screen.getByRole('tablist', { name: 'Páginas del dashboard' });
    let width = 200;
    Object.defineProperties(list, {
      clientWidth: { configurable: true, get: () => width },
      scrollWidth: { configurable: true, value: 600 },
    });
    fireEvent(window, new Event('resize'));
    const previous = screen.getByRole('button', { name: 'Mostrar páginas anteriores' }) as HTMLButtonElement;
    const next = screen.getByRole('button', { name: 'Mostrar páginas siguientes' }) as HTMLButtonElement;
    expect(previous.disabled).toBe(true);
    expect(next.disabled).toBe(false);
    fireEvent.click(next);
    expect(list.scrollLeft).toBe(200);
    fireEvent.click(next);
    expect(list.scrollLeft).toBe(400);
    expect(next.disabled).toBe(true);
    fireEvent.click(previous);
    expect(list.scrollLeft).toBe(200);
    expect(screen.getByText(/Versión de trabajo v1/)).toBeTruthy();
    width = 700;
    list.scrollLeft = 0;
    fireEvent(window, new Event('resize'));
    expect(screen.queryByRole('button', { name: 'Mostrar páginas siguientes' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Agregar página' }).closest('[role="tablist"]')).toBeNull();
    expect(screen.getByRole('slider', { name: 'Canvas zoom' }).closest('[role="tablist"]')).toBeNull();
  });

  it('Home and End select, focus, and reveal page tabs without versioning the document', () => {
    const doc = createAuthoringDocument();
    const head = getHeadVersion(doc);
    const page = head.presentation_ir.pages[0];
    head.presentation_ir.pages.push(
      { ...page, display_name: 'Second', name: 'second', page_id: 'second' },
      { ...page, display_name: 'Last', name: 'last', page_id: 'last' },
    );
    render(<VisualAuthoringEditor initialDocument={doc} />);
    const list = screen.getByRole('tablist', { name: 'Páginas del dashboard' });
    Object.defineProperties(list, {
      clientWidth: { configurable: true, value: 150 },
      scrollWidth: { configurable: true, value: 450 },
    });
    const first = screen.getByRole('tab', { name: 'Canvas' });
    const last = screen.getByRole('tab', { name: 'Last' });
    for (const [index, tab] of [first, screen.getByRole('tab', { name: 'Second' }), last].entries()) {
      Object.defineProperties(tab, {
        offsetLeft: { configurable: true, value: index * 150 },
        offsetWidth: { configurable: true, value: 150 },
      });
    }
    fireEvent.keyDown(first, { key: 'End' });
    expect(last.getAttribute('aria-selected')).toBe('true');
    expect(document.activeElement).toBe(last);
    expect(list.scrollLeft).toBe(300);
    fireEvent.keyDown(last, { key: 'Home' });
    expect(first.getAttribute('aria-selected')).toBe('true');
    expect(document.activeElement).toBe(first);
    expect(list.scrollLeft).toBe(0);
    expect(screen.getByText(/Versión de trabajo v1/)).toBeTruthy();
  });
});
