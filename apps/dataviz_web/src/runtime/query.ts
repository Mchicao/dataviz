import type * as Schema from 'effect/Schema';
import type { AllowlistedQueryPredicate } from '../interactions/types';
import {
  attempt, decodeQueryBatch, fn, mapError, queryBody, queryEndpointForRuntime, QueryRefreshError,
  requestJsonEffect, result, resultsFromDataset, runPromise,
} from './queryRuntime';
import type { HttpRequestError, RuntimeFetch } from './http';
import type { QueryResults, VisualSpec } from './types';

export { queryBody, queryEndpointForRuntime, QueryRefreshError, resultsFromDataset } from './queryRuntime';

export const QUERY_BATCH_LIMIT = 32;
const QUERY_BATCH_BYTES = 2 * 1024 * 1024 - '{"queries":[]}'.length;
const encoder = new TextEncoder();

interface QueryGroup {
  readonly body: string;
  readonly indices: number[];
}

export interface VisualQueryFailure {
  readonly visuals: readonly string[];
  readonly status: number;
  readonly code: string;
}

export interface RefreshVisualsResult {
  readonly updates: (readonly [string, QueryResults])[];
  readonly failures: VisualQueryFailure[];
}

function rangeField(visual: VisualSpec) {
  const select = visual.query?.select;
  if (visual.kind !== 'slicer' || (visual.slicer_style !== 'range' && visual.selection_mode !== 'range')
    || !Array.isArray(select) || select.length !== 1) {return;}
  const item: { alias?: string; expression?: { kind?: string; name?: string } } = select[0];
  const ref = `field:${item?.alias || item?.expression?.name}`;
  if (item?.expression?.kind === 'field_ref' && Object.values(visual.data_roles ?? {}).every((role) => role === ref)) {
    return { ref, expression: item.expression };
  }
  return;
}

function batchQueries(
  visuals: readonly VisualSpec[],
  predicatesFor: (visualName: string) => readonly AllowlistedQueryPredicate[],
) {
  return attempt({
    catch: (cause) => new QueryRefreshError({
      message: cause instanceof Error ? cause.message : 'invalid query plan',
      cause,
    }),
    try: () => {
      const groups = new Map<string, number[]>();
      for (const [index, visual] of visuals.entries()) {
        const field = rangeField(visual);
        const query = field ? {
          ...visual.query, group_by: [], sort_by: [], limit: 1, offset: undefined,
          select: ['min', 'max'].map((name) => ({ alias: name, expression: { kind: 'agg', name, children: [field.expression] } })),
        } : visual.query;
        const body = queryBody({ ...visual, query }, predicatesFor(visual.name));
        const indices = groups.get(body);
        if (indices) {indices.push(index);}
        else {groups.set(body, [index]);}
      }
      const chunks: QueryGroup[][] = [];
      const failures: VisualQueryFailure[] = [];
      let chunk: QueryGroup[] = [];
      let bytes = 0;
      for (const [body, indices] of groups) {
        const size = encoder.encode(body).byteLength;
        if (size > QUERY_BATCH_BYTES) {
          failures.push({ code: 'REQUEST_BODY_TOO_LARGE', status: 413, visuals: indices.map((index) => visuals[index].name) });
          continue;
        }
        if (chunk.length === QUERY_BATCH_LIMIT || bytes + size > QUERY_BATCH_BYTES) {
          chunks.push(chunk);
          chunk = [];
          bytes = 0;
        }
        chunk.push({ body, indices });
        bytes += size + 1;
      }
      if (chunk.length > 0) {chunks.push(chunk);}
      return { chunks, failures };
    },
  });
}

function queryError(error: HttpRequestError): QueryRefreshError {
  const suffix = error.status ? ` (${error.status})` : '';
  return new QueryRefreshError({
    cause: error,
    message: error.kind === 'aborted' ? 'query aborted' : `query failed${suffix}`,
    status: error.status,
  });
}

