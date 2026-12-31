import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { AuthController } from '../auth/controller';
import type { WorkspaceApi } from '../workspaces/api';
import ProjectPage from './ProjectPage';

vi.mock(import('../authoring/AuthoringEntry'), () => ({
  default: (props?: { projectName?: string }) => <div data-testid="mock-authoring">{props?.projectName ?? ''}</div>,
}));

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function createController(): AuthController {
  return {
    fetch: vi.fn(async () => new Response(JSON.stringify({
      permissions: ['author', 'consume'],
      principal: { id: 'user-1', organization_id: 'org-1', tenant_id: 'tenant-1' },
      project_id: 'proj-42',
      schema_version: '1.0',
    }), { status: 200 })),
    getAccessToken: vi.fn(async () => 'token'),
  } as unknown as AuthController;
}

describe('ProjectPage name lookup fallback and footer', () => {
  it('logs failed name lookup, falls back to projectId, and retries from the footer', async () => {
    const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
    let failLookup = true;
    const api = {
      listProjects: vi.fn(async () => ({
        items: [{ id: 'proj-42', name: 'Executive Sales' }],
        next_cursor: null,
        workspace_id: 'w1',
      })),
      listWorkspaces: vi.fn(async () => {
        if (failLookup) {
          throw new Error('catalog unavailable');
        }
        return [{ id: 'w1', name: 'Main' }];
      }),
    } as unknown as WorkspaceApi;

    render(
      <ProjectPage
        api={api}
        apiBase="https://api.example.test"
        controller={createController()}
        epoch={1}
        locale="en"
        projectId="proj-42"
        review={false}
      />,
    );

    const authoring = await screen.findByTestId('mock-authoring');
    await waitFor(() => expect(authoring.textContent).toBe('proj-42'));
    expect(warnSpy).toHaveBeenCalledWith(
      'Failed to resolve project name',
      expect.objectContaining({ projectId: 'proj-42' }),
    );
    const footer = screen.getByRole('contentinfo');
    expect(footer.textContent).toContain('proj-42');

    failLookup = false;
    fireEvent.click(screen.getByRole('button', { name: 'Retry project name lookup' }));
    await waitFor(() => expect(authoring.textContent).toBe('Executive Sales'));
    expect(screen.queryByRole('contentinfo')).toBeNull();
  });
});
