import React from 'react';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { name } from '@gdp-ts/core';
import { createAuthoringDocument } from '../src/authoring/seed';
import { getHeadVersion } from '../src/authoring/versioning';
import { PublicationActionsPanel } from '../src/publication/PublicationActionsPanel';
import type { PublicationActionsPanelProps } from '../src/publication/PublicationActionsPanel';
import type { ReviewFetch } from '../src/publication/api';
import { authorizePublication, requestRemotePublication } from '../src/proofs/authorization';

const hash = 'a'.repeat(64);
const principal = { id: 'reviewer', tenantId: 'tenant', organizationId: 'org' };
const permissions = { canRequest: false, canApprove: true, canActivate: true, canRollback: false };
const candidate = {
  id: 'candidate', tenant_id: 'tenant', organization_id: 'org', project_id: 'project',
  kind: 'publish', target_version: 2, expected_published_version: 1,
  target_checksum: hash, diff_sha256: hash, requested_by: 'requester', requested_at: '2026-11-11T00:00:00Z',
};
function evidence() {
  const seed = getHeadVersion(createAuthoringDocument());
  const ir = { interaction: seed.interaction_ir, presentation: seed.presentation_ir, semantic: seed.model };
  const data = { evidence_version: 1, status: 'managed', immutable: true, dataset_binding_sha256: hash, sources: [] };
  return { candidate: { ...candidate }, published_version: 1, diff_sha256: hash,
    diff: { review_version: 2, base: { version: 1, ir, data }, target: { version: 2, ir, data }, data_changes: { comparison: 'verified', sources: [] } } };
}
function approval() {
  return { id: 'approval', candidate_id: 'candidate', tenant_id: 'tenant', organization_id: 'org', project_id: 'project',
    kind: 'publish', target_version: 2, target_checksum: hash, diff_sha256: hash, approved_by: 'reviewer', approved_at: '2026-11-11T00:01:00Z' };
}
function publication(publishedBy = 'reviewer') {
  return { ...approval(), id: 'record', approval_id: 'approval', previous_version: 1, published_by: publishedBy, published_at: '2026-11-11T00:02:00Z' };
}
function response(body: unknown, status = 200) { return new Response(JSON.stringify(body), { status }); }
function deferred() {
  let finish!: (value: Response) => void;
  const promise = new Promise<Response>((resolve) => { finish = resolve; });
  return { promise, resolve: finish };
}
function service() {
  return vi.fn<ReviewFetch>(async (path, init) => {
    if (init?.method === 'POST') { return response(path.endsWith('/approve') ? approval() : publication(), path.endsWith('/approve') ? 201 : 200); }
    return response(evidence());
  });
}
function mount(fetchReview = service(), overrides: Partial<PublicationActionsPanelProps> = {}) {
  const props: PublicationActionsPanelProps = { projectId: 'project', initialCandidateId: 'candidate', contextKey: 'model-v2-token-epoch1', fetchReview, principal, permissions, onActivated: vi.fn(), onClose: vi.fn(), ...overrides };
  return { ...render(<PublicationActionsPanel {...props} />), props, fetchReview };
}
async function loaded() { await screen.findByText('Verified data comparison'); }
function confirmApproval() {
  fireEvent.click(screen.getByRole('checkbox', { name: 'I approve this reviewed candidate and its changes.' }));
  fireEvent.click(screen.getByRole('button', { name: 'Approve candidate' }));
}
function confirmActivation() {
  fireEvent.click(screen.getByRole('checkbox', { name: 'I confirm activation of this reviewed candidate with this approval ID.' }));
  fireEvent.click(screen.getByRole('button', { name: /^(Activate publication|Activate rollback|Retry same activation)$/ }));
}
function enterApproval(id = 'approval') { fireEvent.change(screen.getByLabelText('Approval ID'), { target: { value: id } }); }
afterEach(() => { cleanup(); vi.useRealTimers(); });