export interface RefreshVisualsOptions {
  readonly onWindow?: (data: QueryResults, hasMore: boolean) => void;
  readonly runtimeEndpoint: string;
  readonly materializationToken?: string;
  readonly trustedApiBaseUrl?: string;
  readonly visuals: readonly VisualSpec[];
  readonly predicatesFor: (visualName: string) => readonly AllowlistedQueryPredicate[];
  readonly authToken?: string;
  readonly signal?: AbortSignal;
  readonly fetchImpl?: RuntimeFetch;
}

function invalidBatch(cause?: Schema.SchemaError): QueryRefreshError {
  return new QueryRefreshError({ cause, message: 'query returned an invalid dataset' });
}

export const refreshVisualsEffect = fn('DataViz.refreshVisuals')(
  function* runRefreshVisuals(options: RefreshVisualsOptions) {
    const { visuals, predicatesFor } = options;
    const { chunks, failures } = yield* batchQueries(visuals, predicatesFor);
    const updates: RefreshVisualsResult['updates'] = [];
    if (chunks.length === 0) {return { failures, updates };}

    const queryEndpoint = queryEndpointForRuntime(options.runtimeEndpoint);
    const endpoint = options.materializationToken
      ? `${queryEndpoint}?${new URLSearchParams({ materialization_token: options.materializationToken })}`
      : queryEndpoint;
    const headers = {
      Accept: 'application/json',
      'Content-Type': 'application/json',
      ...(options.authToken && { Authorization: `Bearer ${options.authToken}` }),
    };
    for (const [chunkIndex, chunk] of chunks.entries()) {
      const response = yield* requestJsonEffect({
        body: `{"queries":[${chunk.map((group) => group.body).join(',')}]}`,
        endpoint,
        fetchImpl: options.fetchImpl,
        headers,
        method: 'POST',
        signal: options.signal,
        trustedApiBaseUrl: options.trustedApiBaseUrl,
      }).pipe(result);
      if (response._tag === 'Failure') {
        const error = response.failure;
        const temporary = error.kind === 'network' || error.status === 429 || (error.status ?? 0) >= 500;
        if (!temporary || !chunkIndex) {return yield* queryError(error);}
        failures.push({
          code: 'QUERY_UNAVAILABLE',
          status: error.status ?? 0,
          visuals: chunks.slice(chunkIndex).flatMap((part) => part.flatMap(({ indices }) => indices.map((index) => visuals[index].name))),
        });
        break;
      }
      const batch = yield* decodeQueryBatch(response.success).pipe(mapError(invalidBatch));
      if (batch.results.length !== chunk.length) {return yield* invalidBatch();}
      for (const [index, group] of chunk.entries()) {
        const item = batch.results[index];
        if (item.status === 412 && options.materializationToken) {
          return yield* new QueryRefreshError({ message: 'runtime materialization changed', status: item.status });
        }
        if (item.dataset) {
          for (const position of group.indices) {
            const visual = visuals[position];
            const field = rangeField(visual);
            const row = item.dataset.rows[0];
            updates[position] = [visual.name, field
              ? { slicer_mode: 'range', [field.ref]: [row?.min ?? null, row?.max ?? null] }
              : resultsFromDataset(visual, item.dataset.rows)];
            if (item.dataset.has_more !== undefined) {options.onWindow?.(updates[position][1], item.dataset.has_more);}
          }
        } else if (item.status === 403 && item.error === 'DATA_ROLE_REQUIRED') {
          for (const position of group.indices) {updates[position] = [visuals[position].name, { reason: 'data_role_required', status: 'data_unavailable' }];}
        } else {
          failures.push({ code: item.error, status: item.status, visuals: group.indices.map((position) => visuals[position].name) });
        }
      }
    }
    return { failures, updates: failures.length ? updates.filter(Boolean) : updates };
  },
);

export function refreshVisuals(options: RefreshVisualsOptions): Promise<RefreshVisualsResult> {
  return runPromise(refreshVisualsEffect(options));
}

export { slicedVisual } from './slicedQuery';
