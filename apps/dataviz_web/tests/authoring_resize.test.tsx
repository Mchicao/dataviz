import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { createRef } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import { addVisual, materializeVisuals } from '../src/authoring/visualOperations';
import { applyOps, getHeadVersion } from '../src/authoring/versioning';
import { createAuthoringDocument, createVisual } from '../src/authoring/seed';
import { loadDraft } from '../src/authoring/storage';
import { AuthoringCanvas } from '../src/authoring/AuthoringCanvas';
import { presentationFromIR } from '../src/authoring/presentationBridge';

afterEach(() => {
  cleanup();
  window.localStorage.clear();
});

const resizeHandle = (id: string) =>
  document.querySelector(`[data-resize-handle="${id}"]`) as HTMLElement | null;

function setupSelectedBar(storageKey: string) {
  render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey={storageKey} />);
  fireEvent.click(screen.getByRole('button', { name: 'Barras' }));
  const frame = screen.getByRole('button', { name: /Editar Ventas por región/ });
  fireEvent.click(frame);
  return frame as HTMLElement;
}

function drag(handleId: string, path: { x: number; y: number }[]) {
  const origin = resizeHandle(handleId);
  if (!origin) {throw new Error(`falta el handle ${handleId}`);}
  fireEvent.pointerDown(origin, { clientX: 0, clientY: 0 });
  for (const point of path) {fireEvent.pointerMove(window, { altKey: true, clientX: point.x, clientY: point.y });}
  return origin;
}

function headGeometry(storageKey: string) {
  const saved = loadDraft(window.localStorage, storageKey)!;
  return presentationFromIR(getHeadVersion(saved).presentation_ir, 'canvas').visuals[0].geometry;
}

