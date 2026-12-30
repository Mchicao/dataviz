import * as Effect from 'effect/Effect';
import type { FetchRuntimeOptions } from './client';
import { isVersionRuntimeEndpoint } from './endpoints';
import { requestJsonEffect } from './http';

export async function fetchDashboardImage(options: FetchRuntimeOptions, digest: string, mime: string): Promise<Blob> {
  if (!/^[a-f0-9]{64}$/.test(digest) || !/^image\/(png|gif|jpeg|webp|svg\+xml)$/.test(mime)) {
    throw new Error('Invalid image reference');
  }
  const runtime = options.endpoint?.split(/[?#]/, 1)[0] ?? '';
  const remote = isVersionRuntimeEndpoint(runtime);
  if (!remote && options.authToken) {throw new Error('Invalid image endpoint');}
  const endpoint = remote ? runtime.replace(/\/runtime$/, `/images/${digest}`)
    : `${runtime.slice(0, runtime.lastIndexOf('/') + 1)}images/${digest}`;
  const response = await Effect.runPromise(requestJsonEffect({
    endpoint,
    trustedApiBaseUrl: options.trustedApiBaseUrl ?? options.baseUrl,
    fetchImpl: options.fetchImpl,
    headers: { Accept: mime, ...(options.authToken && { Authorization: `Bearer ${options.authToken}` }) },
    responseType: 'blob',
    signal: options.signal,
  }));
  if (!(response instanceof Blob) || !response.size || response.size > 8 * 1024 * 1024
    || (remote && response.type.split(';')[0] !== mime)) {
    throw new Error('Invalid image response');
  }
  return remote ? response : response.slice(0, response.size, mime);
}
