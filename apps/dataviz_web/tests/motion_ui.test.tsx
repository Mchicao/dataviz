import React from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MotionEditor } from '../src/motion/MotionEditor';
import { fetchMotionArtifact, reviewMotion, validateMotionSpec } from '../src/motion/client';
import type { MotionSpec } from '../src/motion/client';
import type { AnalysisSnapshot } from '../src/analysis/client';
import type { RuntimeFetch } from '../src/runtime/http';

afterEach(cleanup);
const snapshot: AnalysisSnapshot = {
  schema_version: '1.0.0', snapshot_id: 'snapshot-1', tenant_id: 'tenant-1', project_id: 'project-1', query_hash: 'a'.repeat(64), version_ref: 'v1',
  created_at: '2026-10-08T12:00:00Z', expires_at: '2099-10-09T12:00:00Z', source_refs: ['sales'], policy_ref: 'acl:reader',
  columns: ['Sales'], rows: [{ Sales: 42 }], evidence: [{ evidence_id: 'evidence-1', source_ref: 'sales', observed_at: '2026-10-08T11:00:00Z', content_hash: 'b'.repeat(64), query_ref: null }], freshness: 'fresh', lineage_refs: [], policy_decisions: [],
};
const spec: MotionSpec = { schema_version: '1.0.0', motion_id: 'sales', snapshot_id: 'snapshot-1', snapshot_hash: 'c'.repeat(64), title: 'Ventas', format: 'landscape', fps: 30, background: '#111827', foreground: '#f8fafc', accent: '#38bdf8', scenes: [{ scene_id: 'first', kind: 'metric', title: 'Total', annotation: 'Ventas observadas', duration_seconds: 4, binding: { row: 0, column: 'Sales', evidence_id: 'evidence-1' }, bar_maximum: null }] };

