import React from 'react';
import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import { addMetric } from '../src/authoring/operations';
import { applyOps } from '../src/authoring/versioning';
import { createAuthoringDocument } from '../src/authoring/seed';

beforeEach(() => { window.localStorage.setItem('dataviz-demo-lang', 'es'); });

describe('atomic authoring permission guards', () => {
  it('keeps undo disabled without revert permission', () => {
    const base = createAuthoringDocument();
    const doc = applyOps(base, [addMetric({ ...base.versions[0].model.metrics[0], name: 'New_metric' })]);
    const changed = vi.fn();
    render(<VisualAuthoringEditor initialDocument={doc} permissions={['consume', 'author']} onDocumentChange={changed} />);
    expect((screen.getByRole('button', { name: 'Deshacer última acción (Ctrl + Z)' }) as HTMLButtonElement).disabled).toBe(true);
    fireEvent.keyDown(screen.getByTestId('authoring-editor-root'), { key: 'z', ctrlKey: true });
    expect(changed).not.toHaveBeenCalled();
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  });

  it('denies authoring mutations without author permission', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} permissions={['consume']} />);
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    expect(screen.getByText(/Versión de trabajo v1/)).toBeTruthy();
    expect(screen.getByRole('alert').textContent).toMatch(/permiso para crear o modificar/);
  });

  it('guards consume independently and exposes no local publish controls', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} permissions={['author']} />);
    expect(screen.getByText('Vista').getAttribute('aria-disabled')).toBe('true');
    expect(screen.getByText('Publicación no disponible')).toBeTruthy();
    expect(screen.queryByRole('button', { name: /Publicar|Aprobar/ })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  });

  it('guards request-publication and connection-management callbacks separately', () => {
    const request = vi.fn();
    const connections = vi.fn();
    const { rerender } = render(
      <VisualAuthoringEditor
        initialDocument={createAuthoringDocument()}
        onManageConnections={connections}
        onRequestPublication={request}
        permissions={['consume']}
      />,
    );
    expect((screen.getByRole('button', { name: /Solicitar publicación v\d+/ }) as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByRole('button', { name: 'Conexiones' }) as HTMLButtonElement).disabled).toBe(true);

    rerender(
      <VisualAuthoringEditor
        initialDocument={createAuthoringDocument()}
        onManageConnections={connections}
        onRequestPublication={request}
        permissions={['consume', 'request_publish', 'manage_connections']}
      />,
    );
    fireEvent.click(screen.getByRole('button', { name: /Solicitar publicación v\d+/ }));
    fireEvent.click(screen.getByRole('button', { name: 'Conexiones' }));
    expect(request).toHaveBeenCalledWith(1);
    expect(connections).toHaveBeenCalledOnce();
  });

  it('guards revert independently from authoring', async () => {
    const seed = createAuthoringDocument();
    const edited = applyOps(seed, [
      addMetric({ expression: { kind: 'literal', value: 1 }, name: 'ExtraMetric' }),
    ]);
    render(<VisualAuthoringEditor initialDocument={edited} permissions={['consume', 'author']} />);
    fireEvent.click(screen.getByRole('button', { name: /Versiones 2/ }));
    expect((await screen.findByRole('button', { name: 'Restaurar versi\u00F3n 1' }) as HTMLButtonElement).disabled).toBe(true);
  });
});
