import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { createRef } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import { addVisual, materializeVisuals } from '../src/authoring/visualOperations';
import { applyOps, getHeadVersion } from '../src/authoring/versioning';
import { createAuthoringDocument, createVisual } from '../src/authoring/seed';
import { loadDraft } from '../src/authoring/storage';
import { presentationFromIR } from '../src/authoring/presentationBridge';
import { AuthoringCanvas } from '../src/authoring/AuthoringCanvas';

beforeEach(() => { window.localStorage.setItem('dataviz-demo-lang', 'es'); });

afterEach(() => {
  cleanup();
  window.localStorage.clear();
});

const DEFAULT_GEOMETRY = { height: 240, width: 752, x: 24, y: 24 };

function setupSelectedBar(storageKey: string) {
  render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey={storageKey} />);
  fireEvent.click(screen.getByRole('button', { name: 'Barras' }));
  const frame = screen.getByRole('button', { name: /Editar Ventas por región/ });
  fireEvent.click(frame);
  return frame as HTMLElement;
}

function headGeometry(storageKey: string) {
  const saved = loadDraft(window.localStorage, storageKey)!;
  return presentationFromIR(getHeadVersion(saved).presentation_ir, 'canvas').visuals[0].geometry;
}

function dragBody(frame: HTMLElement, path: { x: number; y: number }[]) {
  fireEvent.pointerDown(frame, { button: 0, clientX: 0, clientY: 0 });
  for (const point of path) {fireEvent.pointerMove(window, { altKey: true, clientX: point.x, clientY: point.y });}
}

