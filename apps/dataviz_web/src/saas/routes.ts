const APP_PATH = /^\/(?:[\w-]+(?:\/[\w-]+)*)?$/;
const isCallbackPath = (value: unknown): value is string => typeof value === 'string' && value !== '/' && APP_PATH.test(value);

export function isSaaSPath(path: string, callbackPath: unknown = '/auth/callback'): boolean {
  return path === '/app' || path.startsWith('/app/') || path === '/auth/callback'
    || (isCallbackPath(callbackPath) && path === callbackPath);
}

export type SaaSRoute = { kind: 'catalog' } | { kind: 'invitation' }
  | { kind: 'project'; projectId: string; review: boolean } | { kind: 'viewer'; versionId: string; projectId?: string }
  | { kind: 'not-found' };

function routeId(value: string | null): string | undefined {
  return value && value.length <= 200 && value !== '.' && value !== '..' && !/[\u0000-\u001F\u007F/\\]/.test(value) ? value : undefined;
}

export function saaSRoute(url: URL): SaaSRoute {
  const path = url.pathname.replace(/\/+$/, '');
  if (path === '/app') { return { kind: 'catalog' }; }
  if (path === '/app/invitations/accept') { return { kind: 'invitation' }; }
  if (path === '/app/view') {
    const versionId = routeId(url.searchParams.get('version'));
    const projectId = routeId(url.searchParams.get('project'));
    return versionId ? { kind: 'viewer', versionId, ...(projectId && { projectId }) } : { kind: 'not-found' };
  }
  const project = /^\/app\/projects\/([^/]+)(\/publication)?$/.exec(path);
  if (project) {
    let projectId: string | undefined;
    try { projectId = routeId(decodeURIComponent(project[1])); } catch { projectId = undefined; }
    return projectId ? { kind: 'project', projectId, review: Boolean(project[2]) } : { kind: 'not-found' };
  }
  return { kind: 'not-found' };
}
