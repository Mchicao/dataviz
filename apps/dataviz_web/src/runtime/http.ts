import * as Effect from 'effect/Effect';
import * as Data from 'effect/Data';
import { validateLegacyAuthTarget } from '../security/apiOrigin';
import { errorDetailOf } from '../errorDetail';

export interface RuntimeResponse {
  readonly ok: boolean;
  readonly status: number;
  readonly statusText: string;
  readonly json: () => Promise<unknown>;
  readonly blob?: () => Promise<Blob>;
}

export interface RuntimeFetchInit {
  readonly method?: string;
  readonly redirect?: RequestRedirect;
  readonly headers?: Record<string, string>;
  readonly body?: string;
  readonly signal?: AbortSignal;
}

export type RuntimeFetch = (input: string, init: RuntimeFetchInit) => Promise<RuntimeResponse>;

export class HttpRequestError extends Data.TaggedError('HttpRequestError')<{
  readonly cause?: unknown;
  readonly endpoint: string;
  readonly errorCode?: string;
  readonly errorDetail?: string;
  readonly kind: 'config' | 'network' | 'aborted' | 'http' | 'response';
  readonly message: string;
  readonly status?: number;
}> {}

export interface RequestJsonOptions {
  readonly responseType?: 'blob';
  readonly endpoint: string;
  readonly trustedApiBaseUrl?: string;
  readonly method?: string;
  readonly headers?: Record<string, string>;
  readonly body?: string;
  readonly signal?: AbortSignal;
  readonly fetchImpl?: RuntimeFetch;
}

interface GlobalWithFetch { readonly fetch?: unknown }

function isCallable<T extends (...args: never[]) => void>(value: unknown): value is T {
  return typeof value === 'function';
}

function resolveFetchImpl(provided: RuntimeFetch | undefined, endpoint: string) {
  if (provided) {return Effect.succeed(provided);}
  const globalFetch = (globalThis as GlobalWithFetch).fetch;
  return isCallable<RuntimeFetch>(globalFetch)
    ? Effect.succeed(globalFetch)
    : Effect.fail(new HttpRequestError({
        endpoint,
        kind: 'config',
        message: 'no fetch implementation available; pass fetchImpl',
      }));
}

function isAbortError(cause: unknown, signal?: AbortSignal): boolean {
  if (signal?.aborted) {return true;}
  return cause instanceof Error && cause.name === 'AbortError';
}

async function responseError(response: RuntimeResponse): Promise<{ errorCode?: string; errorDetail?: string }> {
  if (response.status < 400 || response.status >= 500) {return {};}
  try {
    const body = await response.json();
    const code = body && typeof body === 'object' && 'error' in body ? body.error : undefined;
    return {
      errorCode: typeof code === 'string' && /^[A-Z][A-Z0-9_]{0,63}$/.test(code) ? code : undefined,
      errorDetail: errorDetailOf(body),
    };
  } catch {
    return {};
  }
}

function describeCause(cause: unknown): string {
  return cause instanceof Error ? (cause.message || cause.name) : String(cause);
}

interface ComposedSignal {
  readonly signal: AbortSignal;
  readonly cleanup: () => void;
}

function requestSignal(effectSignal: AbortSignal, externalSignal?: AbortSignal): ComposedSignal {
  const cleanupNoop = (): void => {};
  if (!externalSignal || externalSignal === effectSignal) {
    return { cleanup: cleanupNoop, signal: effectSignal };
  }

  const abortSignalConstructor = AbortSignal as typeof AbortSignal & {
    readonly any?: (signals: AbortSignal[]) => AbortSignal;
  };
  if (isCallable(abortSignalConstructor.any)) {
    return {
      cleanup: cleanupNoop,
      signal: abortSignalConstructor.any([effectSignal, externalSignal]),
    };
  }

  const controller = new AbortController();
  const abortFrom = (source: AbortSignal) => controller.abort(source.reason);
  const onEffectAbort = () => abortFrom(effectSignal);
  const onExternalAbort = () => abortFrom(externalSignal);
  if (effectSignal.aborted) {abortFrom(effectSignal);}
  else if (externalSignal.aborted) {abortFrom(externalSignal);}
  else {
    effectSignal.addEventListener('abort', onEffectAbort, { once: true });
    externalSignal.addEventListener('abort', onExternalAbort, { once: true });
  }
  return {
    cleanup: () => {
      effectSignal.removeEventListener('abort', onEffectAbort);
      externalSignal.removeEventListener('abort', onExternalAbort);
    },
    signal: controller.signal,
  };
}

export const requestJsonEffect = Effect.fn('DataViz.requestJson')((options: RequestJsonOptions) =>
  Effect.gen(function* runRequestJson() {
    const authenticated = Object.keys(options.headers ?? {}).some((name) => name.toLowerCase() === 'authorization');
    if (authenticated) {
      yield* Effect.try({
        try: () => validateLegacyAuthTarget(options.endpoint, options.trustedApiBaseUrl),
        catch: (cause) => new HttpRequestError({
          cause,
          endpoint: options.endpoint,
          kind: 'config',
          message: 'authorization is restricted to trusted API origins',
        }),
      });
    }
    const fetchImpl = yield* resolveFetchImpl(options.fetchImpl, options.endpoint);
    return yield* Effect.tryPromise({
      catch: (cause) => {
        if (cause instanceof HttpRequestError) {return cause;}
        const aborted = isAbortError(cause, options.signal);
        return new HttpRequestError({
          kind: aborted ? 'aborted' : 'network',
          message: aborted
            ? 'request aborted'
            : `request failed: ${describeCause(cause)}`,
          endpoint: options.endpoint,
          cause,
        });
      },
      try: async (effectSignal) => {
        const composed = requestSignal(effectSignal, options.signal);
        try {
          composed.signal.throwIfAborted();
          const response = await fetchImpl(options.endpoint, {
            method: options.method ?? 'GET',
            headers: options.headers,
            body: options.body,
            signal: composed.signal,
            ...((authenticated || options.method === 'POST') && { redirect: 'error' as const }),
          });
          composed.signal.throwIfAborted();

          if (!response.ok) {
            const label = response.statusText
              ? `${response.status} ${response.statusText}`
              : String(response.status);
            throw new HttpRequestError({
              endpoint: options.endpoint,
              ...await responseError(response),
              kind: 'http',
              message: `request failed: ${label}`,
              status: response.status,
            });
          }

          try {
            const body = options.responseType === 'blob' ? await response.blob?.() : await response.json();
            composed.signal.throwIfAborted();
            return body;
          } catch (error) {
            const aborted = isAbortError(error, composed.signal);
            throw new HttpRequestError({
              kind: aborted ? 'aborted' : 'response',
              message: aborted
                ? 'request aborted'
                : options.responseType === 'blob' ? 'invalid image response' : `response is not valid JSON: ${describeCause(error)}`,
              endpoint: options.endpoint,
              cause: error,
            });
          }
        } finally {
          composed.cleanup();
        }
      },
    });
  }),
);