describe('Motion editing and approval', () => {
  const job = { job_id: 'job-1', snapshot_id: snapshot.snapshot_id, snapshot_hash: spec.snapshot_hash, spec_hash: 'd'.repeat(64), status: 'prepared' };
  const connection = { projectId: snapshot.project_id, authToken: 'test' };
  const click = (name: string) => fireEvent.click(screen.getByRole('button', { name }));

  it('rehearses through scene boundaries, pauses, scrubs, warns about pace and replays', async () => {
    const second = { ...spec.scenes[0], scene_id: 'second', title: 'Margen', annotation: 'Una explicación demasiado larga para dos segundos', duration_seconds: 2 };
    const fetchImpl: RuntimeFetch = async () => ({ ok: true, status: 200, statusText: '', json: async () => ({ spec: { ...spec, scenes: [...spec.scenes, second] } }) });
    render(<MotionEditor connection={{ ...connection, fetchImpl }} snapshot={snapshot} />);
    click('Crear video de este análisis');
    click('Preparar escenas');
    const slider = await screen.findByRole('slider');
    expect(screen.getByText('00:00.0 / 00:06.0')).toBeTruthy();
    vi.useFakeTimers();
    try {
      click('Reproducir');
      act(() => {vi.advanceTimersByTime(4000);});
      expect(screen.getByLabelText('Vista previa de escena 2')).toBeTruthy();
      expect(screen.getByText(/Mucho texto/)).toBeTruthy();
      click('Pausar');
      act(() => {vi.advanceTimersByTime(1000);});
      expect(screen.getByText('00:04.0 / 00:06.0')).toBeTruthy();
      fireEvent.change(slider, { target: { value: '1.5' } });
      expect(screen.getByLabelText('Vista previa de escena 1')).toBeTruthy();
      expect(screen.getByText('00:01.5 / 00:06.0')).toBeTruthy();
      fireEvent.click(screen.getByRole('button', { name: /Margen/ }));
      click('Reproducir');
      act(() => {vi.advanceTimersByTime(2000);});
      expect(screen.getByText('00:06.0 / 00:06.0')).toBeTruthy();
      click('Reproducir');
      expect(screen.getByText('00:00.0 / 00:06.0')).toBeTruthy();
      click('Ver escena 2');
      fireEvent.change(screen.getByLabelText('Duración de escena 2 (segundos)'), { target: { value: '4' } });
      expect(screen.getByText('00:04.0 / 00:08.0')).toBeTruthy();
      expect(screen.getByText('Lectura cómoda')).toBeTruthy();
    } finally {vi.useRealTimers();}
  });

  it('loads a prepared job by GET and requires fresh approval even for the same job', async () => {
    const calls: string[] = [];
    const fetchImpl: RuntimeFetch = async (url, init) => {
      calls.push(`${init.method} ${url}`);
      return { ok: true, status: 200, statusText: '', json: async () => url.endsWith('/render') ? { ...job, status: 'queued' } : { spec, job } };
    };
    render(<MotionEditor connection={{ ...connection, fetchImpl }} snapshot={snapshot} />);
    click('Crear video de este análisis');
    for (let attempt = 0; attempt < 2; attempt += 1) {
      fireEvent.change(screen.getByLabelText('ID del trabajo preparado'), { target: { value: ' job-1 ' } });
      click('Revisar trabajo');
      await screen.findByRole('checkbox');
      expect(screen.getByDisplayValue('job-1').hasAttribute('readonly')).toBe(true);
      expect(screen.getByRole('button', { name: 'Generar video' }).hasAttribute('disabled')).toBe(true);
      fireEvent.click(screen.getByRole('checkbox'));
    }
    const reviewRequest = 'GET /api/projects/project-1/motion/job-1/review';
    expect(calls).toEqual([reviewRequest, reviewRequest]);
    click('Generar video');
    await screen.findByRole('button', { name: 'Cancelar video' });
    expect(calls[2]).toBe('POST /api/projects/project-1/motion/job-1/render');
  });

  it('discards a pending review and pasted ID when the analysis changes', async () => {
    let release = () => {};
    const pending = new Promise<void>((resolve) => {release = resolve;});
    let started = false;
    const fetchImpl: RuntimeFetch = async () => {
      started = true;
      await pending;
      return { ok: true, status: 200, statusText: '', json: async () => ({ spec, job }) };
    };
    const props = { ...connection, fetchImpl };
    const view = render(<MotionEditor connection={props} snapshot={snapshot} />);
    click('Crear video de este análisis');
    fireEvent.change(screen.getByLabelText('ID del trabajo preparado'), { target: { value: job.job_id } });
    click('Revisar trabajo');
    await waitFor(() => expect(started).toBe(true));
    view.rerender(<MotionEditor connection={props} snapshot={{ ...snapshot, snapshot_id: 'new' }} />);
    await act(async () => {release(); await pending;});
    expect(screen.queryByDisplayValue(job.job_id)).toBeNull();
    expect(screen.queryByRole('checkbox')).toBeNull();
    expect(screen.queryByRole('slider')).toBeNull();
    expect(screen.getByRole('button', { name: 'Preparar escenas' }).hasAttribute('disabled')).toBe(false);
  });

  it('rejects mismatched review jobs, snapshots, hashes, statuses and unauthorized scenes', async () => {
    for (const response of [
      { spec, job: { ...job, job_id: 'other' } }, { spec, job: { ...job, snapshot_id: 'other' } },
      { spec, job: { ...job, status: 'queued' } }, { spec, job: { ...job, spec_hash: 'invalid' } },
      { spec, job: { ...job, snapshot_hash: 'a'.repeat(64) } }, { spec: { ...spec, snapshot_id: 'other' }, job },
      { spec: { ...spec, scenes: [{ ...spec.scenes[0], binding: { ...spec.scenes[0].binding, row: 1 } }] }, job },
      { spec: { ...spec, fps: 99 }, job },
    ]) {
      const fetchImpl: RuntimeFetch = async () => ({ ok: true, status: 200, statusText: '', json: async () => response });
      await expect(reviewMotion({ ...connection, fetchImpl }, snapshot, job.job_id)).rejects.toThrow();
    }
  });

  it('invalidates a prepared job and render confirmation when the scene changes, preserves edits while collapsed', async () => {
    const calls: string[] = [];
    const fetchImpl: RuntimeFetch = async (url) => {calls.push(url); return { ok: true, status: 200, statusText: '', json: async () => url.endsWith('/draft') ? { spec } : { job_id: 'job-1', snapshot_id: 'snapshot-1', spec_hash: 'd'.repeat(64), status: 'prepared' } };};
    render(<MotionEditor connection={{ projectId: 'project-1', authToken: 'test', fetchImpl }} snapshot={snapshot} />);
    fireEvent.click(screen.getByRole('button', { name: 'Crear video de este análisis' }));
    fireEvent.click(screen.getByRole('button', { name: 'Preparar escenas' }));
    await screen.findByLabelText('Título de escena 1');
    fireEvent.click(screen.getByRole('button', { name: 'Validar escenas' }));
    await screen.findByRole('button', { name: 'Generar video' });
    expect(screen.getByRole('button', { name: 'Generar video' }).hasAttribute('disabled')).toBe(true);
    fireEvent.click(screen.getByRole('checkbox'));
    expect(screen.getByRole('button', { name: 'Generar video' }).hasAttribute('disabled')).toBe(false);
    fireEvent.change(screen.getByLabelText('Texto de escena 1'), { target: { value: 'Nuevo texto' } });
    expect(screen.queryByRole('button', { name: 'Generar video' })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Ocultar editor de video' }));
    fireEvent.click(screen.getByRole('button', { name: 'Crear video de este análisis' }));
    expect((screen.getByLabelText('Texto de escena 1') as HTMLTextAreaElement).value).toBe('Nuevo texto');
    expect(calls.some((url) => url.endsWith('/render'))).toBe(false);
  });

  it('sends the exact prepared job hash only after explicit render confirmation', async () => {
    let approvedBody = '';
    const fetchImpl: RuntimeFetch = async (url, init) => {if (url.endsWith('/render')) {approvedBody = init.body ?? '';}
      return { ok: true, status: 200, statusText: '', json: async () => url.endsWith('/draft') ? { spec } : { job_id: 'job-1', snapshot_id: 'snapshot-1', spec_hash: 'd'.repeat(64), status: url.endsWith('/render') ? 'rendering' : 'prepared' } };};
    render(<MotionEditor connection={{ projectId: 'project-1', authToken: 'test', fetchImpl }} snapshot={snapshot} />);
    fireEvent.click(screen.getByRole('button', { name: 'Crear video de este análisis' })); fireEvent.click(screen.getByRole('button', { name: 'Preparar escenas' }));
    await screen.findByLabelText('Título de escena 1'); fireEvent.click(screen.getByRole('button', { name: 'Validar escenas' }));
    await screen.findByRole('button', { name: 'Generar video' }); fireEvent.click(screen.getByRole('checkbox')); fireEvent.click(screen.getByRole('button', { name: 'Generar video' }));
    await waitFor(() => expect(JSON.parse(approvedBody)).toEqual({ spec_hash: 'd'.repeat(64) }));
    await screen.findByRole('button', { name: 'Cancelar video' });
  });

  it('rejects missing evidence, nonnumeric cells and timelines exceeding the limit', () => {
    expect(() => validateMotionSpec(spec, snapshot)).not.toThrow();
    expect(() => validateMotionSpec({ ...spec, scenes: [{ ...spec.scenes[0], binding: { ...spec.scenes[0].binding, evidence_id: 'invented' } }] }, snapshot)).toThrow();
    expect(() => validateMotionSpec(spec, { ...snapshot, rows: [{ Sales: '42' }] })).toThrow();
    expect(() => validateMotionSpec({ ...spec, scenes: Array.from({ length: 16 }, (_, index) => ({ ...spec.scenes[0], scene_id: `scene_${index}`, duration_seconds: 12 })) }, snapshot)).toThrow(/180/);
  });

  it('accepts audio only within the contract bounds: gain at or below 0 dB and fades of at most 5 seconds', () => {
    const audio = { asset_id: 'soundtrack', sha256: 'e'.repeat(64), gain_db: -12, fade_in_seconds: 0.3, fade_out_seconds: 5 };
    expect(() => validateMotionSpec({ ...spec, audio }, snapshot)).not.toThrow();
    expect(() => validateMotionSpec({ ...spec, audio: { ...audio, gain_db: 0 } }, snapshot)).not.toThrow();
    expect(() => validateMotionSpec({ ...spec, audio: { ...audio, gain_db: 0.1 } }, snapshot)).toThrow(/volumen/i);
    expect(() => validateMotionSpec({ ...spec, audio: { ...audio, fade_in_seconds: 5.5 } }, snapshot)).toThrow(/transiciones/i);
    expect(() => validateMotionSpec({ ...spec, audio: { ...audio, fade_out_seconds: 5.5 } }, snapshot)).toThrow(/transiciones/i);
  });

  it('downloads through the fetch of the connection', async () => {
    const urls: string[] = [];
    const fetchImpl: RuntimeFetch = async (url) => {urls.push(url); return new Response('video');};
    const artifact = await fetchMotionArtifact({ ...connection, fetchImpl }, { ...job, status: 'completed' }, 'video');
    await expect(artifact.text()).resolves.toBe('video');
    expect(urls).toEqual(['/api/projects/project-1/motion/job-1/video']);
  });

  it('leaves cleared number fields empty instead of showing NaN', async () => {
    const audio = { asset_id: 'soundtrack', sha256: 'e'.repeat(64), gain_db: -12, fade_in_seconds: 1, fade_out_seconds: 1 };
    const scenes = [{ ...spec.scenes[0], kind: 'bar' as const, bar_maximum: 50 }];
    const fetchImpl: RuntimeFetch = async () => ({ ok: true, status: 200, statusText: '', json: async () => ({ spec: { ...spec, audio, scenes } }) });
    const errors = vi.spyOn(console, 'error').mockImplementation(() => {});
    render(<MotionEditor connection={{ ...connection, fetchImpl }} snapshot={snapshot} />);
    click('Crear video de este análisis');
    click('Preparar escenas');
    await screen.findByLabelText('Título de escena 1');
    for (const name of ['Volumen (dB)', 'Entrada de audio (segundos)', 'Salida de audio (segundos)', 'Fila de escena 1', 'Máximo de barra 1']) {
      fireEvent.change(screen.getByLabelText(name), { target: { value: '' } });
      expect(screen.getByLabelText<HTMLInputElement>(name).value).toBe('');
    }
    expect(errors).not.toHaveBeenCalled();
    errors.mockRestore();
  });

  it('downloads completed assets with bearer auth and rejects redirects without trusting an output URL', async () => {
    const calls: { endpoint: string; init?: RequestInit }[] = [];
    const fetchImpl: typeof fetch = async (input, init) => {calls.push({ endpoint: String(input), init }); return new Response('video', { status: 200 });};
    const job = { job_id: 'job/1', snapshot_id: 'snapshot-1', spec_hash: 'd'.repeat(64), status: 'completed' as const, output_url: 'https://untrusted.invalid/output' };
    const artifact = await fetchMotionArtifact({ projectId: 'project/1', authToken: 'fixture-token' }, job, 'video', undefined, fetchImpl);
    await expect(artifact.text()).resolves.toBe('video');
    expect(calls[0]).toEqual({ endpoint: '/api/projects/project%2F1/motion/job%2F1/video', init: { method: 'GET', headers: { Authorization: 'Bearer fixture-token' }, signal: undefined, redirect: 'error' } });
    await expect(fetchMotionArtifact({ projectId: 'project/1' }, job, 'captions', undefined, fetchImpl)).rejects.toThrow(/sesión/);
    expect(calls).toHaveLength(1);
  });
});