describe('governed publication actions', () => {
  it('GETs canonical review without POST on render; requires separate deliberate confirmations and reloads only after a durable result', async () => {
    const api = service(); const onActivated = vi.fn();
    mount(api, { onActivated }); await loaded();
    expect(api).toHaveBeenCalledOnce();
    expect(screen.getByRole('button', { name: 'Approve candidate' }).matches(':disabled')).toBe(true);
    expect(screen.getByRole('button', { name: 'Activate publication' }).matches(':disabled')).toBe(true);
    confirmApproval(); await screen.findByText('Approval saved by the server');
    expect(api.mock.calls.map(([path, init]) => [path, init?.method])).toEqual([
      ['/api/publication-candidates/candidate', 'GET'], ['/api/publication-candidates/candidate', 'GET'], ['/api/publication-candidates/candidate/approve', 'POST'],
    ]);
    expect(api.mock.calls[2][1]).toMatchObject({ cache: 'no-store', redirect: 'error' });
    expect(api.mock.calls[2][1]?.body).toBeUndefined();
    expect(onActivated).not.toHaveBeenCalled();
    expect(screen.getByRole('checkbox', { name: /I confirm activation/ }).getAttribute('checked')).toBeNull();
    confirmActivation(); await screen.findByText('Activation saved by the server');
    expect(api.mock.calls[4]).toMatchObject(['/api/publication-candidates/candidate/activate', { method: 'POST', body: '{"approval_id":"approval"}', redirect: 'error', headers: { 'Content-Type': 'application/json' } }]);
    expect(onActivated).toHaveBeenCalledWith(publication(), expect.any(AbortSignal));
    expect(screen.getByText('record')).toBeTruthy();
    expect(api.mock.calls.some(([, init]) => String(init?.body).includes('sources'))).toBe(false);
  });

  it('keeps request permission separate, and retains the read-only entry without action grants or verified identity', async () => {
    const api = service(); const view = mount(api, { permissions: { canRequest: true, canApprove: false, canActivate: false, canRollback: false } });
    await loaded();
    expect(screen.getByText(/Read-only server evidence/)).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Approve candidate' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Activate publication' })).toBeNull();
    view.rerender(<PublicationActionsPanel {...view.props} principal={undefined} permissions={permissions} />);
    await loaded();
    expect(screen.queryByRole('checkbox')).toBeNull();
    expect(api.mock.calls.every(([, init]) => init?.method === 'GET')).toBe(true);
  });

  it('supports a two-person request, approve and activate handoff; the requester cannot approve', async () => {
    const api = service(); const onActivated = vi.fn();
    api.mockImplementation(async (path, init) => {
      if (path === '/api/projects/project/publication-requests') { return response(candidate, 201); }
      if (init?.method === 'POST') { return response(path.endsWith('/approve') ? approval() : publication()); }
      return response(evidence());
    });
    const request = await name(2, (target) => {
      const authorized = authorizePublication(target, { mode: 'remote', remoteReady: true, canRequestPublish: true, hasPublicationHook: true, hasPendingProposal: false, importBusy: false, datasetMissing: false });
      if (!authorized.proof) { throw new Error('Expected request authorization'); }
      return requestRemotePublication({ projectId: 'project', fetchImpl: api }, target, authorized.proof);
    });
    expect(request).toMatchObject({ ok: true, status: 201, body: candidate });
    expect(api.mock.calls[0]).toEqual(['/api/projects/project/publication-requests', { method: 'POST', body: '{"target_version":2}' }]);
    const view = mount(api, { principal: { ...principal, id: 'requester' }, onActivated }); await loaded();
    expect(screen.getByText(/A different authorized person must approve/)).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Approve candidate' }).matches(':disabled')).toBe(true);
    confirmApproval();
    expect(api.mock.calls.filter(([path]) => path.endsWith('/approve'))).toHaveLength(0);
    view.rerender(<PublicationActionsPanel {...view.props} principal={principal} contextKey="reviewer-session" />);
    await loaded(); confirmApproval(); await screen.findByText('Approval saved by the server');
    view.rerender(<PublicationActionsPanel {...view.props} principal={{ ...principal, id: 'requester' }} contextKey="requester-session-2" />);
    await loaded();
    expect(screen.queryByText('Approval saved by the server')).toBeNull();
    api.mockImplementation(async (path, init) => init?.method === 'POST' ? response(publication('requester')) : response(evidence()));
    enterApproval(); confirmActivation();
    await screen.findByText('Activation saved by the server');
    expect(onActivated).toHaveBeenCalledWith(publication('requester'), expect.any(AbortSignal));
  });

  it.each(['pointer', 'hash', 'requester', 'version'] as const)('does not POST when the reviewed %s changes before activation', async (change) => {
    const api = service(); mount(api); await loaded(); enterApproval();
    const fresh = evidence();
    if (change === 'pointer') { fresh.published_version = 3; }
    if (change === 'hash') { fresh.candidate.diff_sha256 = 'b'.repeat(64); fresh.diff_sha256 = 'b'.repeat(64); }
    if (change === 'requester') { fresh.candidate.requested_by = 'another-person'; }
    if (change === 'version') { fresh.candidate.target_version = 3; fresh.diff.target.version = 3; }
    api.mockResolvedValue(response(fresh)); confirmActivation();
    await screen.findByText(/reviewed candidate changed or is stale/);
    expect(api.mock.calls.every(([, init]) => init?.method === 'GET')).toBe(true);
    expect(screen.getByRole('button', { name: 'Activate publication' }).matches(':disabled')).toBe(true);
  });

  it('never offers activation for a stale initial published pointer', async () => {
    const api = service(); api.mockResolvedValue(response({ ...evidence(), published_version: 3 }));
    mount(api); await loaded(); enterApproval(); confirmActivation();
    expect(screen.getByRole('button', { name: 'Activate publication' }).matches(':disabled')).toBe(true);
    expect(api).toHaveBeenCalledOnce();
  });

  it.each(['foreign-project', 'foreign-tenant', 'missing-scope', 'malformed'] as const)('rejects %s review before exposing evidence or actions', async (variant) => {
    const body = evidence();
    let payload: unknown = body;
    if (variant === 'foreign-project') { body.candidate.project_id = 'foreign'; }
    if (variant === 'foreign-tenant') { body.candidate.tenant_id = 'foreign'; }
    if (variant === 'missing-scope') { payload = { ...body, candidate: { ...body.candidate, tenant_id: undefined } }; }
    if (variant === 'malformed') { payload = {}; }
    mount(vi.fn(async () => response(payload)));
    await screen.findByText(/invalid or mismatched result/);
    expect(screen.queryByText('Verified data comparison')).toBeNull();
    expect(screen.queryByRole('checkbox')).toBeNull();
  });

  it.each([403, 409])('honors revoked/conflicting HTTP %s despite permissive client props and clears confirmation', async (status) => {
    const api = service(); const onActivated = vi.fn(); mount(api, { onActivated }); await loaded(); enterApproval();
    api.mockImplementation(async (_path, init) => init?.method === 'POST' ? response({ message: 'private diagnostic' }, status) : response(evidence()));
    confirmActivation();
    await screen.findByText(status === 403 ? /permission revoked/ : /reviewed candidate changed or is stale/);
    expect(onActivated).not.toHaveBeenCalled();
    expect(screen.queryByText('private diagnostic')).toBeNull();
    expect(screen.getByRole('button', { name: 'Activate publication' }).matches(':disabled')).toBe(true);
    expect((screen.getByRole('checkbox', { name: /I confirm activation/ }) as HTMLInputElement).checked).toBe(false);
  });

  it.each(['project_id', 'candidate_id', 'approval_id', 'target_checksum', 'diff_sha256', 'published_by', 'previous_version', 'kind', 'tenant_id', 'approved_by'] as const)('rejects a mismatched activation %s and does not reload the host', async (field) => {
    const api = service(); const onActivated = vi.fn(); mount(api, { onActivated }); await loaded(); enterApproval();
    const invalid = { ...publication(), [field]: field === 'previous_version' ? 99 : field === 'approved_by' ? 'requester' : 'foreign' };
    api.mockImplementation(async (_path, init) => init?.method === 'POST' ? response(invalid) : response(evidence()));
    confirmActivation(); await screen.findByText(/invalid or mismatched result/);
    expect(onActivated).not.toHaveBeenCalled(); expect(screen.queryByText('Activation saved by the server')).toBeNull();
  });

  it('does not POST approval when permission is revoked during the preflight GET', async () => {
    const api = service(); mount(api); await loaded();
    api.mockResolvedValue(response({}, 403)); confirmApproval();
    await screen.findByText(/permission revoked/);
    expect(api.mock.calls.every(([, init]) => init?.method === 'GET')).toBe(true);
  });

  it('requires a new confirmation when the supplied approval ID changes', async () => {
    mount(); await loaded(); enterApproval();
    fireEvent.click(screen.getByRole('checkbox', { name: /I confirm activation/ }));
    enterApproval('another-approval');
    expect((screen.getByRole('checkbox', { name: /I confirm activation/ }) as HTMLInputElement).checked).toBe(false);
    expect(screen.getByRole('button', { name: 'Activate publication' }).matches(':disabled')).toBe(true);
  });

  it('rejects activation when a known durable approval changes its recorded approver', async () => {
    const api = service(); const onActivated = vi.fn(); mount(api, { onActivated }); await loaded();
    confirmApproval(); await screen.findByText('Approval saved by the server');
    api.mockImplementation(async (_path, init) => init?.method === 'POST' ? response({ ...publication(), approved_by: 'different-reviewer' }) : response(evidence()));
    confirmActivation(); await screen.findByText(/invalid or mismatched result/);
    expect(onActivated).not.toHaveBeenCalled();
    expect(screen.queryByText('Activation saved by the server')).toBeNull();
  });

  it('cancels a preflight request and ignores a late response without POST', async () => {
    const api = service(); mount(api); await loaded(); enterApproval();
    const pending = deferred(); api.mockReturnValue(pending.promise); confirmActivation();
    const signal = api.mock.calls[1][1]?.signal;
    fireEvent.click(screen.getByRole('button', { name: 'Cancel request' }));
    expect(signal?.aborted).toBe(true);
    await act(async () => { pending.resolve(response(evidence())); });
    expect(api.mock.calls.every(([, init]) => init?.method === 'GET')).toBe(true);
    expect(screen.getByText(/Request cancelled/)).toBeTruthy();
  });

  it('blocks repeated activation clicks while a POST is pending', async () => {
    const api = service(); mount(api); await loaded(); enterApproval();
    const pending = deferred();
    api.mockImplementation(async (_path, init) => init?.method === 'POST' ? pending.promise : response(evidence()));
    confirmActivation(); await waitFor(() => expect(api.mock.calls.some(([, init]) => init?.method === 'POST')).toBe(true));
    fireEvent.click(screen.getByRole('button', { name: 'Activate publication' }));
    fireEvent.click(screen.getByRole('button', { name: 'Activate publication' }));
    expect(api.mock.calls.filter(([, init]) => init?.method === 'POST')).toHaveLength(1);
    await act(async () => { pending.resolve(response(publication())); });
    await screen.findByText('Activation saved by the server');
  });

  it.each(['context', 'project', 'candidate', 'fetch', 'principal', 'permissions'] as const)('invalidates confirmation and aborts pending work on %s replacement', async (change) => {
    const api = service(); const view = mount(api); await loaded(); enterApproval();
    const pending = deferred(); api.mockReturnValue(pending.promise); confirmActivation();
    const signal = api.mock.calls[1][1]?.signal;
    const next = { ...view.props };
    if (change === 'context') { next.contextKey = 'model-v3-token-epoch2'; }
    if (change === 'project') { next.projectId = 'next-project'; }
    if (change === 'candidate') { next.initialCandidateId = 'next-candidate'; }
    if (change === 'fetch') { next.fetchReview = service(); }
    if (change === 'principal') { next.principal = { ...principal, id: 'another-reviewer' }; }
    if (change === 'permissions') { next.permissions = { ...permissions, canActivate: false }; }
    view.rerender(<PublicationActionsPanel {...next} />);
    expect(signal?.aborted).toBe(true);
    await act(async () => { pending.resolve(response(evidence())); });
    expect(api.mock.calls.filter(([, init]) => init?.method === 'POST')).toHaveLength(0);
    expect(view.props.onActivated).not.toHaveBeenCalled();
  });

  it('aborts a submitted activation on close; late success cannot update the host', async () => {
    const api = service(); const onActivated = vi.fn(); const view = mount(api, { onActivated }); await loaded(); enterApproval();
    const pending = deferred();
    api.mockImplementation(async (_path, init) => init?.method === 'POST' ? pending.promise : response(evidence()));
    confirmActivation(); await waitFor(() => expect(api.mock.calls.some(([, init]) => init?.method === 'POST')).toBe(true));
    const signal = api.mock.calls[2][1]?.signal;
    fireEvent.keyDown(screen.getByRole('heading', { name: 'Approve and activate' }), { key: 'Escape' });
    expect(signal?.aborted).toBe(true); expect(view.props.onClose).toHaveBeenCalledOnce();
    view.unmount(); await act(async () => { pending.resolve(response(publication())); });
    expect(onActivated).not.toHaveBeenCalled();
  });

  it('retries an uncertain activation using the identical approval ID and no second preflight, after a new human confirmation', async () => {
    const api = service(); const onActivated = vi.fn(); mount(api, { onActivated }); await loaded(); enterApproval();
    let posts = 0;
    api.mockImplementation(async (_path, init) => {
      if (init?.method !== 'POST') { return response(evidence()); }
      posts += 1;
      if (posts === 1) { throw new Error('connection lost after durable activation'); }
      return response(publication());
    });
    confirmActivation(); await screen.findByText(/Activation may have completed/);
    expect(screen.getByRole('button', { name: 'Retry same activation' }).matches(':disabled')).toBe(true);
    expect((screen.getByLabelText('Approval ID') as HTMLInputElement).readOnly).toBe(true);
    confirmActivation(); await screen.findByText('Activation saved by the server');
    const requests = api.mock.calls.filter(([, init]) => init?.method === 'POST');
    expect(requests.map(([path, init]) => [path, init?.body])).toEqual([
      ['/api/publication-candidates/candidate/activate', '{"approval_id":"approval"}'],
      ['/api/publication-candidates/candidate/activate', '{"approval_id":"approval"}'],
    ]);
    expect(api).toHaveBeenCalledTimes(4); expect(onActivated).toHaveBeenCalledOnce();
  });

  it('bounds stalled work at 30 seconds, keeps an uncertain submitted activation retryable and ignores late success', async () => {
    const api = service(); const onActivated = vi.fn(); mount(api, { onActivated }); await loaded(); enterApproval();
    const pending = deferred(); api.mockImplementation(async (_path, init) => init?.method === 'POST' ? pending.promise : response(evidence()));
    vi.useFakeTimers();
    await act(async () => { confirmActivation(); await vi.advanceTimersByTimeAsync(0); });
    expect(api.mock.calls.some(([, init]) => init?.method === 'POST')).toBe(true);
    await act(async () => { await vi.advanceTimersByTimeAsync(30_000); });
    expect(screen.getByText(/service did not confirm the result/)).toBeTruthy();
    expect(screen.getByText(/Activation may have completed/)).toBeTruthy();
    await act(async () => { pending.resolve(response(publication())); });
    expect(onActivated).not.toHaveBeenCalled();
  });

  it('retains the durable result when canonical reload fails and retries reload without another POST', async () => {
    const api = service(); const onActivated = vi.fn().mockRejectedValueOnce(new Error('reload failed')).mockResolvedValueOnce(undefined);
    mount(api, { onActivated }); await loaded(); enterApproval(); confirmActivation();
    await screen.findByText(/Activation is saved, but/);
    expect(screen.getByText('Activation saved by the server')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Reload canonical project' }));
    await waitFor(() => expect(onActivated).toHaveBeenCalledTimes(2));
    expect(api.mock.calls.filter(([, init]) => init?.method === 'POST')).toHaveLength(1);
    await waitFor(() => expect(screen.queryByText(/Activation is saved, but/)).toBeNull());
  });

  it('uses rollback-specific activation permission and the same documented endpoint, with Spanish controls', async () => {
    const body = evidence(); body.candidate.kind = 'rollback';
    const api = service(); api.mockImplementation(async () => response(body));
    const view = mount(api, { locale: 'es', permissions: { ...permissions, canActivate: true, canRollback: false } });
    await screen.findByText('Comparación de datos verificada');
    expect(screen.queryByRole('button', { name: 'Activar reversión' })).toBeNull();
    view.rerender(<PublicationActionsPanel {...view.props} permissions={{ ...permissions, canActivate: false, canRollback: true }} />);
    await screen.findByText('Comparación de datos verificada');
    expect(screen.getByRole('button', { name: 'Activar reversión' }).matches(':disabled')).toBe(true);
    api.mockImplementation(async (_path, init) => response(init?.method === 'POST' ? { ...publication(), kind: 'rollback' } : body));
    fireEvent.change(screen.getByLabelText('ID de aprobación'), { target: { value: 'approval' } });
    fireEvent.click(screen.getByRole('checkbox', { name: /Confirmo la activación/ }));
    fireEvent.click(screen.getByRole('button', { name: 'Activar reversión' }));
    await screen.findByText('Activación guardada por el servicio');
    expect(api.mock.calls.at(-1)).toMatchObject(['/api/publication-candidates/candidate/activate', { method: 'POST', body: '{"approval_id":"approval"}' }]);
  });

  describe('open request list', () => {
    const open = { approval_id: null, approved: false, candidate_id: 'candidate', kind: 'publish', requested_at: '2026-11-11T00:00:00Z', requested_by: 'requester', target_version: 2 };
    const listing = (status: number, items: unknown[] = []) => {
      const base = service();
      return vi.fn<ReviewFetch>(async (path, init) => path.endsWith('/publication-requests')
        ? response(status === 200 ? { items } : { error: 'X' }, status) : base(path, init));
    };

    it('shows version, requester and date and opens a review with one click', async () => {
      mount(listing(200, [open]), { initialCandidateId: undefined });
      const row = (await screen.findByRole('rowheader', { name: 'v2' })).closest('tr')!;
      expect(row.textContent).toContain('requester');
      expect(row.querySelector('time')?.getAttribute('datetime')).toBe(open.requested_at);
      fireEvent.click(screen.getByRole('button', { name: 'Review v2' }));
      await loaded();
    });

    it('shows people who can only request the state of their requests, without actions', async () => {
      const asking = { canRequest: true, canApprove: false, canActivate: false, canRollback: false };
      const api = listing(200, [{ ...open, approval_id: 'approval-7', approved: true }]);
      mount(api, { initialCandidateId: undefined, permissions: asking, principal: { ...principal, id: 'requester' } });
      const row = (await screen.findByRole('rowheader', { name: 'v2' })).closest('tr')!;
      expect(row.textContent).toContain('You');
      expect(row.textContent).toContain('Approved');
      fireEvent.click(screen.getByRole('button', { name: 'Review v2' }));
      await loaded();
      expect(row.getAttribute('aria-current')).toBe('true');
      expect(screen.queryByRole('checkbox')).toBeNull();
      expect(api.mock.calls.every(([, init]) => init?.method === 'GET')).toBe(true);
    });

    it('does not ask for the list without permission to request', async () => {
      const api = listing(200, [open]);
      mount(api, { initialCandidateId: undefined, permissions: { canRequest: false, canApprove: false, canActivate: false, canRollback: false } });
      await screen.findByLabelText('Candidate ID');
      expect(api).not.toHaveBeenCalled();
    });

    it('fills in the approval of an approved request', async () => {
      mount(listing(200, [{ ...open, approval_id: 'approval-7', approved: true }]), { initialCandidateId: undefined });
      fireEvent.click(await screen.findByRole('button', { name: 'Review v2' }));
      await loaded();
      expect(screen.getByLabelText('Approval ID')).toHaveProperty('value', 'approval-7');
    });

    it.each([[404, null], [405, null], [403, 'You do not have permission to review requests in this project.']])('keeps manual entry when the list answers %i', async (status, message) => {
      const api = listing(status);
      mount(api, { initialCandidateId: undefined });
      await (message ? screen.findByText(message) : waitFor(() => expect(screen.queryByText('Open requests')).toBeNull()));
      expect(screen.getByText('Enter a request ID')).toBeTruthy();
    });

    it('says an unknown request was not found instead of blaming permissions', async () => {
      mount(vi.fn<ReviewFetch>(async () => response({ error: 'ACCESS_DENIED' }, 403)));
      expect((await screen.findByRole('alert')).textContent).toContain('was not found in this project');
    });
  });
});
