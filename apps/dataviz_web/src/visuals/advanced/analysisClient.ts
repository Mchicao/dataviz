import { Effect } from 'effect';
import { requestJsonEffect } from '../../runtime/http';
import type { RuntimeFetch } from '../../runtime/http';
import type { AnalysisScalar, QuestionContext } from './analysisState';

export interface AnalysisTarget {
  readonly runtimeEndpoint: string;
  readonly baseUrl?: string;
  readonly authToken?: string;
  readonly fetchImpl?: RuntimeFetch;
  readonly materializationToken?: string;
}

export interface FieldRef { readonly name: string; readonly entity?: string }

export type AnalysisRequest =
  | { operation: 'key_influencers'; query: unknown; outcome: string; factors: string[]; count: string; target: AnalysisScalar;
    alpha?: number; min_group?: number; max_depth?: number }
  | { operation: 'decomposition'; query: unknown; value: string; mode: 'high' | 'low';
    candidates: { alias: string; field: FieldRef }[]; path: { field: FieldRef; value: AnalysisScalar }[] }
  | { operation: 'ask'; question: string; datasource: string; context?: QuestionContext | null };

export type RequestAnalysis = (request: AnalysisRequest, signal: AbortSignal) => Promise<Record<string, unknown>>;

export class AnalysisRequestError extends Error {
  readonly status?: number;
  constructor(message: string, status?: number) {
    super(message);
    this.name = 'AnalysisRequestError';
    this.status = status;
  }
}

export function analysisEndpointForRuntime(runtimeEndpoint: string): string {
  return runtimeEndpoint.replace(/\/runtime(?:[?#].*)?$/, '/analysis');
}

export function requestAnalysis(target: AnalysisTarget, request: AnalysisRequest, signal: AbortSignal) {
  const base = analysisEndpointForRuntime(target.runtimeEndpoint);
  const endpoint = target.materializationToken
    ? `${base}?${new URLSearchParams({ materialization_token: target.materializationToken })}` : base;
  return Effect.runPromise(requestJsonEffect({
    body: JSON.stringify(request),
    endpoint,
    fetchImpl: target.fetchImpl,
    headers: { Accept: 'application/json', 'Content-Type': 'application/json',
      ...(target.authToken && { Authorization: `Bearer ${target.authToken}` }) },
    method: 'POST',
    signal,
    trustedApiBaseUrl: target.baseUrl,
  }).pipe(Effect.mapError((error) => new AnalysisRequestError(error.message, error.status)))).then((body) => {
    if (!body || typeof body !== 'object' || Array.isArray(body) || (body as Record<string, unknown>).operation !== request.operation) {
      throw new AnalysisRequestError('invalid analysis response');
    }
    return body as Record<string, unknown>;
  });
}
