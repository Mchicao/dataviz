import type { FetchRuntimeOptions, RuntimeErrorCode } from './client';
import type { RefreshVisualsResult } from './query';
import type { AnalysisRequest, AnalysisTarget } from '../visuals/advanced/analysisClient';

export class RuntimeLoadError extends Error {
  readonly code?: RuntimeErrorCode;
  constructor(message: string, code?: RuntimeErrorCode) {
    super(message);
    this.name = 'RuntimeLoadError';
    this.code = code;
  }
}

export const loadRuntimeClient = () => import('./client');
export const loadQueryClient = () => import('./query');

export function completeTotals({ updates, failures }: RefreshVisualsResult, windows: WeakMap<object, boolean>) {
  if (failures.length) {throw new Error('Invalid detail query');}
  return updates.map(([, data]) => {
    if (windows.get(data) !== false) {throw new Error('Incomplete totals');}
    return data;
  });
}

export async function fetchRuntime(options: FetchRuntimeOptions) {
  const client = await loadRuntimeClient();
  try {
    return await client.fetchRuntime(options);
  } catch (error) {
    throw new RuntimeLoadError(client.describeRuntimeError(error),
      error instanceof client.RuntimeClientError ? error.code : undefined);
  }
}

export async function requestAnalysis(target: AnalysisTarget, request: AnalysisRequest, signal: AbortSignal) {
  const client = await import('../visuals/advanced/analysisClient');
  return client.requestAnalysis(target, request, signal);
}
