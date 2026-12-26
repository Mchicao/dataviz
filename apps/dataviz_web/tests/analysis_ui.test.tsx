import React from 'react';
import { afterEach, describe, expect, it } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import AnalysisEntry from '../src/analysis/AnalysisEntry';
import type { RuntimeFetch, RuntimeResponse } from '../src/runtime/http';

afterEach(cleanup);
describe('Analysis surface', () => {
  it('opens only the requested saved analysis for video review', async () => {
    const snapshot = { schema_version: '1.0.0', snapshot_id: 'saved', tenant_id: 'tenant', project_id: 'project-1',
      query_hash: 'a'.repeat(64), version_ref: 'version', created_at: '2026-12-01T00:00:00Z', expires_at: '2099-01-01T00:00:00Z',
      source_refs: ['sales'], policy_ref: 'reader', columns: ['Sales'], rows: [{ Sales: 42 }], freshness: 'fresh',
      evidence: [{ evidence_id: 'ref', source_ref: 'sales', observed_at: '2026-12-01T00:00:00Z', content_hash: 'b'.repeat(64), query_ref: null }],
      lineage_refs: [], policy_decisions: [] };
    const fetchImpl: RuntimeFetch = async () => ({ ok: true, status: 200, statusText: '', json: async () => snapshot });
    render(<AnalysisEntry projectId="project-1" authToken="test-token" fetchImpl={fetchImpl} />);
    for (const value of ['different', 'saved']) {
      fireEvent.change(screen.getByLabelText('Identificador del análisis'), { target: { value } });
      fireEvent.click(screen.getByRole('button', { name: 'Abrir análisis' }));
      if (value === 'different') {
        await screen.findByRole('alert');
        expect(screen.queryByRole('table')).toBeNull();
      }
    }
    await screen.findByRole('button', { name: 'Crear video de este análisis' });
    expect(screen.getByRole('cell').textContent).toBe('42');
  });

  it('shows connection required and never presents invented server data', () => {
    render(<AnalysisEntry projectId="" />);
    expect(screen.getByRole('status').textContent).toContain('Conexión requerida');
    expect(screen.getByRole('button', { name: 'Consultar' }).hasAttribute('disabled')).toBe(true);
    expect(screen.queryByRole('table')).toBeNull();
  });

  it('retains input when the query panel is collapsed and expanded', () => {
    render(<AnalysisEntry projectId="project-1" authToken="test-token" />);
    fireEvent.change(screen.getByLabelText('Pregunta'), { target: { value: '¿Cuánto vendimos?' } });
    fireEvent.click(screen.getByRole('button', { name: 'Ocultar consultas' }));
    expect(screen.queryByRole('textbox', { name: 'Pregunta' })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Consultas' }));
    expect((screen.getByLabelText('Pregunta') as HTMLTextAreaElement).value).toBe('¿Cuánto vendimos?');
  });

  it('renders permission denial as a recoverable error without data', async () => {
    const fetchImpl: RuntimeFetch = async () => ({ ok: false, status: 403, statusText: 'Forbidden', json: async () => ({}) });
    render(<AnalysisEntry projectId="project-1" authToken="test-token" fetchImpl={fetchImpl} />);
    fireEvent.change(screen.getByLabelText('Pregunta'), { target: { value: 'Total ventas' } });
    fireEvent.click(screen.getByRole('button', { name: 'Consultar' }));
    await waitFor(() => expect(screen.getByRole('alert').textContent).toContain('no tiene acceso'));
    expect(screen.queryByRole('table')).toBeNull();
    expect(screen.getByRole('button', { name: 'Consultar' }).hasAttribute('disabled')).toBe(false);
  });

  it('cancels a pending query and does not render its late answer', async () => {
    const fetchImpl: RuntimeFetch = async (_url, init) => new Promise((_resolve, reject) => {init.signal?.addEventListener('abort', () => reject(new DOMException('cancel', 'AbortError')), { once: true });});
    render(<AnalysisEntry projectId="project-1" authToken="test-token" fetchImpl={fetchImpl} />);
    fireEvent.change(screen.getByLabelText('Pregunta'), { target: { value: 'Total ventas' } });
    fireEvent.click(screen.getByRole('button', { name: 'Consultar' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Cancelar' }));
    await waitFor(() => expect(screen.getByRole('alert').textContent).toContain('cancelada'));
    expect(screen.queryByText('Respuesta')).toBeNull();
  });

  it.each(['as_of', 'observed_at'])('keeps malformed knowledge %s recoverable instead of crashing the result view', async (field) => {
    const result = { schema_version: '1.0.0', as_of: '2026-10-08T12:00:00Z', project_id: 'project-1', items: [{ id: 'document-1', source_id: 'public-docs', title: 'Sales evidence', text: 'Public sales evidence', source_url: null, updated_at: null, observed_at: '2026-10-08T11:00:00Z', kind: 'document' }], truncated: false };
    const invalid = field === 'as_of' ? { ...result, as_of: 'invalid' } : { ...result, items: [{ ...result.items[0], observed_at: 'invalid' }] };
    let attempts = 0;
    const fetchImpl: RuntimeFetch = async () => ({ ok: true, status: 200, statusText: '', json: async () => attempts++ === 0 ? invalid : result });
    render(<AnalysisEntry projectId="project-1" authToken="test-token" fetchImpl={fetchImpl} />);
    fireEvent.change(screen.getByLabelText('Buscar'), { target: { value: 'Sales' } });
    fireEvent.click(screen.getByRole('button', { name: 'Buscar conocimiento' }));
    expect((await screen.findByRole('alert')).textContent).toContain('fechas');
    expect(screen.queryByRole('heading', { name: 'Conocimiento encontrado' })).toBeNull();
    expect((screen.getByLabelText('Buscar') as HTMLInputElement).value).toBe('Sales');
    fireEvent.click(screen.getByRole('button', { name: 'Buscar conocimiento' }));
    await screen.findByRole('heading', { name: 'Sales evidence' });
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it.each([
    { projectId: 'project-2' },
    { authToken: 'replacement-session' },
    { versionId: 'v2' },
    { baseUrl: '/other-service' },
  ])('discards late answers after the connection changes: %j', async (change) => {
    let resolveOld!: (response: RuntimeResponse) => void;
    const oldResponse = new Promise<RuntimeResponse>((resolve) => {resolveOld = resolve;});
    let oldSignal: AbortSignal | undefined;
    let calls = 0;
    const fetchImpl: RuntimeFetch = async (_url, init) => {
      if (calls++ === 0) {oldSignal = init.signal; return oldResponse;}
      return { ok: true, status: 200, statusText: '', json: async () => ({ answer: 'Current answer', citations: [], snapshots: [], knowledge: [], steps: 1, provider: 'fixture' }) };
    };
    const connection = { projectId: 'project-1', authToken: 'test-token', versionId: 'v1', fetchImpl };
    const view = render(<AnalysisEntry {...connection} />);
    fireEvent.change(screen.getByLabelText('Pregunta'), { target: { value: 'Sales' } });
    fireEvent.click(screen.getByRole('button', { name: 'Consultar' }));
    await waitFor(() => expect(oldSignal).toBeDefined());
    view.rerender(<AnalysisEntry {...connection} {...change} />);
    expect(oldSignal?.aborted).toBe(true);
    fireEvent.click(screen.getByRole('button', { name: 'Consultar' }));
    await screen.findByText('Current answer');
    await act(async () => {resolveOld({ ok: true, status: 200, statusText: '', json: async () => ({ answer: 'Obsolete answer', citations: [], snapshots: [], knowledge: [], steps: 1, provider: 'fixture' }) }); await oldResponse;});
    expect(screen.queryByText('Obsolete answer')).toBeNull();
    expect(screen.getByText('Current answer')).toBeDefined();
    expect(screen.queryByRole('alert')).toBeNull();
  });
});