describe('Mover visuales arrastrando en el canvas', () => {
  it.each(['move', 'resize'] as const)('cleans up %s listeners when the same visual id receives a different snapshot', (gesture) => {
    const head = getHeadVersion(createAuthoringDocument());
    const visual = createVisual('bar', 0);
    const onMove = vi.fn();
    const onResize = vi.fn();
    const props = {
      canEdit: true,
      model: head.model,
      onAdd: vi.fn(), onDeselect: vi.fn(), onMove, onResize,
      onSelect: vi.fn(), onVisualContextMenu: vi.fn(), onZoomChange: vi.fn(),
      presentation: { ...head.presentation, visuals: [visual] },
      proposalPreview: false,
      selectedId: visual.id,
      viewportRef: createRef<HTMLDivElement>(),
      zoom: 100,
    };
    const { rerender, unmount } = render(<AuthoringCanvas {...props} />);
    const frame = screen.getByRole('button', { name: /Editar Ventas por región/ });
    const target = gesture === 'move' ? frame : screen.getByRole('button', { name: 'Redimensionar: esquina inferior derecha' });
    fireEvent.pointerDown(target, { button: 0, clientX: 0, clientY: 0, pointerId: 1 });
    fireEvent.pointerMove(window, { altKey: true, clientX: 90, clientY: 60, pointerId: 1 });
    const replacement = { ...visual, geometry: { ...visual.geometry, x: 100, y: 100 } };
    rerender(<AuthoringCanvas {...props} presentation={{ ...props.presentation, visuals: [replacement] }} />);
    fireEvent.pointerUp(window, { altKey: true, clientX: 90, clientY: 60, pointerId: 1 });
    expect(onMove).not.toHaveBeenCalled();
    expect(onResize).not.toHaveBeenCalled();
    expect(frame.style.left.endsWith('%')).toBe(true);
    expect(Number(frame.style.left.slice(0, -1))).toBeCloseTo(100 / head.presentation.canvas.width * 100, 4);

    const nextTarget = gesture === 'move' ? frame : screen.getByRole('button', { name: 'Redimensionar: esquina inferior derecha' });
    fireEvent.pointerDown(nextTarget, { button: 0, clientX: 0, clientY: 0, pointerId: 2 });
    fireEvent.pointerMove(window, { altKey: true, clientX: 30, clientY: 20, pointerId: 2 });
    unmount();
    fireEvent.pointerUp(window, { altKey: true, clientX: 30, clientY: 20, pointerId: 2 });
    expect(onMove).not.toHaveBeenCalled();
    expect(onResize).not.toHaveBeenCalled();
  });

  it('otro puntero no mueve ni termina el arrastre activo', () => {
    const frame = setupSelectedBar('move-pointer-owner');
    fireEvent.pointerDown(frame, { button: 0, clientX: 0, clientY: 0, pointerId: 1 });
    fireEvent.pointerDown(frame, { button: 0, clientX: 40, clientY: 40, pointerId: 2 });
    fireEvent.pointerMove(window, { altKey: true, clientX: 90, clientY: 60, pointerId: 2 });
    fireEvent.pointerUp(window, { altKey: true, clientX: 90, clientY: 60, pointerId: 2 });
    expect(headGeometry('move-pointer-owner')).toEqual(DEFAULT_GEOMETRY);
    fireEvent.pointerUp(window, { altKey: true, clientX: 30, clientY: 20, pointerId: 1 });
    expect(headGeometry('move-pointer-owner')).toEqual({ ...DEFAULT_GEOMETRY, x: 54, y: 44 });
    expect(screen.getByText(/Versión de trabajo v3/)).toBeTruthy();
  });

  it('cancela el arrastre al crear otra página y conserva la nueva página', () => {
    const frame = setupSelectedBar('move-page-switch');
    dragBody(frame, [{ x: 90, y: 60 }]);
    fireEvent.click(screen.getByRole('button', { name: 'Agregar página' }));
    expect(loadDraft(window.localStorage, 'move-page-switch')!.versions.at(-1)!.presentation_ir.pages).toHaveLength(2);
    fireEvent.pointerUp(window, { altKey: true, clientX: 90, clientY: 60 });
    expect(loadDraft(window.localStorage, 'move-page-switch')!.versions.at(-1)!.presentation_ir.pages).toHaveLength(2);
    expect(screen.getByText(/Versión de trabajo v3/)).toBeTruthy();
    fireEvent.click(screen.getByRole('tab', { name: 'Canvas' }));
    expect(headGeometry('move-page-switch')).toEqual(DEFAULT_GEOMETRY);
  });

  it('cancela el arrastre al salir del canvas sin crear una versión tardía', () => {
    const frame = setupSelectedBar('move-view-switch');
    dragBody(frame, [{ x: 90, y: 60 }]);
    fireEvent.click(screen.getByRole('button', { name: /Versiones 2/ }));
    fireEvent.pointerUp(window, { altKey: true, clientX: 90, clientY: 60 });
    expect(headGeometry('move-view-switch')).toEqual(DEFAULT_GEOMETRY);
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  });

  it('cancelar al perder foco permite iniciar otro arrastre', () => {
    const frame = setupSelectedBar('move-blur');
    dragBody(frame, [{ x: 90, y: 60 }]);
    fireEvent.blur(window);
    fireEvent.pointerUp(window, { altKey: true, clientX: 90, clientY: 60 });
    expect(headGeometry('move-blur')).toEqual(DEFAULT_GEOMETRY);
    dragBody(frame, [{ x: 30, y: 20 }]);
    fireEvent.pointerUp(window, { altKey: true, clientX: 30, clientY: 20 });
    expect(headGeometry('move-blur')).toEqual({ ...DEFAULT_GEOMETRY, x: 54, y: 44 });
    expect(screen.getByText(/Versión de trabajo v3/)).toBeTruthy();
  });

  it('arrastra el visual seleccionado y crea una versión con la nueva posición', () => {
    const frame = setupSelectedBar('move-draft');
    dragBody(frame, [{ x: 30, y: 20 }, { x: 60, y: 40 }]);
    fireEvent.pointerUp(window, { altKey: true, clientX: 60, clientY: 40 });

    expect(headGeometry('move-draft')).toEqual({ height: 240, width: 752, x: 84, y: 64 });
    expect(screen.getByText(/Versión de trabajo v3/)).toBeTruthy();
  });

  it('un clic sin arrastre no mueve ni crea versión', () => {
    setupSelectedBar('move-click');
    const frame = screen.getByRole('button', { name: /Editar Ventas por región/ });
    fireEvent.pointerDown(frame, { button: 0, clientX: 0, clientY: 0 });
    fireEvent.pointerMove(window, { altKey: true, clientX: 2, clientY: 1 });
    fireEvent.pointerUp(window, { altKey: true, clientX: 2, clientY: 1 });

    expect(headGeometry('move-click')).toEqual(DEFAULT_GEOMETRY);
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  });

  it('respeta los límites del canvas al arrastrar fuera', () => {
    setupSelectedBar('move-clamp');
    const frame = screen.getByRole('button', { name: /Editar Ventas por región/ });
    dragBody(frame, [{ x: -4000, y: -4000 }]);
    fireEvent.pointerUp(window, { altKey: true, clientX: -4000, clientY: -4000 });

    expect(headGeometry('move-clamp')).toEqual({ height: 240, width: 752, x: 0, y: 0 });
  });

  it('Escape cancela el arrastre sin crear versión', () => {
    setupSelectedBar('move-escape');
    const frame = screen.getByRole('button', { name: /Editar Ventas por región/ });
    dragBody(frame, [{ x: 120, y: 90 }]);
    fireEvent.keyDown(window, { key: 'Escape' });
    fireEvent.pointerUp(window, { altKey: true, clientX: 120, clientY: 90 });

    expect(headGeometry('move-escape')).toEqual(DEFAULT_GEOMETRY);
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  });

  it('sin seleccionar, el arrastre no mueve nada', () => {
    const seed = createAuthoringDocument();
    const document = applyOps(seed, [], {
      presentation: materializeVisuals(getHeadVersion(seed).presentation, [addVisual(createVisual('bar', 0))]),
    });
    render(<VisualAuthoringEditor initialDocument={document} storageKey="move-unselected" />);
    const frame = screen.getByRole('button', { name: /Editar Ventas por región/ });
    dragBody(frame, [{ x: 90, y: 60 }]);
    fireEvent.pointerUp(window, { altKey: true, clientX: 90, clientY: 60 });

    expect(loadDraft(window.localStorage, 'move-unselected')).toBeNull();
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  });

  it('las flechas mueven el visual seleccionado por el paso fijo del canvas', () => {
    const frame = setupSelectedBar('move-arrows');
    fireEvent.keyDown(frame, { key: 'ArrowLeft' });
    fireEvent.keyDown(frame, { key: 'ArrowUp' });
    expect(headGeometry('move-arrows')).toEqual({ height: 240, width: 752, x: 24 - 8, y: 24 - 8 });
  });

  it('sin permiso de autoría las flechas no mueven', () => {
    const seed = createAuthoringDocument();
    const document = applyOps(seed, [], {
      presentation: materializeVisuals(getHeadVersion(seed).presentation, [addVisual(createVisual('bar', 0))]),
    });
    render(<VisualAuthoringEditor initialDocument={document} permissions={['consume']} storageKey="move-perms" />);
    const frame = screen.getByRole('button', { name: /Editar Ventas por región/ });
    fireEvent.click(frame);
    fireEvent.keyDown(frame, { key: 'ArrowLeft' });

    expect(loadDraft(window.localStorage, 'move-perms')).toBeNull();
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  });
});
