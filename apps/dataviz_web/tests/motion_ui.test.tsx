import React from 'react';
import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MotionEditor } from '../src/motion/MotionEditor';
import { fetchMotionArtifact, validateMotionSpec } from '../src/motion/client';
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
