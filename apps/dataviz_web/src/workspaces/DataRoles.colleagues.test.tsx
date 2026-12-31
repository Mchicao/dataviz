import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { Member, WorkspaceApi } from './api';
import { workspaceCopy } from './copy';
import { DataRoles } from './DataRoles';

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function member(principal_id: string, email: string): Member {
  return {
    email,
    granted_at: null,
    is_self: false,
    permissions: [],
    principal_id,
    role: 'viewer',
  };
}

describe('DataRoles colleagues pagination', () => {
  it('exhausts multiple member pages so colleagues on later pages resolve by email', async () => {
    const pages: Record<string, { items: Member[]; next_cursor: string | null }> = {
      '': { items: [member('u1', 'first@example.test')], next_cursor: 'c2' },
      c2: { items: [member('u2', 'second@example.test')], next_cursor: 'c3' },
      c3: { items: [member('u3', 'third@example.test')], next_cursor: null },
    };
    const listMembers = vi.fn(async (_target: unknown, cursor?: string | null) => pages[cursor ?? '']);
    const changeDataRole = vi.fn(async () => [{ members: ['u3'], role: 'North' }]);
    const api = {
      changeDataRole,
      listDataRoles: async () => [{ members: [], role: 'North' }],
      listMembers,
    } as unknown as WorkspaceApi;

    render(<DataRoles api={api} projectId="p1" workspaceId="w1" members={[]} t={workspaceCopy.en} />);
    await waitFor(() => expect(listMembers).toHaveBeenCalledTimes(3));
    expect(screen.queryByTestId('data-roles-colleagues-incomplete')).toBeNull();

    const input = screen.getByLabelText('Email or user ID for North');
    fireEvent.change(input, { target: { value: 'third@example.test' } });
    fireEvent.submit(input.closest('form') as HTMLFormElement);
    await waitFor(() => expect(changeDataRole).toHaveBeenCalledWith('p1', { add: ['u3'], expected_members: [], role: 'North' }, expect.anything()));
  });

  it('stops on a cyclic cursor, keeps loaded colleagues, and reports incomplete', async () => {
    const listMembers = vi.fn(async (_target: unknown, cursor?: string | null) => {
      if (!cursor) {
        return { items: [member('u1', 'first@example.test')], next_cursor: 'loop' };
      }
      return { items: [member('u2', 'second@example.test')], next_cursor: 'loop' };
    });
    const api = {
      changeDataRole: vi.fn(),
      listDataRoles: async () => [{ members: ['u1'], role: 'North' }],
      listMembers,
    } as unknown as WorkspaceApi;

    render(<DataRoles api={api} projectId="p1" workspaceId="w1" members={[]} t={workspaceCopy.en} />);
    const notice = await screen.findByTestId('data-roles-colleagues-incomplete');
    expect(notice.textContent).toMatch(/Could not load the full workspace member list/i);
    expect(listMembers).toHaveBeenCalledTimes(2);
    expect(screen.getByText('first@example.test')).toBeTruthy();
  });

  it('keeps partial colleagues and reports incomplete when a later page errors', async () => {
    const listMembers = vi.fn(async (_target: unknown, cursor?: string | null) => {
      if (!cursor) {
        return { items: [member('u1', 'first@example.test')], next_cursor: 'p2' };
      }
      throw new TypeError('network down');
    });
    const api = {
      changeDataRole: vi.fn(),
      listDataRoles: async () => [{ members: ['u1'], role: 'North' }],
      listMembers,
    } as unknown as WorkspaceApi;

    render(<DataRoles api={api} projectId="p1" workspaceId="w1" members={[]} t={workspaceCopy.es} />);
    const notice = await screen.findByTestId('data-roles-colleagues-incomplete');
    expect(notice.textContent).toMatch(/No se pudo cargar la lista completa de miembros/i);
    expect(screen.getByText('first@example.test')).toBeTruthy();
  });
});
