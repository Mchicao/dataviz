import type { PublicationPrincipal } from '../publication/actions';
import { ALL_AUTHORING_PERMISSIONS } from '../authoring/permissions';
import type { AuthoringPermission } from '../authoring/permissions';
import type { WorkspaceApi } from '../workspaces/api';

export interface ProjectAccess {
  principal: PublicationPrincipal;
  permissions: readonly AuthoringPermission[];
  projectName?: string;
  publishedVersionId?: string;
}

const MAX_CATALOG_PAGES = 20;

export async function findProjectName(api: Pick<WorkspaceApi, 'listWorkspaces' | 'listProjects'>, projectId: string, signal: AbortSignal): Promise<string | undefined> {
  let pages = 0;
  for (const { id } of await api.listWorkspaces(signal)) {
    let cursor: string | null = null;
    do {
      if (signal.aborted || pages >= MAX_CATALOG_PAGES) { return undefined; }
      pages += 1;
      const page = await api.listProjects(id, cursor, signal);
      const found = page.items.find((project) => project.id === projectId);
      if (found) { return found.name; }
      cursor = page.next_cursor;
    } while (cursor);
  }
  return undefined;
}

export async function readProjectAccess(fetchImpl: typeof fetch, apiBase: string, projectId: string, signal: AbortSignal): Promise<ProjectAccess> {
  const response = await fetchImpl(`${apiBase}/api/projects/${encodeURIComponent(projectId)}/access`, { signal });
  if (!response.ok) { throw Object.assign(new Error('Project access unavailable'), { status: response.status }); }
  const body: unknown = await response.json();
  if (!body || typeof body !== 'object' || !('schema_version' in body) || body.schema_version !== '1.0'
    || !('project_id' in body) || body.project_id !== projectId || !('principal' in body)
    || !body.principal || typeof body.principal !== 'object' || !('permissions' in body)
    || !Array.isArray(body.permissions) || body.permissions.length > 20 || body.permissions.some((permission) => typeof permission !== 'string')) {
    throw new Error('Invalid project access');
  }
  const principal = body.principal;
  const granted = body.permissions;
  if (!('id' in principal) || !('tenant_id' in principal) || !('organization_id' in principal)
    || ![principal.id, principal.tenant_id, principal.organization_id].every((value) => typeof value === 'string' && value.length > 0 && value.length <= 200)) {
    throw new Error('Invalid project identity');
  }
  return {
    principal: { id: String(principal.id), tenantId: String(principal.tenant_id), organizationId: String(principal.organization_id) },
    permissions: ALL_AUTHORING_PERMISSIONS.filter((permission) => granted.includes(permission)),
    ...('project_name' in body && typeof body.project_name === 'string' && body.project_name.trim() ? { projectName: body.project_name.trim() } : {}),
    ...(granted.includes('consume') && 'published_version_id' in body && typeof body.published_version_id === 'string' && body.published_version_id
      ? { publishedVersionId: body.published_version_id } : {}),
  };
}
