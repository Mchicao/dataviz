import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import { createAuthController } from '../auth/controller';
import type { ReviewFetch } from '../publication/api';
import ProjectPage from '../saas/ProjectPage';
import { WorkspaceApi } from '../workspaces/api';
import AgentProposals from './AgentProposals';
import { decideAgentProposal, readAgentProposal, readAgentProposals } from './proposalApi';
import { createAuthoringDocument } from './seed';
import { getHeadVersion } from './versioning';

vi.mock(import('./AuthoringEntry'), () => ({ default: () => <div data-testid="editor" /> }));
vi.mock(import('../connections/ImportPanel'), () => ({ default: ({ onImported, onClose }) => <>
  <button type="button" onClick={onImported}>Finish import</button><button type="button" onClick={onClose}>Close import</button>
</> }));

const seed = getHeadVersion(createAuthoringDocument());
const base = { semantic: seed.model, presentation: seed.presentation_ir, interaction: seed.interaction_ir };
const candidate = structuredClone(base);
candidate.semantic.metrics = candidate.semantic.metrics.filter((metric) => metric.name !== 'Profit');
candidate.presentation.pages[0].display_name = 'Quarterly results';
const item = {
  proposal_id: 'change 1', proposal_sha256: 'a'.repeat(64), status: 'pending', author: 'Analyst', origin: 'external_agent',
  message: 'Simplify report', base_version: 4, base_checksum: 'b'.repeat(64), current: true, destructive: true, high_cost: true,
  change_count: 2, changes: [{ kind: 'remove', target: 'metric', name: 'Profit', title: null },
    { kind: 'update', target: 'page', name: candidate.presentation.pages[0].page_id, title: null }],
  created_at: '2026-10-11T12:00:00Z', decided_at: null, draft_version_id: null,
};
const detail = { ...item, base, candidate };
const draft = { id: 'agent-change 1', project_id: 'p 1', version_number: 5, checksum: 'c'.repeat(64), is_active: true, created_at: item.created_at };
const endpoint = '/api/projects/p%201/agent/proposals';
const signal = new AbortController().signal;
const json = (value: unknown, status = 200) => new Response(JSON.stringify(value), { status });
const button = (name: string | RegExp) => screen.findByRole('button', { name });

beforeEach(() => {
  Object.defineProperties(HTMLDialogElement.prototype, {
    showModal: { configurable: true, value(this: HTMLDialogElement) { this.open = true; } },
    close: { configurable: true, value(this: HTMLDialogElement) { this.open = false; } },
  });
});
afterEach(() => {
  cleanup();
  Reflect.deleteProperty(HTMLDialogElement.prototype, 'showModal');
  Reflect.deleteProperty(HTMLDialogElement.prototype, 'close');
});

function project(permissions: string[]) {
  const fetch = vi.fn(async (path: RequestInfo | URL, init?: RequestInit) => {
    switch (String(path).slice(location.origin.length)) {
      case '/api/projects/p%201/access': { return json({ schema_version: '1.0', project_id: 'p 1', project_name: 'Project',
        principal: { id: 'reviewer', tenant_id: 't', organization_id: 'o' }, permissions }); }
      case endpoint: { return json({ items: [item] }); }
      case `${endpoint}/change%201`: { return json(detail); }
      case `${endpoint}/change%201/approve`: { return json(init?.method === 'POST' ? draft : {}); }
      default: { return json({}, 404); }
    }
  });
  const controller = { ...createAuthController({ kind: 'disabled', problems: [], reason: 'disabled' }), fetch };
  const api = new WorkspaceApi({ apiBaseUrl: location.origin, fetchImpl: fetch, getAccessToken: () => '' });
  render(<ProjectPage api={api} controller={controller} apiBase={location.origin} projectId="p 1" review={false} locale="en" epoch={1} />);
  return fetch;
}

test('never lists proposals without author permission', async () => {
  const fetch = project(['publish']);
  await screen.findByText(/cannot edit/);
  expect(fetch).toHaveBeenCalledOnce();
  expect(screen.queryByRole('button', { name: /Agent proposals/ })).toBeNull();
});

