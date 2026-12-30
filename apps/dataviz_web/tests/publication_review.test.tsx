import React from 'react';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createAuthoringDocument } from '../src/authoring/seed';
import { getHeadVersion } from '../src/authoring/versioning';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import { PublicationReviewPanel } from '../src/publication/PublicationReviewPanel';
import { decodeReview } from '../src/publication/api';
import type { ReviewFetch } from '../src/publication/api';
import { decodeCandidate } from '../src/publication/candidate';

const seed = getHeadVersion(createAuthoringDocument());
const hash = 'a'.repeat(64);
const otherHash = 'b'.repeat(64);
const candidate = { diff_sha256: hash, expected_published_version: 1, id: 'candidate', kind: 'publish', project_id: 'project', requested_at: '2026-11-10T00:00:00Z', requested_by: 'synthetic', target_checksum: hash, target_version: 2 };
const source = { dataset_name: 'Orders', datasource: 'sales', logical_content_sha256: hash, manifest_sha256: hash, schema_sha256: hash, total_rows: 10 };
const data = { dataset_binding_sha256: hash, evidence_version: 1, immutable: true, sources: [source], status: 'managed' };
const ir = { interaction: seed.interaction_ir, presentation: seed.presentation_ir, semantic: seed.model };
function evidence() {
  return {
    candidate: { ...candidate }, diff_sha256: hash, published_version: 1,
    diff: { base: { data: structuredClone(data), ir: structuredClone(ir), version: 1 },
      data_changes: { comparison: 'verified', sources: [{ change: 'modified', changed_fields: ['total_rows', 'schema_sha256', 'logical_content_sha256', 'manifest_sha256'], datasource: 'sales' }] },
      review_version: 2, target: { data: { ...structuredClone(data), sources: [{ ...source, logical_content_sha256: otherHash, manifest_sha256: otherHash, schema_sha256: otherHash, total_rows: 25 }] }, ir: structuredClone(ir), version: 2 } },
  };
}
function response(body: unknown, status = 200) { return new Response(JSON.stringify(body), { status }); }
function deferred() {
  let finish!: (value: Response) => void;
  const promise = new Promise<Response>((resolve) => { finish = resolve; });
  return { promise, resolve: finish };
}
function mount(fetchReview: ReviewFetch, initialCandidateId = 'candidate') {
  return render(<PublicationReviewPanel fetchReview={fetchReview} projectId="project" initialCandidateId={initialCandidateId} locale="en" onClose={vi.fn()} />);
}
beforeEach(() => { localStorage.setItem('dataviz-demo-lang', 'en'); });
afterEach(() => { cleanup(); localStorage.removeItem('dataviz-demo-lang'); });

