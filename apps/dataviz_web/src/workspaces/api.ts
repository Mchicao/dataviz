
import { WorkspaceApiError } from './errors';

export type WorkspaceRole = 'viewer' | 'editor' | 'owner';
export type InvitableRole = 'viewer' | 'editor';

interface Capabilities {
  view: boolean;
  edit: boolean;
  request_publish: boolean;
  publish: boolean;
  manage: boolean;
}
export interface Workspace {
  id: string;
  name: string;
  role: WorkspaceRole | null;
  capabilities: Capabilities;
  can_create_project: boolean;
}
interface PublishedState { version_number: number; version_id: string; published_at: string | null }
interface DraftState { version_number: number; version_id: string; updated_at: string; has_unpublished_changes: boolean }
export interface CatalogProject {
  id: string;
  name: string;
  description: string | null;
  created_at: string;
  role: WorkspaceRole | null;
  capabilities: Capabilities;
  published: PublishedState | null;
  draft: DraftState | null;
}
export interface ProjectPage { workspace_id: string; items: CatalogProject[]; next_cursor: string | null }
export interface Member {
  principal_id: string;
  email: string | null;
  role: WorkspaceRole | null;
  permissions: string[];
  granted_at: string | null;
  is_self: boolean;
}
export interface DataRole { role: string; members: string[] }
export interface MemberPage { items: Member[]; next_cursor: string | null }
export interface MemberChange { principal_id: string; previous_role: WorkspaceRole | null; role: WorkspaceRole | null; retains_workspace_access: boolean }
export interface Invitation {
  id: string;
  scope: 'organization' | 'project';
  resource_id: string;
  role: InvitableRole;
  label: string | null;
  invitee_principal_id: string | null;
  created_by: string;
  created_at: string;
  expires_at: string;
}
export interface IssuedInvitation {
  invitation: Invitation;
  token: string;
  accept_url: string | null;
  delivery: { status: string };
}
export interface AcceptedInvitation { workspace_id: string; scope: 'organization' | 'project'; project_id: string | null; role: WorkspaceRole; workspace_name: string | null; project_name: string | null }
export interface MemberTarget { workspaceId: string; projectId?: string }

interface WorkspaceApiConfig {
  apiBaseUrl: string;
  getAccessToken: () => string | Promise<string>;
  fetchImpl?: typeof fetch;
}

type Row = Record<string, unknown>;
const ROLES: readonly string[] = ['viewer', 'editor', 'owner'];

function invalid(): never { throw new WorkspaceApiError('INVALID_RESPONSE', 0); }
function row(value: unknown): Row {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) { invalid(); }
  return value as Row;
}
function str(value: unknown): string { if (typeof value !== 'string') { invalid(); } return value; }
function optStr(value: unknown): string | null { return value === null || value === undefined ? null : str(value); }
function bool(value: unknown): boolean { if (typeof value !== 'boolean') { invalid(); } return value; }
function count(value: unknown): number {
  if (typeof value !== 'number' || !Number.isSafeInteger(value) || value < 1) { invalid(); }
  return value;
}
function list(value: unknown): unknown[] { if (!Array.isArray(value)) { invalid(); } return value; }
function role(value: unknown): WorkspaceRole | null {
  if (value === null) { return null; }
  if (typeof value !== 'string' || !ROLES.includes(value)) { invalid(); }
  return value as WorkspaceRole;
}
function invitable(value: unknown): InvitableRole {
  if (value !== 'viewer' && value !== 'editor') { invalid(); }
  return value;
}
function scope(value: unknown): 'organization' | 'project' {
  if (value !== 'organization' && value !== 'project') { invalid(); }
  return value;
}
function capabilities(value: unknown): Capabilities {
  const r = row(value);
  return { edit: bool(r.edit), manage: bool(r.manage), publish: bool(r.publish), request_publish: bool(r.request_publish), view: bool(r.view) };
}
function workspace(value: unknown): Workspace {
  const r = row(value);
  return { can_create_project: bool(r.can_create_project), capabilities: capabilities(r.capabilities), id: str(r.id), name: str(r.name), role: role(r.role) };
}
function project(value: unknown): CatalogProject {
  const r = row(value);
  const published = r.published === null ? null : row(r.published);
  const draft = r.draft === null ? null : row(r.draft);
  return {
    capabilities: capabilities(r.capabilities), created_at: str(r.created_at), description: optStr(r.description), id: str(r.id), name: str(r.name), role: role(r.role),
    draft: draft && { has_unpublished_changes: bool(draft.has_unpublished_changes), updated_at: str(draft.updated_at), version_id: str(draft.version_id), version_number: count(draft.version_number) },
    published: published && { published_at: optStr(published.published_at), version_id: str(published.version_id), version_number: count(published.version_number) },
  };
}
function member(value: unknown): Member {
  const r = row(value);
  return { email: optStr(r.email), granted_at: optStr(r.granted_at), is_self: bool(r.is_self), permissions: list(r.permissions).map(str), principal_id: str(r.principal_id), role: role(r.role) };
}
function dataRole(value: unknown): DataRole {
  const r = row(value);
  return { members: list(r.members).map(str), role: str(r.role) };
}
function invitation(value: unknown): Invitation {
  const r = row(value);
  return {
    created_at: str(r.created_at), created_by: str(r.created_by), expires_at: str(r.expires_at), id: str(r.id), invitee_principal_id: optStr(r.invitee_principal_id),
    label: optStr(r.label), resource_id: str(r.resource_id), role: invitable(r.role), scope: scope(r.scope),
  };
}
function memberChange(value: unknown): MemberChange {
  const r = row(value);
  return { previous_role: role(r.previous_role), principal_id: str(r.principal_id), retains_workspace_access: bool(r.retains_workspace_access), role: role(r.role) };
}