test('reviews the canonical before/after, requires both confirmations and reloads the editor after one bound approval', async () => {
  const fetch = project(['author']);
  const editor = await screen.findByTestId('editor');
  fireEvent.click(await button('Agent proposals (1 pending)'));
  await screen.findByText('Analyst');
  expect(screen.getByText('v4')).toBeTruthy();
  expect(screen.getByText('Pending')).toBeTruthy();
  expect(screen.queryByText('Approve and apply to draft')).toBeNull();
  fireEvent.click(await button('Preview changes'));
  const approve = await button('Approve and apply to draft');
  expect(screen.getByText('Profit')).toBeTruthy();
  expect(screen.getByText('Quarterly results')).toBeTruthy();
  expect(screen.getAllByText('Inspect before / after').length).toBeGreaterThan(1);
  expect(approve.matches(':disabled')).toBe(true);
  fireEvent.click(screen.getByLabelText(/removals/));
  expect(approve.matches(':disabled')).toBe(true);
  fireEvent.click(screen.getByLabelText(/budget/));
  fireEvent.click(approve);
  await waitFor(() => expect(screen.getByTestId('editor')).not.toBe(editor));
  expect(screen.queryByRole('dialog')).toBeNull();
  const posts = fetch.mock.calls.filter(([, init]) => init?.method === 'POST');
  expect(posts).toHaveLength(1);
  expect(posts[0]).toMatchObject([`${location.origin}${endpoint}/change%201/approve`, { cache: 'no-store', redirect: 'error' }]);
  expect(JSON.parse(String(posts[0][1]?.body))).toEqual({ proposal_sha256: item.proposal_sha256, base_checksum: item.base_checksum,
    confirm_destructive: true, confirm_high_cost: true });
});

test.each(['Close import', 'Import dashboard'])('%s reloads the editor only after a finished import', async (close) => {
  project(['author']);
  const editor = await screen.findByTestId('editor');
  fireEvent.click(await button('Import dashboard'));
  await button('Finish import');
  fireEvent.click(await button(close));
  expect(screen.queryByText('Finish import')).toBeNull();
  expect(screen.getByTestId('editor')).toBe(editor);
  fireEvent.click(await button('Import dashboard'));
  fireEvent.click(await button('Finish import'));
  fireEvent.click(await button(close));
  await waitFor(() => expect(screen.getByTestId('editor')).not.toBe(editor));
});

function mount(fetchReview: ReviewFetch, locale: 'en' | 'es' = 'en', principalId = 'reviewer') {
  const onApplied = vi.fn();
  render(<AgentProposals projectId="p 1" fetchReview={fetchReview} principalId={principalId} locale={locale} onApplied={onApplied} />);
  return onApplied;
}

test('explains a stale draft in Spanish and allows rejection without approval or confirmations', async () => {
  let rejected = false;
  const fetch = vi.fn<ReviewFetch>(async (url, init) => {
    if (url === endpoint) { return json({ items: rejected ? [{ ...item, status: 'rejected', decided_at: item.created_at }] : [item] }); }
    if (url === `${endpoint}/change%201`) { return json({ ...detail, current: false }); }
    rejected = true;
    expect(init?.method).toBe('POST');
    return json({ status: 'rejected', proposal_id: item.proposal_id });
  });
  const onApplied = mount(fetch, 'es');
  fireEvent.click(await button(/1 pendiente/));
  fireEvent.click(await button('Ver cambios'));
  await screen.findByText(/El borrador cambió/);
  expect((await button('Aprobar y aplicar al borrador')).matches(':disabled')).toBe(true);
  expect(screen.queryByRole('checkbox')).toBeNull();
  fireEvent.click(await button('Rechazar'));
  await screen.findByText('Rechazada');
  expect(fetch).toHaveBeenCalledWith(`${endpoint}/change%201/reject`, expect.objectContaining({
    body: JSON.stringify({ proposal_sha256: item.proposal_sha256, base_checksum: item.base_checksum }),
  }));
  expect(screen.queryByText('Ver cambios')).toBeNull();
  expect(onApplied).not.toHaveBeenCalled();
});

test('prevents self-approval, handles a concurrent decision and requires a fresh review', async () => {
  const fetch = vi.fn<ReviewFetch>(async (url) => url === endpoint ? json({ items: [item] })
    : url.endsWith('/reject') ? json({ error: 'PROPOSAL_REVIEW_CHANGED' }, 409) : json(detail));
  mount(fetch, 'en', item.author);
  fireEvent.click(await button(/1 pending/));
  fireEvent.click(await button('Preview changes'));
  await screen.findByText(/Another project author/);
  expect((await button('Approve and apply to draft')).matches(':disabled')).toBe(true);
  fireEvent.click(await button('Reject'));
  await screen.findByText(/draft or proposal changed/);
  expect(screen.queryByText('Reject')).toBeNull();
  fireEvent.click(await button('Reload list'));
  await button('Preview changes');
  expect(fetch.mock.calls.filter(([, init]) => init?.method === 'POST')).toHaveLength(1);
});

test('offers a GET retry, handles an empty list and explains access denial', async () => {
  let status = 500;
  mount(async () => json({ items: [] }, status));
  fireEvent.click(await button('Agent proposals'));
  const retry = await button('Retry');
  status = 200;
  fireEvent.click(retry);
  await screen.findByText('No proposals yet.');
  fireEvent.click(await button('Close review'));
  status = 403;
  fireEvent.click(await button('Agent proposals'));
  await expect(screen.findByText(/do not have permission/)).resolves.toBeTruthy();
});

