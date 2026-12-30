import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import App from './app';
import { createAuthoringDocument } from './authoring/seed';
import { VisualAuthoringEditor } from './authoring/VisualAuthoringEditor';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from './runtime/types';
import type { VisualSpec } from './runtime/types';
import { AccessPanel } from './workspaces/AccessPanel';
import type { WorkspaceApi } from './workspaces/api';

beforeEach(() => { document.documentElement.lang = 'en'; window.localStorage.setItem('dataviz-demo-lang', 'en'); });
afterEach(() => { cleanup(); vi.restoreAllMocks(); window.localStorage.clear(); });

const button = (name: string | RegExp) => screen.getByRole('button', { name });
const settled = (check: () => void) => waitFor(check, { timeout: 1000 });
const press = (control: HTMLElement) => { control.focus(); fireEvent.click(control); };

const visual = (name: string, kind: string, page: string, data_roles: Record<string, string>): VisualSpec => (
  { data_roles, kind, name, page, query: { from_datasource: 'orders', select: [] } }
);

function report(pages: readonly string[], extra: Record<string, unknown> = {}) {
  return render(<App persistBookmarks={false} initialPayload={{
    plan: { ...extra, schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: pages.flatMap((page) => [
      visual(`Zone ${page}`, 'slicer', page, { filter_target: 'field:Zone' }),
      visual(`Total ${page}`, 'card', page, { value: 'measure:Sales' }),
    ]) },
    results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: Object.fromEntries(pages.flatMap((page) => [
      [`Zone ${page}`, { 'field:Zone': ['North', 'South'] }], [`Total ${page}`, { 'measure:Sales': 42 }],
    ])) },
  }} />);
}

test('clearing the filters keeps focus in the report actions', async () => {
  report(['Sales']);
  fireEvent.change(screen.getByRole('combobox'), { target: { value: 'South' } });
  const clear = button('Clear filters');
  press(clear);
  expect(clear.matches(':disabled')).toBe(true);
  await settled(() => expect(document.activeElement).toBe(screen.getByRole('toolbar', { name: 'Report actions' })));
});

test('the clear filters button keeps its name when phones hide its text', () => {
  report(['Sales']);
  fireEvent.change(screen.getByRole('combobox'), { target: { value: 'South' } });
  const clear = button('Clear filters');
  clear.querySelector('span')!.hidden = true;
  expect(button('Clear filters')).toBe(clear);
});

test('going back to the first page keeps focus in the report actions', async () => {
  report(['Sales', 'Costs']);
  fireEvent.click(button('Costs'));
  press(button('Back to previous page (Sales)'));
  await settled(() => expect(document.activeElement).toBe(screen.getByRole('toolbar', { name: 'Report actions' })));
  fireEvent.blur(document.activeElement!);
  expect(screen.getByRole('toolbar').hasAttribute('tabindex')).toBe(false);
});

test('reaching the oldest change keeps focus beside undo and redo', async () => {
  render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
  fireEvent.click(button('Bars'));
  const undo = button(/^Undo/);
  press(undo);
  expect(undo.matches(':disabled')).toBe(true);
  await settled(() => expect(document.activeElement).toBe(undo.closest('[role="group"]')));
});

test('deleting a visual from its menu keeps focus in the workspace and paste still works', async () => {
  render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
  fireEvent.click(button('Bars'));
  fireEvent.click(button('Bars'));
  const frames = () => document.querySelectorAll('.dv-editable-visual');
  const count = frames().length;
  const [copied, deleted] = document.querySelectorAll<HTMLElement>('.dv-editable-visual');
  press(copied!);
  fireEvent.keyDown(copied!, { ctrlKey: true, key: 'c' });
  deleted!.focus();
  fireEvent.keyDown(deleted!, { key: 'F10', shiftKey: true });
  fireEvent.click(within(screen.getByRole('menu')).getByRole('menuitem', { name: /Delete/ }));
  expect(frames()).toHaveLength(count - 1);
  await settled(() => expect(document.activeElement).not.toBe(document.body));
  expect(document.activeElement?.contains(document.querySelector('.dv-authoring-canvas'))).toBe(true);
  fireEvent.keyDown(document.activeElement!, { ctrlKey: true, key: 'v' });
  expect(frames()).toHaveLength(count);
});

const member = (principal_id: string, is_self: boolean) => ({ granted_at: null, is_self, permissions: [], principal_id, role: is_self ? 'owner' : 'viewer' });

test('removing a member asks from the safe answer and leaves focus in the panel', async () => {
  const api = {
    listInvitations: async () => [],
    listMembers: async () => ({ items: [member('owner-sub', true), member('vera-sub', false)], next_cursor: null }),
    removeMember: async () => ({ retains_workspace_access: false }),
  } as unknown as WorkspaceApi;
  const onClose = vi.fn();
  render(<AccessPanel api={api} locale="en" onClose={onClose} target={{ workspaceId: 'w' }} title="People" />);
  const row = within((await screen.findByText('vera-sub', { selector: 'span' })).closest('tr')!);
  press(row.getByRole('button', { name: 'Remove' }));
  const cancel = row.getByRole('button', { name: 'Cancel' });
  await settled(() => expect(document.activeElement).toBe(cancel));
  expect(document.getElementById(cancel.getAttribute('aria-describedby') ?? '')?.textContent).toContain('vera-sub');
  press(cancel);
  await settled(() => expect(document.activeElement).toBe(row.getByRole('button', { name: 'Remove' })));
  press(row.getByRole('button', { name: 'Remove' }));
  press(row.getByRole('button', { name: /vera-sub/ }));
  await settled(() => expect(screen.queryByText('vera-sub', { selector: 'span' })).toBeNull());
  await settled(() => expect(document.activeElement).toBe(screen.getByRole('dialog')));
  fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
  expect(onClose).toHaveBeenCalledOnce();
});

test('the page of a detail link is named by its title', () => {
  report(['Sales', 'p-7f3a'], {
    metadata: {
      interaction_ir: { pages: [{ page_id: 'Sales', drills: [{ drill_through_page_id: 'p-7f3a', target_visual_id: 'Total Sales' }] }] },
      page_titles: { 'p-7f3a': 'Order lines' },
    },
  });
  expect(button(/^Go to detail Order lines from/).textContent).toBe('Go to detail: Order lines');
});
