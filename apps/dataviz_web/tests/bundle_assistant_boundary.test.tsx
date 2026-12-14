import React from 'react';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, test, vi } from 'vitest';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import * as boundary from '../src/authoring/assistantBoundary';
import { createAuthoringDocument } from '../src/authoring/seed';
import { getHeadVersion } from '../src/authoring/versioning';
import type { Document } from '../src/authoring/types';

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  window.localStorage.clear();
});

test('loads the assistant only on first opening, recovers download failure and preserves governed editing and draft state', async () => {
  window.localStorage.setItem('dataviz-demo-lang', 'es');
  const assistant = await import('../src/authoring/DeferredAssistant');
  let finishLoading!: (module: typeof assistant) => void;
  const pending = new Promise<typeof assistant>((resolve) => { finishLoading = resolve; });
  const load = vi.spyOn(boundary, 'loadDeferredAssistant')
    .mockRejectedValueOnce(new Error('chunk unavailable'))
    .mockReturnValueOnce(pending);
  let saved: Document | null = null;
  render(<VisualAuthoringEditor
    defaultCollapsedPanes={['agent', 'filters']}
    initialDocument={createAuthoringDocument()}
    onDocumentChange={(document) => { saved = document; }}
  />);
  expect(load).not.toHaveBeenCalled();
  expect(screen.queryByRole('textbox', { name: 'Describe el dashboard' })).toBeNull();

  fireEvent.click(screen.getByRole('button', { name: 'Expandir asistente' }));
  expect((await screen.findByRole('alert')).textContent).toContain('No se pudo cargar el asistente.');
  fireEvent.click(screen.getByRole('button', { name: 'Reintentar' }));
  await waitFor(() => expect(load).toHaveBeenCalledTimes(2));
  expect(screen.getByText('Cargando asistente…')).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Minimizar asistente' }));
  await act(async () => { finishLoading(assistant); });
  expect(screen.queryByRole('textbox', { name: 'Describe el dashboard' })).toBeNull();

  fireEvent.click(screen.getByRole('button', { name: 'Expandir asistente' }));
  const prompt = await screen.findByRole('textbox', { name: 'Describe el dashboard' });
  fireEvent.change(prompt, { target: { value: 'Keep this draft' } });
  fireEvent.click(screen.getByRole('button', { name: 'Minimizar asistente' }));
  fireEvent.click(screen.getByRole('button', { name: 'Expandir asistente' }));
  expect((screen.getByRole('textbox', { name: 'Describe el dashboard' }) as HTMLTextAreaElement).value).toBe('Keep this draft');
  expect(load).toHaveBeenCalledTimes(2);

  fireEvent.click(screen.getByRole('button', { name: 'Diseña un resumen ejecutivo' }));
  expect(screen.getByText('Vista previa, sin aplicar')).toBeTruthy();
  expect(saved).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Rechazar' }));
  expect(screen.queryByText('Vista previa, sin aplicar')).toBeNull();
  expect(saved).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Diseña un resumen ejecutivo' }));
  fireEvent.click(screen.getByRole('button', { name: 'Aplicar propuesta' }));
  expect(saved).not.toBeNull();
  expect(getHeadVersion(saved!).presentation.visuals).toHaveLength(4);
  expect(getHeadVersion(saved!).number).toBe(2);
});