test.each([404, 405])('hides the trigger on unsupported services (%s)', async (status) => {
  mount(async () => json({}, status));
  await waitFor(() => expect(screen.queryByRole('button')).toBeNull());
});

test('uses the full candidate beyond the first 50 summaries and binds confirmations to one preview', async () => {
  const listed = { ...item, change_count: 51, changes: Array.from({ length: 50 }, () => item.changes[1]) };
  const fetch = vi.fn<ReviewFetch>(async (url) => url === endpoint ? json({ items: [listed] }) : json({ ...listed, base, candidate }));
  mount(fetch);
  fireEvent.click(await button(/1 pending/));
  fireEvent.click(await button('Preview changes'));
  await screen.findByText('Profit');
  fireEvent.click(screen.getByLabelText(/removals/));
  fireEvent.click(screen.getByLabelText(/budget/));
  expect((await button('Approve and apply to draft')).matches(':enabled')).toBe(true);
  fireEvent.click(await button('Back to proposals'));
  fireEvent.click(await button('Preview changes'));
  await screen.findByText('Profit');
  expect(screen.getAllByRole('checkbox', { checked: false })).toHaveLength(2);
  expect(fetch.mock.calls.every(([, init]) => init?.method === 'GET')).toBe(true);
});

test('cancels an outstanding preview on close and never sends a decision', async () => {
  let previewSignal: AbortSignal | null | undefined;
  const fetch = vi.fn<ReviewFetch>(async (url, init) => {
    if (url === endpoint) { return json({ items: [item] }); }
    previewSignal = init?.signal;
    return new Promise<Response>((_resolve, reject) => {
      init?.signal?.addEventListener('abort', () => reject(new Error('closed')));
    });
  });
  mount(fetch);
  fireEvent.click(await button(/1 pending/));
  fireEvent.click(await button('Preview changes'));
  await screen.findByText('Loading changes…');
  fireEvent.click(await button('Close review'));
  expect(previewSignal?.aborted).toBe(true);
  expect(fetch.mock.calls.every(([, init]) => init?.method === 'GET')).toBe(true);
});

test('lists proposals applied through authoring, whose draft id is not derived from the proposal', async () => {
  const approved = { ...item, status: 'approved', current: false, decided_at: item.created_at, draft_version_id: `author-${'d'.repeat(32)}` };
  const rows = await readAgentProposals(async () => json({ items: [item, { ...approved, proposal_id: 'change 2' }] }), 'p 1', signal);
  expect(rows.map((row) => row.draft_version_id)).toEqual([null, approved.draft_version_id]);
  for (const invalid of [{ ...approved, draft_version_id: null }, { ...item, draft_version_id: approved.draft_version_id }]) {
    await expect(readAgentProposals(async () => json({ items: [invalid] }), 'p 1', signal)).rejects.toMatchObject({ reason: 'invalid' });
  }
});

test('rejects malformed rows, mismatched previews and responses for another decision', async () => {
  for (const items of [[item, item], [{ ...item, proposal_id: '..' }], [{ ...item, high_cost: 'true' }],
    [{ ...item, base_checksum: 'bad' }], [{ ...item, destructive: false }], [{ ...item, created_at: 'not a date' }]]) {
    await expect(readAgentProposals(async () => json({ items }), 'p 1', signal)).rejects.toMatchObject({ reason: 'invalid' });
  }
  const [row] = await readAgentProposals(async () => json({ items: [item] }), 'p 1', signal);
  for (const invalid of [{ ...detail, proposal_sha256: 'd'.repeat(64) }, { ...detail, base_checksum: 'e'.repeat(64) },
    { ...detail, candidate: null }, { ...detail, candidate: { ...candidate, interaction: { ...candidate.interaction, doc_id: 'elsewhere' } } }]) {
    await expect(readAgentProposal(async () => json(invalid), 'p 1', row, signal)).rejects.toThrow();
  }
  const reviewed = await readAgentProposal(async () => json(detail), 'p 1', row, signal);
  const approve = { action: 'approve', destructive: true, highCost: true } as const;
  for (const invalid of [{ ...draft, project_id: 'other' }, { ...draft, version_number: 4 }, { ...draft, id: 'wrong' }]) {
    await expect(decideAgentProposal(async () => json(invalid), reviewed, approve, signal)).rejects.toMatchObject({ reason: 'invalid' });
  }
  await expect(decideAgentProposal(async () => json({ proposal_id: 'wrong', status: 'rejected' }), reviewed, { action: 'reject' }, signal)).rejects.toMatchObject({ reason: 'invalid' });
});
