import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import { addVisual, materializeVisuals } from '../src/authoring/visualOperations';
import { applyOps, getHeadVersion } from '../src/authoring/versioning';
import { createAuthoringDocument, createVisual } from '../src/authoring/seed';
import { loadDraft } from '../src/authoring/storage';
import { presentationFromIR } from '../src/authoring/presentationBridge';
import type { AuthoringPermission } from '../src/authoring/permissions';

afterEach(() => {
  cleanup();
  window.localStorage.clear();
});

const DEFAULT_GEOMETRY = { height: 240, width: 752, x: 24, y: 24 };
const BAR_TITLE = 'Ventas por región';

function setupSelectedBar(storageKey: string) {
  render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey={storageKey} />);
  fireEvent.click(screen.getByRole('button', { name: 'Barras' }));
  const frame = screen.getByRole('button', { name: new RegExp(`Editar ${BAR_TITLE}`) });
  fireEvent.click(frame);
  return frame as HTMLElement;
}

function renderWithBar(
  storageKey: string,
  geometry: typeof DEFAULT_GEOMETRY,
  permissions?: readonly AuthoringPermission[],
) {
  const seed = createAuthoringDocument();
  const bar = { ...createVisual('bar', 0), geometry };
  const document = applyOps(seed, [], {
    presentation: materializeVisuals(getHeadVersion(seed).presentation, [addVisual(bar)]),
  });
  render(<VisualAuthoringEditor initialDocument={document} permissions={permissions} storageKey={storageKey} />);
  const frame = screen.getByRole('button', { name: new RegExp(`Editar ${BAR_TITLE}`) });
  fireEvent.click(frame);
  return frame as HTMLElement;
}

function headInfo(storageKey: string) {
  const saved = loadDraft(window.localStorage, storageKey)!;
  const head = getHeadVersion(saved);
  const visuals = presentationFromIR(head.presentation_ir, 'canvas').visuals;
  return {
    bar: visuals.find((visual) => visual.title === BAR_TITLE) ?? null,
    message: head.message,
    messages: saved.versions.map((version) => version.message),
    visualCount: visuals.length,
    versionCount: saved.versions.length,
  };
}

