import { useMemo } from 'react';
import { validateLegacyAuthTarget } from '../security/apiOrigin';
import type { RemoteAuthoringConfig } from './VisualAuthoringEditor';

export function useRemoteContext(remote?: RemoteAuthoringConfig): symbol {
  return useMemo(() => Symbol('remote'), [
    remote?.endpoint, remote?.projectId, remote?.authToken, remote?.trustedApiBaseUrl,
    remote?.fetchImpl, remote?.getAccessToken, remote?.principal?.id, remote?.principal?.tenantId,
    remote?.principal?.organizationId, remote?.sessionEpoch,
  ]);
}

export async function fetchProject(remote: RemoteAuthoringConfig, signal: AbortSignal, path: string, init: RequestInit = {}): Promise<Response> {
  const impl = remote.fetchImpl ?? globalThis.fetch;
  if (typeof impl !== 'function') {throw new TypeError('fetch no disponible en este entorno');}
  const headers = new Headers(init.headers);
  if (!headers.has('Content-Type')) {headers.set('Content-Type', 'application/json');}
  const target = `${remote.endpoint.replace(/\/+$/, '')}${path}`;
  const authenticated = Boolean(remote.authToken) || headers.has('Authorization');
  if (authenticated) {validateLegacyAuthTarget(target, remote.trustedApiBaseUrl ?? remote.endpoint);}
  if (remote.authToken) {headers.set('Authorization', `Bearer ${remote.authToken}`);}
  return impl(target, {
    ...init,
    headers,
    ...(authenticated && { redirect: 'error' as const }),
    signal: init.signal ? AbortSignal.any([signal, init.signal]) : signal,
  });
}