describe('Redimensionado de visuales en el canvas', () => {
  it('cancela el resize al crear otra página sin perderla al soltar', () => {
    setupSelectedBar('resize-page-switch');
    drag('se', [{ x: 90, y: 60 }]);
    fireEvent.click(screen.getByRole('button', { name: 'Agregar página' }));
    expect(loadDraft(window.localStorage, 'resize-page-switch')!.versions.at(-1)!.presentation_ir.pages).toHaveLength(2);
    fireEvent.pointerUp(window, { altKey: true, clientX: 90, clientY: 60 });
    expect(loadDraft(window.localStorage, 'resize-page-switch')!.versions.at(-1)!.presentation_ir.pages).toHaveLength(2);
    expect(headGeometry('resize-page-switch')).toEqual({ height: 240, width: 752, x: 24, y: 24 });
    expect(screen.getByText(/Versión de trabajo v3/)).toBeTruthy();
  });

  it('cancela al perder foco y permite redimensionar de nuevo', () => {
    setupSelectedBar('resize-blur');
    drag('se', [{ x: 90, y: 60 }]);
    fireEvent.blur(window);
    fireEvent.pointerUp(window, { altKey: true, clientX: 90, clientY: 60 });
    expect(headGeometry('resize-blur')).toEqual({ height: 240, width: 752, x: 24, y: 24 });
    drag('se', [{ x: 30, y: 20 }]);
    fireEvent.pointerUp(window, { altKey: true, clientX: 30, clientY: 20 });
    expect(headGeometry('resize-blur')).toEqual({ height: 260, width: 782, x: 24, y: 24 });
    expect(screen.getByText(/Versión de trabajo v3/)).toBeTruthy();
  });

  it('la esquina seleccionada arrastra el tamaño y crea una versión con la geometría nueva', () => {
    const frame = setupSelectedBar('resize-draft');
    const widthBefore = frame.style.width;
    drag('se', [{ x: 40, y: 30 }, { x: 42, y: 28 }]);
    fireEvent.pointerUp(window, { altKey: true, clientX: 42, clientY: 28 });

    const geometry = headGeometry('resize-draft');
    expect(geometry).toEqual({ height: 240 + 28, width: 752 + 42, x: 24, y: 24 });
    expect(frame.style.width).not.toBe(widthBefore);
    expect(screen.getByText(/Versión de trabajo v3/)).toBeTruthy();
  });

  it('el borde izquierdo ancla el lado derecho y reduce desde la izquierda', () => {
    setupSelectedBar('resize-west');
    drag('w', [{ x: -18, y: 0 }]);
    fireEvent.pointerUp(window, { altKey: true, clientX: -18, clientY: 0 });

    expect(headGeometry('resize-west')).toEqual({ height: 240, width: 752 + 18, x: 24 - 18, y: 24 });
  });

  it('respeta los límites del canvas sin mover el ancla opuesta', () => {
    setupSelectedBar('resize-clamp');
    drag('se', [{ x: 4000, y: 4000 }]);
    fireEvent.pointerUp(window, { altKey: true, clientX: 4000, clientY: 4000 });

    expect(headGeometry('resize-clamp')).toEqual({ height: 760 - 24, width: 1200 - 24, x: 24, y: 24 });
  });

  it('aplica el mínimo de tamaño al arrastrar hacia adentro desde la esquina', () => {
    setupSelectedBar('resize-min');
    drag('nw', [{ x: 4000, y: 4000 }]);
    fireEvent.pointerUp(window, { altKey: true, clientX: 4000, clientY: 4000 });

    const right = 24 + 752;
    const bottom = 24 + 240;
    expect(headGeometry('resize-min')).toEqual({ height: 52, width: 80, x: right - 80, y: bottom - 52 });
  });

  it('Escape cancela el arrastre sin crear versión ni cambiar la geometría', () => {
    const frame = setupSelectedBar('resize-escape');
    const widthBefore = frame.style.width;
    drag('se', [{ x: 120, y: 90 }]);
    fireEvent.keyDown(window, { key: 'Escape' });
    fireEvent.pointerUp(window, { altKey: true, clientX: 120, clientY: 90 });

    expect(headGeometry('resize-escape')).toEqual({ height: 240, width: 752, x: 24, y: 24 });
    expect(frame.style.width).toBe(widthBefore);
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  });

  it('sin permiso de autoría no renderiza handles', () => {
    const seed = createAuthoringDocument();
    const document = applyOps(seed, [], {
      presentation: materializeVisuals(getHeadVersion(seed).presentation, [addVisual(createVisual('card', 0))]),
    });
    render(<VisualAuthoringEditor initialDocument={document} permissions={['consume']} />);
    const frame = screen.getByRole('button', { name: /Editar Ventas totales/ });
    fireEvent.click(frame);
    expect(resizeHandle('se')).toBeNull();
  });

  function renderCanvasWithVisuals(visuals: ReturnType<typeof createVisual>[], selectedId: string) {
    const head = getHeadVersion(createAuthoringDocument());
    const onResize = vi.fn();
    render(
      <AuthoringCanvas
        canEdit
        model={head.model}
        onAdd={vi.fn()}
        onDeselect={vi.fn()}
        onMove={vi.fn()}
        onResize={onResize}
        onSelect={vi.fn()}
        onVisualContextMenu={vi.fn()}
        onZoomChange={vi.fn()}
        presentation={{ ...head.presentation, visuals }}
        proposalPreview={false}
        selectedId={selectedId}
        viewportRef={createRef<HTMLDivElement>()}
        zoom={100}
      />,
    );
    return onResize;
  }

  it.each([
    { dx: 63, dy: 0, expected: { height: 150, width: 267, x: 200, y: 200 }, guideAxis: 'x', guidePos: '467px', handle: 'e' },
    { dx: -53, dy: 0, expected: { height: 150, width: 257, x: 143, y: 200 }, guideAxis: 'x', guidePos: '143px', handle: 'w' },
    { dx: 0, dy: 57, expected: { height: 211, width: 200, x: 200, y: 200 }, guideAxis: 'y', guidePos: '411px', handle: 's' },
    { dx: 0, dy: -59, expected: { height: 213, width: 200, x: 200, y: 137 }, guideAxis: 'y', guidePos: '137px', handle: 'n' },
  ] as const)('ajusta el borde $handle al objetivo más cercano y muestra su guía', ({ dx, dy, expected, guideAxis, guidePos, handle }) => {
    const target = createVisual('bar', 0, { geometry: { height: 150, width: 200, x: 200, y: 200 }, id: 'target' });
    const reference = createVisual('card', 1, { geometry: { height: 274, width: 324, x: 143, y: 137 }, id: 'ref' });
    const onResize = renderCanvasWithVisuals([target, reference], target.id);

    const origin = resizeHandle(handle);
    if (!origin) {throw new Error(`falta el handle ${handle}`);}
    fireEvent.pointerDown(origin, { button: 0, clientX: 0, clientY: 0, pointerId: 1 });
    fireEvent.pointerMove(window, { altKey: false, clientX: dx, clientY: dy, pointerId: 1 });

    const guide = document.querySelector(`.dv-canvas-guide--${guideAxis}`) as HTMLElement | null;
    expect(guide).not.toBeNull();
    expect(guideAxis === 'x' ? guide?.style.left : guide?.style.top).toBe(guidePos);

    fireEvent.pointerUp(window, { altKey: false, clientX: dx, clientY: dy, pointerId: 1 });
    expect(onResize).toHaveBeenCalledOnce();
    expect(onResize.mock.calls[0][0].geometry).toEqual(expected);
  });

  it.each([
    { dx: 23, dy: 0, expected: { height: 150, width: 220, x: 200, y: 200 }, handle: 'e' },
    { dx: -23, dy: 0, expected: { height: 150, width: 220, x: 180, y: 200 }, handle: 'w' },
    { dx: 0, dy: -23, expected: { height: 130, width: 200, x: 200, y: 200 }, handle: 's' },
    { dx: 0, dy: 23, expected: { height: 130, width: 200, x: 200, y: 220 }, handle: 'n' },
  ] as const)('ajusta el borde $handle a la grilla cuando no hay objetivos cercanos', ({ dx, dy, expected, handle }) => {
    const target = createVisual('bar', 0, { geometry: { height: 150, width: 200, x: 200, y: 200 }, id: 'target' });
    const onResize = renderCanvasWithVisuals([target], target.id);

    const origin = resizeHandle(handle);
    if (!origin) {throw new Error(`falta el handle ${handle}`);}
    fireEvent.pointerDown(origin, { button: 0, clientX: 0, clientY: 0, pointerId: 1 });
    fireEvent.pointerMove(window, { altKey: false, clientX: dx, clientY: dy, pointerId: 1 });

    expect(document.querySelector('.dv-canvas-guide')).toBeNull();

    fireEvent.pointerUp(window, { altKey: false, clientX: dx, clientY: dy, pointerId: 1 });
    expect(onResize).toHaveBeenCalledOnce();
    expect(onResize.mock.calls[0][0].geometry).toEqual(expected);
  });

  it.each([
    { dx: -119, dy: 0, expected: { height: 150, width: 80, x: 200, y: 200 }, handle: 'e', refGeom: { height: 100, width: 100, x: 276, y: 20 } },
    { dx: 119, dy: 0, expected: { height: 150, width: 80, x: 320, y: 200 }, handle: 'w', refGeom: { height: 100, width: 100, x: 324, y: 20 } },
    { dx: 0, dy: -97, expected: { height: 53, width: 200, x: 200, y: 200 }, handle: 's', refGeom: { height: 100, width: 100, x: 20, y: 248 } },
    { dx: 0, dy: 97, expected: { height: 53, width: 200, x: 200, y: 297 }, handle: 'n', refGeom: { height: 100, width: 100, x: 20, y: 302 } },
  ] as const)('ignora objetivos en el borde $handle que violarían el tamaño mínimo', ({ dx, dy, expected, handle, refGeom }) => {
    const target = createVisual('bar', 0, { geometry: { height: 150, width: 200, x: 200, y: 200 }, id: 'target' });
    const reference = createVisual('card', 1, { geometry: refGeom, id: 'ref' });
    const onResize = renderCanvasWithVisuals([target, reference], target.id);

    const origin = resizeHandle(handle);
    if (!origin) {throw new Error(`falta el handle ${handle}`);}
    fireEvent.pointerDown(origin, { button: 0, clientX: 0, clientY: 0, pointerId: 1 });
    fireEvent.pointerMove(window, { altKey: false, clientX: dx, clientY: dy, pointerId: 1 });

    expect(document.querySelector('.dv-canvas-guide')).toBeNull();

    fireEvent.pointerUp(window, { altKey: false, clientX: dx, clientY: dy, pointerId: 1 });
    expect(onResize).toHaveBeenCalledOnce();
    expect(onResize.mock.calls[0][0].geometry).toEqual(expected);
  });
});
