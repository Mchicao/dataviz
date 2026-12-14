import React from 'react';
import { afterEach, expect, test } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { DashboardProposalPanel } from '../src/analysis/DashboardProposal';
import type { DashboardProposal } from '../src/analysis/client';
import type { RuntimeFetch, RuntimeResponse } from '../src/runtime/http';

afterEach(cleanup);
const item: DashboardProposal = { snapshot_id: 'snapshot-1', preview: { project_id: 'project-1', base_version: 1, base_checksum: 'b'.repeat(64), candidate_checksum: 'c'.repeat(64), semantic_diff: {}, presentation_operations: [{ kind: 'add', target: 'page', name: 'Sales', page_id: null, payload: {} }], interaction_operations: [], cost_report: { level: 'high' } }, proposal: { proposal_id: 'proposal-1', project_id: 'project-1', proposal_sha256: 'a'.repeat(64), base_checksum: 'b'.repeat(64), message: 'Ventas', status: 'pending', persisted: true, cost_report: { level: 'high' } } };

test('requires a reviewed high cost confirmation and sends immutable proposal identity', async () => {
  let body = '';
  const fetchImpl: RuntimeFetch = async (_url, init) => {body = init.body ?? ''; return { ok: true, status: 200, statusText: '', json: async () => ({ id: 'version-2' }) };};
  render(<DashboardProposalPanel connection={{ projectId: 'project-1', authToken: 'test', fetchImpl }} item={item} />);
  expect(screen.getByRole('button', { name: 'Aprobar dashboard' }).hasAttribute('disabled')).toBe(true);
  fireEvent.click(screen.getByRole('checkbox')); fireEvent.click(screen.getByRole('button', { name: 'Aprobar dashboard' }));
  await waitFor(() => expect(screen.getByRole('status').textContent).toContain('aprobado'));
  expect(JSON.parse(body)).toEqual({ proposal_sha256: 'a'.repeat(64), base_checksum: 'b'.repeat(64), confirm_destructive: false, confirm_high_cost: true });
});

test('does not apply a proposal when the server denies approval', async () => {
  const fetchImpl: RuntimeFetch = async () => ({ ok: false, status: 403, statusText: '', json: async () => ({}) });
  render(<DashboardProposalPanel connection={{ projectId: 'project-1', authToken: 'test', fetchImpl }} item={item} />);
  fireEvent.click(screen.getByRole('checkbox')); fireEvent.click(screen.getByRole('button', { name: 'Aprobar dashboard' }));
  await screen.findByRole('alert'); expect(screen.queryByRole('status')).toBeNull();
  expect(screen.getByRole('button', { name: 'Rechazar propuesta' }).hasAttribute('disabled')).toBe(false);
});

test('invalidates consent when the same pending proposal has a different reviewed cost', () => {
  let requests = 0;
  const fetchImpl: RuntimeFetch = async () => {requests++; throw new Error('Approval must wait for new consent');};
  const connection = { projectId: 'project-1', authToken: 'test', fetchImpl };
  const view = render(<DashboardProposalPanel connection={connection} item={item} />);
  fireEvent.click(screen.getByRole('checkbox'));
  const cost_report = { level: 'high' as const, totals: { cells: 2000 } };
  view.rerender(<DashboardProposalPanel connection={connection} item={{ ...item, preview: { ...item.preview, cost_report }, proposal: { ...item.proposal, cost_report } }} />);
  expect((screen.getByRole('checkbox') as HTMLInputElement).checked).toBe(false);
  expect(screen.getByRole('button', { name: 'Aprobar dashboard' }).hasAttribute('disabled')).toBe(true);
  fireEvent.click(screen.getByRole('button', { name: 'Aprobar dashboard' }));
  expect(requests).toBe(0);
});

test('does not apply a late approval result to a replacement proposal', async () => {
  let resolveOld!: (response: RuntimeResponse) => void;
  const oldResponse = new Promise<RuntimeResponse>((resolve) => {resolveOld = resolve;});
  let oldSignal: AbortSignal | undefined;
  const fetchImpl: RuntimeFetch = async (_url, init) => {oldSignal = init.signal; return oldResponse;};
  const connection = { projectId: 'project-1', authToken: 'test', fetchImpl };
  const view = render(<DashboardProposalPanel connection={connection} item={item} />);
  fireEvent.click(screen.getByRole('checkbox'));
  fireEvent.click(screen.getByRole('button', { name: 'Aprobar dashboard' }));
  await waitFor(() => expect(oldSignal).toBeDefined());
  view.rerender(<DashboardProposalPanel connection={connection} item={{ ...item, proposal: { ...item.proposal, proposal_id: 'proposal-2', proposal_sha256: 'd'.repeat(64), message: 'Replacement' } }} />);
  expect(oldSignal?.aborted).toBe(true);
  await act(async () => {resolveOld({ ok: true, status: 200, statusText: '', json: async () => ({ id: 'version-2' }) }); await oldResponse;});
  expect(screen.queryByRole('status')).toBeNull();
  expect(screen.getByText('Replacement')).toBeDefined();
  expect((screen.getByRole('checkbox') as HTMLInputElement).checked).toBe(false);
  expect(screen.getByRole('button', { name: 'Rechazar propuesta' }).hasAttribute('disabled')).toBe(false);
});