describe('canonical read-only publication review', () => {
  it('loads only on explicit ID submission and presents before/after evidence without mutation actions', async () => {
    const fetch = vi.fn(async () => response(evidence()));
    mount(fetch, '');
    expect(fetch).not.toHaveBeenCalled();
    fireEvent.change(screen.getByLabelText('Candidate ID'), { target: { value: 'candidate' } });
    fireEvent.submit(screen.getByRole('button', { name: 'Review' }).closest('form')!);
    await screen.findByText('Verified data comparison');
    expect(fetch).toHaveBeenCalledOnce();
    expect(fetch.mock.calls[0]).toMatchObject(['/api/publication-candidates/candidate', { cache: 'no-store', method: 'GET' }]);
    const row = screen.getByRole('rowheader', { name: 'sales' }).closest('tr')!;
    expect(within(row).getByText('Rows: 10')).toBeTruthy();
    expect(within(row).getByText('Rows: 25')).toBeTruthy();
    expect(within(row).getAllByText('Schema').length).toBeGreaterThan(0);
    expect(within(row).getAllByText('Content').length).toBeGreaterThan(0);
    expect(screen.queryByRole('button', { name: /approve|publish|activate/i })).toBeNull();
  });

  it.each([403, 409, 500])('handles HTTP %s with a bounded explicit GET retry', async (status) => {
    const fetch = vi.fn().mockResolvedValueOnce(response({}, status)).mockResolvedValueOnce(response(evidence()));
    mount(fetch);
    const alert = await screen.findByRole('alert');
    expect(alert.textContent).toContain(status === 403 ? 'access denied' : status === 409 ? 'stale' : 'Could not load');
    expect(screen.queryByRole('table')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await screen.findByText('Verified data comparison');
    expect(fetch).toHaveBeenCalledTimes(2);
    expect(fetch.mock.calls.every(([, init]) => init.method === 'GET')).toBe(true);
  });

  it('rejects malformed and cross-project bodies before displaying any evidence, then recovers', async () => {
    const foreign = evidence(); foreign.candidate.project_id = 'foreign'; foreign.diff.target.data.sources[0].dataset_name = 'FOREIGN DATA';
    const fetch = vi.fn().mockResolvedValueOnce(response(foreign)).mockResolvedValueOnce(response({})).mockResolvedValueOnce(response(evidence()));
    mount(fetch);
    await screen.findByText(/invalid review evidence/);
    expect(screen.queryByText('FOREIGN DATA')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
    await screen.findByText(/invalid review evidence/);
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await screen.findByText('Verified data comparison');
  });

  it('keeps legacy and absent evidence explicitly unverified, never unchanged', async () => {
    const body = evidence();
    const unverified = { dataset_binding_sha256: null, evidence_version: 1, immutable: false, sources: [], status: 'legacy_unbound' };
    const payload = { ...body, diff: { ...body.diff, base: { ...body.diff.base, data: unverified }, target: { ...body.diff.target, data: { ...unverified, status: 'absent' } }, data_changes: { comparison: 'unverifiable', sources: [] } } };
    mount(async () => response(payload));
    await screen.findByText('Unverified legacy data (mutable)');
    expect(screen.getByText('No verified data binding')).toBeTruthy();
    expect(screen.getByRole('alert').textContent).toContain('Do not assume the data is unchanged');
    expect(screen.queryByText('Unchanged')).toBeNull();
  });

  it('flags a successful but stale published pointer', async () => {
    mount(async () => response({ ...evidence(), published_version: 3 }));
    expect((await screen.findByRole('alert')).textContent).toContain('Create a new publication request');
  });

  it('recovers from network and invalid JSON errors without exposing server content', async () => {
    const fetch = vi.fn().mockRejectedValueOnce(new Error('private transport diagnostic')).mockResolvedValueOnce(new Response('not json')).mockResolvedValueOnce(response(evidence()));
    mount(fetch);
    await screen.findByText(/Could not load the review/);
    expect(screen.queryByText('private transport diagnostic')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await screen.findByText(/invalid review evidence/);
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await screen.findByText('Verified data comparison');
  });

  it('shows added and removed sources with the correct missing side in Spanish', async () => {
    const body = evidence();
    body.diff.target.data.sources[0].datasource = 'new-source';
    body.diff.data_changes.sources = [{ change: 'removed', changed_fields: [], datasource: 'sales' }, { change: 'added', changed_fields: [], datasource: 'new-source' }];
    render(<PublicationReviewPanel fetchReview={async () => response(body)} projectId="project" initialCandidateId="candidate" locale="es" onClose={vi.fn()} />);
    const removed = (await screen.findByRole('rowheader', { name: 'sales' })).closest('tr')!;
    const added = screen.getByRole('rowheader', { name: 'new-source' }).closest('tr')!;
    expect(within(removed).getByText('Eliminada')).toBeTruthy();
    expect(within(removed).getByText('Filas: 10')).toBeTruthy();
    expect(within(added).getByText('Agregada')).toBeTruthy();
    expect(within(added).getByText('Filas: 25')).toBeTruthy();
    expect(within(removed).getByText('No presente')).toBeTruthy();
    expect(within(added).getByText('No presente')).toBeTruthy();
  });

  it('bounds a stalled review and aborts its request after 30 seconds', async () => {
    vi.useFakeTimers();
    try {
      const pending = deferred();
      let signal: AbortSignal | null | undefined;
      mount((_path, init) => { signal = init?.signal; return pending.promise; });
      expect(screen.getByText('Loading publication review…')).toBeTruthy();
      await act(async () => { vi.advanceTimersByTime(30_000); });
      expect(screen.getByText(/Could not load the review/)).toBeTruthy();
      expect(signal?.aborted).toBe(true);
      await act(async () => pending.resolve(response(evidence())));
      expect(screen.queryByText('Verified data comparison')).toBeNull();
    } finally { vi.useRealTimers(); }
  });

  it('shows loading, aborts on close, supports Escape, and restores opener focus', async () => {
    const pending = deferred();
    let signal: AbortSignal | undefined;
    const fetch: ReviewFetch = vi.fn((_path, init) => { signal = init?.signal ?? undefined; return pending.promise; });
    function Host() {
      const [open, setOpen] = React.useState(false);
      return <><button type="button" onClick={() => setOpen(true)}>Open</button>{open && <PublicationReviewPanel fetchReview={fetch} projectId="project" initialCandidateId="candidate" locale="en" onClose={() => setOpen(false)} />}</>;
    }
    render(<Host />);
    const opener = screen.getByRole('button', { name: 'Open' }); opener.focus(); fireEvent.click(opener);
    await screen.findByText('Loading publication review…');
    expect(document.activeElement).toBe(screen.getByRole('heading', { name: 'Publication review' }));
    fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
    expect(signal?.aborted).toBe(true);
    expect(document.activeElement).toBe(opener);
    await act(async () => { pending.resolve(response(evidence())); });
    expect(screen.queryByText('Verified data comparison')).toBeNull();
  });

  it('uses semantic names and canonical snapshots for meaningful IR inspection', async () => {
    const body = evidence();
    body.diff.target.ir.semantic.metrics.push({ expression: { kind: 'literal', value: 7 }, name: 'Reviewed revenue' });
    body.diff.target.ir.presentation.pages[0].display_name = 'Reviewed page';
    mount(async () => response(body));
    await screen.findByText('Reviewed revenue');
    expect(screen.getByText('Reviewed page')).toBeTruthy();
    expect(screen.getAllByText('Inspect before / after').length).toBeGreaterThan(2);
  });

  it('decodes initial publication and rejects inconsistent evidence, unsafe counts, and candidate identities', () => {
    const body = evidence();
    const initial = { ...body, candidate: { ...candidate, expected_published_version: null }, published_version: null, diff: { ...body.diff, base: null, data_changes: { comparison: 'initial', sources: [{ change: 'added', changed_fields: [], datasource: 'sales' }] } } };
    expect(decodeReview(initial, 'project', 'candidate').diff.base).toBeNull();
    expect(() => decodeReview({ ...body, diff_sha256: otherHash }, 'project', 'candidate')).toThrow();
    expect(() => decodeCandidate({ ...candidate, target_version: 4 }, 'project', 2)).toThrow();
    expect(() => decodeCandidate({ ...candidate, id: '' }, 'project')).toThrow();
    body.diff.target.data.sources[0].total_rows = Number.MAX_SAFE_INTEGER + 1;
    expect(() => decodeReview(body, 'project', 'candidate')).toThrow();
    body.diff.target.data.sources[0].total_rows = 25;
    body.diff.data_changes.sources[0].change = 'unchanged';
    expect(() => decodeReview(body, 'project', 'candidate')).toThrow();
  });
});

function editorService(governed = false) {
  const review = deferred();
  let version = 2;
  let published = 1;
  let reload: Promise<Response> | undefined;
  let requestedCandidate: unknown = candidate;
  const calls: { path: string; init?: RequestInit }[] = [];
  const fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const path = new URL(String(input)).pathname;
    calls.push({ init, path });
    const project = path.split('/')[3];
    const metadata = { checksum: hash, created_at: '2026-11-10T00:00:00Z', created_by: 'synthetic', id: `v${version}`, message: null, parent_version_id: null, version_number: version };
    if (path.endsWith('/publication-requests')) { return response(requestedCandidate, 201); }
    if (governed && init?.method === 'POST' && path.includes('/publication-candidates/')) {
      const approval = { id: 'approval', candidate_id: 'candidate', tenant_id: 'tenant', organization_id: 'org', project_id: 'project', kind: 'publish', target_version: 2, target_checksum: hash, diff_sha256: hash, approved_by: 'reviewer', approved_at: '2026-11-11T00:01:00Z' };
      return response(path.endsWith('/approve') ? approval : { ...approval, id: 'record', approval_id: 'approval', previous_version: 1, published_by: 'reviewer', published_at: '2026-11-11T00:02:00Z' });
    }
    if (path.includes('/publication-candidates/')) { return review.promise.then((value) => value.clone()); }
    if (path.endsWith('/runtime')) { return response({}, 503); }
    if (/\/versions\/v\d+$/.test(path)) { return response({ project_id: project, schema_version: '1.0', version: { ...metadata, ...ir } }); }
    if (reload) { return reload; }
    return response({ anchor: { id: metadata.id, version_number: version }, has_more: false, next_cursor: null, project_id: project, published_version: published, published_version_id: `v${published}`, schema_version: '1.0', versions: [metadata] });
  }) as typeof fetch;
  return { calls, fetch, review, setVersion: (value: number) => { version = value; }, setCandidate: (value: unknown) => { requestedCandidate = value; }, setPublished: (value: number) => { published = value; }, setReload: (value: Promise<Response> | undefined) => { reload = value; } };
}
describe('remote editor review integration', () => {
  async function openGoverned() {
    const api = editorService(true);
    const onDocumentChange = vi.fn();
    const remote = { endpoint: 'https://synthetic.test', fetchImpl: api.fetch, projectId: 'project', sessionEpoch: 1,
      principal: { id: 'reviewer', tenantId: 'tenant', organizationId: 'org' } };
    const view = render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={remote} onDocumentChange={onDocumentChange} />);
    await screen.findByText('Guardado en el servicio');
    fireEvent.click(screen.getByRole('button', { name: 'Review candidate' }));
    fireEvent.change(await screen.findByLabelText('Candidate ID'), { target: { value: 'candidate' } });
    fireEvent.click(screen.getByRole('button', { name: 'Review' }));
    api.review.resolve(response({ ...evidence(), candidate: { ...candidate, tenant_id: 'tenant', organization_id: 'org' } }));
    await screen.findByText('Verified data comparison');
    fireEvent.click(screen.getByRole('checkbox', { name: 'I approve this reviewed candidate and its changes.' }));
    fireEvent.click(screen.getByRole('button', { name: 'Approve candidate' }));
    await screen.findByText('Approval saved by the server');
    return { api, view, remote, onDocumentChange };
  }
  function activate() {
    fireEvent.click(screen.getByRole('checkbox', { name: 'I confirm activation of this reviewed candidate with this approval ID.' }));
    fireEvent.click(screen.getByRole('button', { name: 'Activate publication' }));
  }

  it('approves and activates explicitly, then adopts the canonical published pointer and retains working history after close', async () => {
    const { api, onDocumentChange } = await openGoverned();
    expect(api.calls.filter(({ init }) => init?.method === 'POST')).toHaveLength(1);
    api.setPublished(2);
    activate();
    await screen.findByText('Activation saved by the server');
    await waitFor(() => expect(onDocumentChange).toHaveBeenCalledOnce());
    expect(getHeadVersion(onDocumentChange.mock.calls[0][0]).status).toBe('published');
    fireEvent.click(screen.getByRole('button', { name: 'Close review' }));
    fireEvent.click(screen.getByRole('button', { name: /Versions/ }));
    fireEvent.click(await screen.findByRole('button', { name: 'Actualizar historial' }));
    await screen.findByText('publicada', { selector: '.dv-version-status' });
    expect(api.calls.filter(({ init }) => init?.method === 'POST')).toHaveLength(2);
  });

  it('offers GET-only reload retry when activation is saved but the canonical pointer disagrees', async () => {
    const { api, onDocumentChange } = await openGoverned();
    activate();
    fireEvent.click(await screen.findByRole('button', { name: 'Reload canonical project' }));
    await screen.findByRole('button', { name: 'Reload canonical project' });
    expect(onDocumentChange).not.toHaveBeenCalled();
    api.setPublished(2);
    await waitFor(() => expect(screen.getByRole('button', { name: 'Reload canonical project' }).matches(':disabled')).toBe(false));
    fireEvent.click(screen.getByRole('button', { name: 'Reload canonical project' }));
    await waitFor(() => expect(onDocumentChange).toHaveBeenCalledOnce());
    expect(api.calls.filter(({ init }) => init?.method === 'POST')).toHaveLength(2);
  });

  it('aborts an activation reload when the authenticated epoch changes and ignores its late response', async () => {
    const { api, view, remote, onDocumentChange } = await openGoverned();
    const late = deferred();
    api.setReload(late.promise);
    activate();
    await waitFor(() => expect(api.calls.filter(({ path }) => path.endsWith('/authoring/versions'))).toHaveLength(2));
    const read = api.calls.at(-1)!;
    api.setReload(undefined);
    view.rerender(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={{ ...remote, sessionEpoch: 2 }} onDocumentChange={onDocumentChange} />);
    expect(read.init?.signal?.aborted).toBe(true);
    await act(async () => late.resolve(response({})));
    expect(onDocumentChange).not.toHaveBeenCalled();
    expect(screen.queryByText('Activation saved by the server')).toBeNull();
  });

  it('keeps the previous canonical history usable when the review closes during reload', async () => {
    const { api, onDocumentChange } = await openGoverned();
    const late = deferred();
    api.setReload(late.promise);
    activate();
    await waitFor(() => expect(api.calls.filter(({ path }) => path.endsWith('/authoring/versions'))).toHaveLength(2));
    const read = api.calls.at(-1)!;
    fireEvent.click(screen.getByRole('button', { name: 'Close review' }));
    expect(read.init?.signal?.aborted).toBe(true);
    await act(async () => late.resolve(response({})));
    expect(onDocumentChange).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: /Versions/ }));
    fireEvent.click(await screen.findByRole('button', { name: 'Ver versión 2' }));
    await screen.findByText('Vista previa de v2');
  });

  it('does not remember a malformed or mismatched publication request result', async () => {
    const api = editorService();
    api.setCandidate({ ...candidate, project_id: 'foreign' });
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={{ endpoint: 'https://synthetic.test', fetchImpl: api.fetch, projectId: 'project' }} />);
    await screen.findByText('Guardado en el servicio');
    fireEvent.click(screen.getByRole('button', { name: 'Solicitar publicación v2' }));
    await screen.findByTestId('remote-error-banner');
    expect(screen.queryByRole('button', { name: 'Review request' })).toBeNull();
    expect(api.calls.some(({ path }) => path.includes('/publication-candidates/'))).toBe(false);
  });

  it('closes and aborts the review if the canonical editor version changes', async () => {
    const api = editorService();
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={{ endpoint: 'https://synthetic.test', fetchImpl: api.fetch, projectId: 'project' }} />);
    await screen.findByText('Guardado en el servicio');
    fireEvent.click(screen.getByRole('button', { name: 'Review candidate' }));
    fireEvent.change(await screen.findByLabelText('Candidate ID'), { target: { value: 'candidate' } });
    fireEvent.click(screen.getByRole('button', { name: 'Review' }));
    await waitFor(() => expect(api.calls.some(({ path }) => path.includes('/publication-candidates/'))).toBe(true));
    const read = api.calls.find(({ path }) => path.includes('/publication-candidates/'))!;
    api.setVersion(3);
    fireEvent.click(screen.getByRole('button', { name: /Versions/ }));
    fireEvent.click(await screen.findByRole('button', { name: 'Actualizar historial' }));
    await screen.findByText(/Versión de trabajo v3/);
    await waitFor(() => expect(read.init?.signal?.aborted).toBe(true));
    await act(async () => api.review.resolve(response(evidence())));
    expect(screen.queryByText('Verified data comparison')).toBeNull();
    expect(screen.queryByLabelText('Candidate ID')).toBeNull();
  });

  it('remembers a validated explicit request without auto-fetching or altering publication request counts', async () => {
    const api = editorService();
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={{ endpoint: 'https://synthetic.test', fetchImpl: api.fetch, projectId: 'project', authToken: 'synthetic-token' }} />);
    await screen.findByText('Guardado en el servicio');
    expect(api.calls.some(({ path }) => path.includes('/publication-candidates/'))).toBe(false);
    fireEvent.click(screen.getByRole('button', { name: 'Solicitar publicación v2' }));
    await screen.findByRole('button', { name: 'Review request' });
    expect(api.calls.filter(({ init }) => init?.method === 'POST')).toHaveLength(1);
    expect(api.calls.some(({ path }) => path.includes('/publication-candidates/'))).toBe(false);
    fireEvent.click(screen.getByRole('button', { name: 'Review request' }));
    await waitFor(() => expect(api.calls.some(({ path }) => path.includes('/publication-candidates/'))).toBe(true));
    const read = api.calls.find(({ path }) => path.includes('/publication-candidates/'))!;
    expect(read.init?.method).toBe('GET');
    expect(new Headers(read.init?.headers).get('Authorization')).toBe('Bearer synthetic-token');
    fireEvent.click(screen.getByRole('button', { name: 'Close review' }));
    expect(read.init?.signal?.aborted).toBe(true);
    await act(async () => api.review.resolve(response(evidence())));
    expect(screen.queryByText('Verified data comparison')).toBeNull();
    expect(api.calls.filter(({ init }) => init?.method === 'POST')).toHaveLength(1);
  });

  it.each(['project', 'token', 'endpoint', 'fetch'] as const)('fences pending evidence on %s context changes', async (change) => {
    const api = editorService();
    const config = { endpoint: 'https://synthetic.test', fetchImpl: api.fetch, projectId: 'project', authToken: 'first' };
    const mounted = render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={config} />);
    await screen.findByText('Guardado en el servicio');
    fireEvent.click(screen.getByRole('button', { name: 'Review candidate' }));
    fireEvent.change(await screen.findByLabelText('Candidate ID'), { target: { value: 'candidate' } });
    fireEvent.click(screen.getByRole('button', { name: 'Review' }));
    await waitFor(() => expect(api.calls.some(({ path }) => path.includes('/publication-candidates/'))).toBe(true));
    const read = api.calls.find(({ path }) => path.includes('/publication-candidates/'))!;
    const next = { ...config, ...(change === 'project' ? { projectId: 'another' } : change === 'token' ? { authToken: 'second' } : change === 'endpoint' ? { endpoint: 'https://another.test' } : { fetchImpl: editorService().fetch }) };
    mounted.rerender(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={next} />);
    expect(read.init?.signal?.aborted).toBe(true);
    await act(async () => api.review.resolve(response(evidence())));
    expect(screen.queryByText('Verified data comparison')).toBeNull();
    expect(screen.queryByLabelText('Candidate ID')).toBeNull();
  });
});
