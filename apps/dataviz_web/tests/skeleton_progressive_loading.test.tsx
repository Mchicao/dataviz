import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import App from '../src/app';
import AuthoringEntry from '../src/authoring/AuthoringEntry';
import UploadPage from '../src/connections/UploadPage';
import MigrationEntry from '../src/demos/migration/MigrationEntry';
import type { RuntimeFetch, RuntimePayload, RuntimeResponse } from '../src/runtime/client';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../src/runtime/types';
import ProjectPage from '../src/saas/ProjectPage';
import type { AuthController } from '../src/auth/controller';
import { AccessPanel } from '../src/workspaces/AccessPanel';
import type { WorkspaceApi } from '../src/workspaces/api';
import { WorkspaceCatalog } from '../src/workspaces/WorkspaceCatalog';

function deferred<T>() {
  let done!: (value: T) => void;
  let fail!: (reason?: unknown) => void;
  const promise = new Promise<T>((resolve, reject) => {
    done = resolve;
    fail = reject;
  });
  return { promise, reject: fail, resolve: done };
}

function jsonResponse(body: unknown, status = 200): RuntimeResponse {
  return {
    json: async () => body,
    ok: status >= 200 && status < 300,
    status,
    statusText: status === 200 ? 'OK' : 'Error',
  };
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  window.localStorage.clear();
  window.history.replaceState(null, '', '/');
});