describe('Atajos de teclado del canvas de autoría', () => {
  it('las flechas mueven el visual seleccionado y Shift+flechas lo redimensionan con el mismo paso', () => {
    const frame = setupSelectedBar('keyboard-nudge');

    fireEvent.keyDown(frame, { key: 'ArrowRight' });
    fireEvent.keyDown(frame, { key: 'ArrowDown' });
    expect(headInfo('keyboard-nudge').bar?.geometry).toEqual({ height: 240, width: 752, x: 32, y: 32 });
    expect(headInfo('keyboard-nudge').message).toBe(`Mover ${BAR_TITLE}`);

    fireEvent.keyDown(frame, { key: 'ArrowRight', shiftKey: true });
    fireEvent.keyDown(frame, { key: 'ArrowDown', shiftKey: true });
    expect(headInfo('keyboard-nudge').bar?.geometry).toEqual({ height: 248, width: 760, x: 32, y: 32 });
    expect(headInfo('keyboard-nudge').message).toBe(`Redimensionar ${BAR_TITLE}`);
    expect(headInfo('keyboard-nudge').versionCount).toBe(6);
  });

  it('Shift+flechas respetan los límites del canvas sin mover la esquina fija', () => {
    const frame = renderWithBar('keyboard-bounds', { height: 240, width: 752, x: 1200 - 752, y: 760 - 240 });

    fireEvent.keyDown(frame, { key: 'ArrowRight', shiftKey: true });
    fireEvent.keyDown(frame, { key: 'ArrowDown', shiftKey: true });
    expect(headInfo('keyboard-bounds').bar?.geometry).toEqual({ height: 240, width: 752, x: 448, y: 520 });

    fireEvent.keyDown(frame, { key: 'ArrowLeft', shiftKey: true });
    fireEvent.keyDown(frame, { key: 'ArrowUp', shiftKey: true });
    expect(headInfo('keyboard-bounds').bar?.geometry).toEqual({ height: 232, width: 744, x: 448, y: 520 });
  });

  it('Shift+flechas aplican el mismo tamaño mínimo que los handles del puntero', () => {
    renderWithBar('keyboard-min', { height: 52, width: 80, x: 24, y: 24 });
    const frame = screen.getByRole('button', { name: new RegExp(`Editar ${BAR_TITLE}`) });
    fireEvent.keyDown(frame, { key: 'ArrowLeft', shiftKey: true });
    fireEvent.keyDown(frame, { key: 'ArrowUp', shiftKey: true });

    expect(headInfo('keyboard-min').bar?.geometry).toEqual({ height: 52, width: 80, x: 24, y: 24 });
  });

  it('Backspace elimina por el mismo camino versionado que Supr', () => {
    const backspaceFrame = setupSelectedBar('keyboard-backspace');
    fireEvent.keyDown(backspaceFrame, { key: 'Backspace' });
    const backspaceState = headInfo('keyboard-backspace');

    cleanup();
    const deleteFrame = setupSelectedBar('keyboard-delete');
    fireEvent.keyDown(deleteFrame, { key: 'Delete' });
    const deleteState = headInfo('keyboard-delete');

    expect(backspaceState).toEqual(deleteState);
    expect(backspaceState.message).toBe(`Eliminar ${BAR_TITLE}`);
    expect(backspaceState.visualCount).toBe(0);
    expect(backspaceState.versionCount).toBe(3);
  });

  it('Escape deselecciona sin versionar y no roba el foco', () => {
    const frame = setupSelectedBar('keyboard-escape');
    frame.focus();
    fireEvent.keyDown(frame, { key: 'Escape' });

    expect(frame.getAttribute('aria-pressed')).toBe('false');
    expect(frame.dataset.selected).toBeUndefined();
    expect(document.activeElement).toBe(frame);
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();

    fireEvent.keyDown(frame, { key: 'ArrowLeft' });
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
    expect(headInfo('keyboard-escape').bar?.geometry).toEqual(DEFAULT_GEOMETRY);
  });

  it('sin permiso de autoría el teclado no mueve, redimensiona ni elimina; Escape sí deselecciona', () => {
    const frame = renderWithBar('keyboard-perms', DEFAULT_GEOMETRY, ['consume']);

    fireEvent.keyDown(frame, { key: 'ArrowLeft' });
    fireEvent.keyDown(frame, { key: 'ArrowRight', shiftKey: true });
    fireEvent.keyDown(frame, { key: 'Delete' });
    fireEvent.keyDown(frame, { key: 'Backspace' });
    expect(headInfo('keyboard-perms')).toEqual({
      bar: expect.objectContaining({ geometry: DEFAULT_GEOMETRY }),
      message: expect.any(String),
      messages: expect.any(Array),
      visualCount: 1,
      versionCount: 2,
    });

    fireEvent.keyDown(frame, { key: 'Escape' });
    expect(frame.getAttribute('aria-pressed')).toBe('false');
  });

  it('el teclado y el puntero producen las mismas operaciones y mensajes versionados', () => {
    const kbFrame = setupSelectedBar('keyboard-equiv');
    fireEvent.keyDown(kbFrame, { key: 'ArrowRight' });
    fireEvent.keyDown(kbFrame, { key: 'ArrowDown' });
    fireEvent.keyDown(kbFrame, { key: 'ArrowRight', shiftKey: true });
    fireEvent.keyDown(kbFrame, { key: 'ArrowDown', shiftKey: true });
    const keyboard = headInfo('keyboard-equiv');

    cleanup();
    const ptFrame = setupSelectedBar('pointer-equiv');
    fireEvent.pointerDown(ptFrame, { button: 0, clientX: 0, clientY: 0 });
    fireEvent.pointerMove(window, { altKey: true, clientX: 8, clientY: 8 });
    fireEvent.pointerUp(window, { altKey: true, clientX: 8, clientY: 8 });
    const eastHandle = document.querySelector('[data-resize-handle="e"]') as HTMLElement;
    fireEvent.pointerDown(eastHandle, { clientX: 0, clientY: 0 });
    fireEvent.pointerMove(window, { altKey: true, clientX: 8, clientY: 0 });
    fireEvent.pointerUp(window, { altKey: true, clientX: 8, clientY: 0 });
    const southHandle = document.querySelector('[data-resize-handle="s"]') as HTMLElement;
    fireEvent.pointerDown(southHandle, { clientX: 0, clientY: 0 });
    fireEvent.pointerMove(window, { altKey: true, clientX: 0, clientY: 8 });
    fireEvent.pointerUp(window, { altKey: true, clientX: 0, clientY: 8 });
    const pointer = headInfo('pointer-equiv');

    expect(keyboard.bar?.geometry).toEqual({ height: 248, width: 760, x: 32, y: 32 });
    expect(pointer.bar).toEqual(keyboard.bar);
    expect(pointer.message).toBe(keyboard.message);
    expect(pointer.visualCount).toBe(keyboard.visualCount);
    expect(pointer.messages.slice(-3)).toEqual(keyboard.messages.slice(-3));
    expect(pointer.versionCount).toBe(keyboard.versionCount - 1);
  });
});