export class WorkspaceApi {
  private readonly config: WorkspaceApiConfig;
  constructor(config: WorkspaceApiConfig) { this.config = config; }

  private async request(path: string, signal: AbortSignal | undefined, init: { method?: 'GET' | 'POST'; body?: unknown; headers?: Record<string, string> } = {}): Promise<unknown> {
    const token = (await this.config.getAccessToken()).trim();
    if (!token) { throw new WorkspaceApiError('SIGN_IN_REQUIRED', 401); }
    const headers: Record<string, string> = { Accept: 'application/json', Authorization: `Bearer ${token}`, ...init.headers };
    if (init.body !== undefined) { headers['Content-Type'] = 'application/json'; }
    let response: Response;
    try {
      response = await (this.config.fetchImpl ?? fetch)(`${this.config.apiBaseUrl.replace(/\/$/, '')}${path}`, {
        body: init.body === undefined ? undefined : JSON.stringify(init.body), cache: 'no-store', credentials: 'omit',
        headers, method: init.method ?? 'GET', redirect: 'error', signal,
      });
    } catch (error) {
      if (signal?.aborted) { throw error; }
      throw new WorkspaceApiError('NETWORK', 0);
    }
    const body: unknown = await response.json().catch(() => null);
    if (!response.ok) {
      const code = typeof body === 'object' && body !== null && 'error' in body && typeof body.error === 'string' ? body.error : `HTTP_${response.status}`;
      throw new WorkspaceApiError(code, response.status);
    }
    return body;
  }

  private static base(target: MemberTarget): string {
    const ws = `/api/workspaces/${encodeURIComponent(target.workspaceId)}`;
    return target.projectId === undefined ? ws : `${ws}/projects/${encodeURIComponent(target.projectId)}`;
  }

  private static page(cursor: string | null | undefined, limit = 50): string {
    const query = new URLSearchParams({ limit: String(limit) });
    if (cursor) { query.set('cursor', cursor); }
    return `?${query}`;
  }

  async listWorkspaces(signal?: AbortSignal): Promise<Workspace[]> {
    return list(row(await this.request('/api/workspaces', signal)).items).map(workspace);
  }

  async listProjects(workspaceId: string, cursor?: string | null, signal?: AbortSignal): Promise<ProjectPage> {
    const r = row(await this.request(`/api/workspaces/${encodeURIComponent(workspaceId)}/projects${WorkspaceApi.page(cursor)}`, signal));
    return { items: list(r.items).map(project), next_cursor: optStr(r.next_cursor), workspace_id: str(r.workspace_id) };
  }