describe('box-matched skeletons and progressive arrival', () => {
  it('renders the viewer shell skeleton with reportName immediately and exact visual skeletons on lazy page switch', async () => {
    const firstPage = deferred<RuntimeResponse>();
    const secondPage = deferred<RuntimeResponse>();
    const fullPlan: RuntimePayload['plan'] = {
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals: [
        {
          data_roles: { value: 'measure:Sales' },
          geometry: { height: 120, width: 260, x: 20, y: 20 },
          kind: 'card',
          name: 'p1_kpi',
          page: 'Overview',
          query: { from_datasource: 'orders', select: [] },
          title: 'Total Sales',
        },
        {
          data_roles: { x_axis: 'field:Region', y_axis: 'measure:Sales' },
          geometry: { height: 280, width: 520, x: 20, y: 20 },
          kind: 'bar',
          name: 'p2_bar',
          page: 'Details',
          query: { from_datasource: 'orders', select: [] },
          title: 'Sales by Region',
        },
        {
          data_roles: { value: 'measure:Profit' },
          geometry: { height: 120, width: 260, x: 560, y: 20 },
          kind: 'kpi',
          name: 'p2_kpi',
          page: 'Details',
          query: { from_datasource: 'orders', select: [] },
          title: 'Total Profit',
        },
      ],
    };
    const fetchImpl = vi.fn<RuntimeFetch>((url) => (
      url.includes('first_page=true') ? firstPage.promise : secondPage.promise
    ));

    const { container, rerender } = render(
      <App fetchImpl={fetchImpl} locale="en" persistBookmarks={false} shell versionId="v1" />,
    );

    const skeleton = container.querySelector('[data-skeleton="viewer-shell"]');
    expect(skeleton).toBeTruthy();
    expect(skeleton?.getAttribute('aria-busy')).toBe('true');

    rerender(
      <App fetchImpl={fetchImpl} locale="en" persistBookmarks={false} reportName="Executive Sales.pbix" shell versionId="v1" />,
    );
    expect(screen.getByText('Executive Sales')).toBeTruthy();
    expect(container.querySelector('[data-skeleton="viewer-shell"]')).toBeTruthy();

    await act(async () => {
      firstPage.resolve(jsonResponse({
        materialization_token: 'tok-a',
        page_id: 'Overview',
        plan: fullPlan,
        results: {
          schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
          visuals: { p1_kpi: { 'measure:Sales': 4200 } },
        },
      }));
    });

    await screen.findByText('Total Sales');
    expect(container.querySelector('[data-skeleton="viewer-shell"]')).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: 'Details' }));
    await waitFor(() => expect(fetchImpl).toHaveBeenCalledTimes(2));

    const pageSkeleton = container.querySelector('[data-skeleton="page-visuals"]');
    expect(pageSkeleton).toBeTruthy();
    const visualSkeletons = [...container.querySelectorAll<HTMLElement>('.dv-skeleton-visual')];
    expect(visualSkeletons).toHaveLength(2);
    expect(visualSkeletons.map((node) => node.dataset.visualKind)).toEqual(['bar', 'kpi']);
    expect(pageSkeleton?.textContent).toContain('Sales by Region');
    expect(pageSkeleton?.textContent).toContain('Total Profit');

    await act(async () => {
      secondPage.resolve(jsonResponse({
        materialization_token: 'tok-a',
        page_id: 'Details',
        results: {
          schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
          visuals: {
            p2_bar: { 'field:Region': ['North', 'South'], 'measure:Sales': [200, 300] },
            p2_kpi: { 'measure:Profit': 950 },
          },
        },
      }));
    });

    await waitFor(() => expect(container.querySelector('[data-skeleton="page-visuals"]')).toBeNull());
    expect(container.querySelectorAll('.dv-visual')).toHaveLength(2);
  });

  it('reveals workspace header as soon as workspaces arrive while projects keep a table skeleton', async () => {
    const workspaces = deferred<Awaited<ReturnType<WorkspaceApi['listWorkspaces']>>>();
    const projects = deferred<Awaited<ReturnType<WorkspaceApi['listProjects']>>>();
    const api = {
      listProjects: vi.fn(() => projects.promise),
      listWorkspaces: vi.fn(() => workspaces.promise),
    } as unknown as WorkspaceApi;

    const { container } = render(<WorkspaceCatalog api={api} locale="en" />);
    expect(container.querySelector('[data-skeleton="workspace-catalog"]')).toBeTruthy();
    expect(container.querySelector('[data-skeleton="workspace-table"]')).toBeTruthy();

    await act(async () => {
      workspaces.resolve([{
        can_create_project: true,
        capabilities: { edit: true, manage: true, publish: true, request_publish: true, view: true },
        id: 'ws-1',
        name: 'Acme Analytics',
        role: 'owner',
      }]);
    });

    expect(screen.getByRole('heading', { level: 1, name: 'Acme Analytics' })).toBeTruthy();
    expect(screen.getByRole('button', { name: 'New project' })).toBeTruthy();
    expect(container.querySelector('[data-skeleton="workspace-table"]')).toBeTruthy();

    await act(async () => {
      projects.resolve({
        items: [{
          capabilities: { edit: true, manage: true, publish: true, request_publish: true, view: true },
          created_at: '2026-11-01T00:00:00Z',
          description: 'Revenue tracking',
          draft: null,
          id: 'p1',
          name: 'Revenue',
          published: null,
          role: 'owner',
        }],
        next_cursor: null,
        workspace_id: 'ws-1',
      });
    });

    await screen.findByRole('table');
    expect(container.querySelector('[data-skeleton="workspace-table"]')).toBeNull();
    expect(screen.getByText('Revenue')).toBeTruthy();
  });

  it('reveals AccessPanel members independently before pending invitations finish loading', async () => {
    const members = deferred<Awaited<ReturnType<WorkspaceApi['listMembers']>>>();
    const invitations = deferred<Awaited<ReturnType<WorkspaceApi['listInvitations']>>>();
    const api = {
      listInvitations: vi.fn(() => invitations.promise),
      listMembers: vi.fn(() => members.promise),
    } as unknown as WorkspaceApi;

    const { container } = render(
      <AccessPanel api={api} locale="en" onClose={() => {}} target={{ workspaceId: 'ws-1' }} title="Workspace access" />,
    );
    expect(container.querySelectorAll('[data-skeleton="workspace-table"]')).toHaveLength(2);

    await act(async () => {
      members.resolve({
        items: [{ granted_at: null, is_self: true, permissions: [], principal_id: 'owner-1', role: 'owner' }],
        next_cursor: null,
      });
    });

    expect(screen.getByText('owner-1')).toBeTruthy();
    expect(container.querySelectorAll('[data-skeleton="workspace-table"]')).toHaveLength(1);

    await act(async () => {
      invitations.resolve([]);
    });

    await screen.findByText('No pending invitations.');
    expect(container.querySelectorAll('[data-skeleton="workspace-table"]')).toHaveLength(0);
  });

  it('renders MigrationEntry chrome immediately with a body skeleton while the artifact fetches', () => {
    const pending = deferred<Response>();
    vi.stubGlobal('fetch', vi.fn(() => pending.promise));

    const { container } = render(<MigrationEntry />);
    expect(screen.getByRole('heading', { level: 1, name: /Power BI/ })).toBeTruthy();
    expect(screen.getByRole('navigation')).toBeTruthy();
    expect(container.querySelector('[data-skeleton="migration"]')).toBeTruthy();
  });

  it('renders ProjectPage and AuthoringEntry studio skeletons matching layout before data resolves', async () => {
    const accessPending = deferred<Response>();
    const controller = {
      fetch: vi.fn(() => accessPending.promise),
      getAccessToken: vi.fn(async () => 'tok'),
    } as unknown as AuthController;

    const { container } = render(
      <ProjectPage api={{} as WorkspaceApi} apiBase="https://api.test" controller={controller} epoch={1} locale="en" projectId="p1" review={false} />,
    );
    expect(container.querySelector('[data-skeleton="project-page"]')).toBeTruthy();
    expect(container.querySelector('[data-skeleton="studio"]')).toBeTruthy();

    cleanup();

    const bootstrapPending = deferred<Response>();
    const remoteFetch = vi.fn(() => bootstrapPending.promise) as unknown as typeof fetch;
    const { container: studioContainer } = render(
      <AuthoringEntry
        projectName="Revenue Board"
        remote={{ endpoint: 'https://api.test', fetchImpl: remoteFetch, projectId: 'p1' }}
      />,
    );
    await waitFor(() => expect(studioContainer.querySelector('[data-skeleton="studio"]')).toBeTruthy());
    expect(screen.getByText('Revenue Board')).toBeTruthy();
    expect(screen.getByTestId('remote-save-state')).toBeTruthy();
  });

  it('renders UploadPage heading immediately with a form skeleton while opening the link', () => {
    window.history.replaceState(null, '', `/upload#${'a'.repeat(40)}.${'b'.repeat(43)}`);
    const openPending = deferred<Response>();
    vi.stubGlobal('fetch', vi.fn(() => openPending.promise));

    const { container } = render(<UploadPage locale="en" />);
    expect(screen.getByRole('heading', { level: 1 })).toBeTruthy();
    expect(container.querySelector('[data-skeleton="upload-form"]')).toBeTruthy();
  });
});