  async createProject(workspaceId: string, input: { name: string; description?: string }, idempotencyKey: string, signal?: AbortSignal): Promise<{ project: CatalogProject; replayed: boolean }> {
    const r = row(await this.request(`/api/workspaces/${encodeURIComponent(workspaceId)}/projects`, signal, {
      body: { description: input.description?.trim() || null, name: input.name }, headers: { 'Idempotency-Key': idempotencyKey }, method: 'POST',
    }));
    return { project: project(r.project), replayed: bool(r.replayed) };
  }

  async listMembers(target: MemberTarget, cursor?: string | null, signal?: AbortSignal): Promise<MemberPage> {
    const r = row(await this.request(`${WorkspaceApi.base(target)}/members${WorkspaceApi.page(cursor)}`, signal));
    return { items: list(r.items).map(member), next_cursor: optStr(r.next_cursor) };
  }

  async setRole(target: MemberTarget, input: { principalId: string; role: WorkspaceRole; expectedRole: WorkspaceRole | null }, signal?: AbortSignal): Promise<MemberChange> {
    return memberChange(await this.request(`${WorkspaceApi.base(target)}/members/role`, signal, {
      body: { expected_role: input.expectedRole, principal_id: input.principalId, role: input.role }, method: 'POST',
    }));
  }

  async removeMember(target: MemberTarget, input: { principalId: string; expectedRole: WorkspaceRole | null }, signal?: AbortSignal): Promise<MemberChange> {
    return memberChange(await this.request(`${WorkspaceApi.base(target)}/members/remove`, signal, {
      body: { expected_role: input.expectedRole, principal_id: input.principalId }, method: 'POST',
    }));
  }

  private static dataRoles(projectId: string): string { return `/api/projects/${encodeURIComponent(projectId)}/data-roles`; }

  async listDataRoles(projectId: string, signal?: AbortSignal): Promise<DataRole[]> {
    return list(row(await this.request(WorkspaceApi.dataRoles(projectId), signal)).items).map(dataRole);
  }

  async changeDataRole(projectId: string, input: { role: string; add?: string[]; remove?: string[]; expected_members?: readonly string[] }, signal?: AbortSignal): Promise<DataRole[]> {
    return list(row(await this.request(WorkspaceApi.dataRoles(projectId), signal, { body: input, method: 'POST' })).items).map(dataRole);
  }

  async listInvitations(target: MemberTarget, signal?: AbortSignal): Promise<Invitation[]> {
    return list(row(await this.request(`${WorkspaceApi.base(target)}/invitations?limit=100`, signal)).items).map(invitation);
  }

  async createInvitation(target: MemberTarget, input: { role: InvitableRole; ttlHours: number; label?: string; inviteePrincipalId?: string }, signal?: AbortSignal): Promise<IssuedInvitation> {
    const r = row(await this.request(`${WorkspaceApi.base(target)}/invitations`, signal, {
      body: { invitee_principal_id: input.inviteePrincipalId?.trim() || null, label: input.label?.trim() || null, role: input.role, ttl_hours: input.ttlHours }, method: 'POST',
    }));
    return { accept_url: optStr(r.accept_url), delivery: { status: str(row(r.delivery).status) }, invitation: invitation(r.invitation), token: str(r.token) };
  }

  async revokeInvitation(target: MemberTarget, invitationId: string, signal?: AbortSignal): Promise<void> {
    await this.request(`${WorkspaceApi.base(target)}/invitations/${encodeURIComponent(invitationId)}/revoke`, signal, { method: 'POST' });
  }

  async acceptInvitation(token: string, signal?: AbortSignal): Promise<AcceptedInvitation> {
    const r = row(await this.request('/api/workspace-invitations/accept', signal, { body: { token }, method: 'POST' }));
    const accepted = role(r.role);
    if (accepted === null) { invalid(); }
    return { project_id: optStr(r.project_id), project_name: optStr(r.project_name), workspace_name: optStr(r.workspace_name), role: accepted, scope: scope(r.scope), workspace_id: str(r.workspace_id) };
  }
}
