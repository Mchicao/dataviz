import * as Effect from 'effect/Effect';
import * as Data from 'effect/Data';
import * as Schema from 'effect/Schema';

import { parseCustomVisualSpec } from '../visuals/custom/spec';
import type { CustomVisualSpec } from '../visuals/custom/spec';
import { requestJsonEffect } from './http';
import type { HttpRequestError, RuntimeFetch } from './http';
import {
  RENDER_PLAN_SCHEMA_VERSION,
  RUNTIME_RESULTS_SCHEMA_VERSION,
  FIGURE_FORMS,
} from './types';
import type { RemoteBookmarkStatePayload } from './types';
import { isVersionRuntimeEndpoint, runtimeEndpointFor } from './endpoints';
import { tr } from '../uiText';

export type { RuntimeFetch, RuntimeFetchInit, RuntimeResponse } from './http';
export { isVersionRuntimeEndpoint, runtimeEndpointFor } from './endpoints';

const RUNTIME_ERROR_CODES = [
  'config',
  'network',
  'aborted',
  'auth',
  'not_found',
  'server',
  'client',
  'materialization_changed',
  'not_materialized',
  'response',
] as const;

export type RuntimeErrorCode = (typeof RUNTIME_ERROR_CODES)[number];

export class RuntimeClientError extends Data.TaggedError('RuntimeClientError')<{
  readonly cause?: unknown;
  readonly code: RuntimeErrorCode;
  readonly endpoint?: string;
  readonly message: string;
  readonly status?: number;
}> {}

export function bookmarksEndpointForRuntime(runtimeEndpoint: string): string {
  return runtimeEndpoint.replace(/\/runtime(?:[?#].*)?$/, '/bookmarks');
}

type RuntimePageSelection = 'first' | {
  readonly id: string;
  readonly materializationToken?: string;
  readonly knownPlan?: RuntimePayload['plan'];
};

export interface FetchRuntimeOptions {
  readonly endpoint?: string;
  readonly versionId?: string;
  readonly baseUrl?: string;
  readonly trustedApiBaseUrl?: string;
  readonly authToken?: string;
  readonly signal?: AbortSignal;
  readonly fetchImpl?: RuntimeFetch;
  readonly headers?: Record<string, string>;
  readonly page?: RuntimePageSelection;
}

const ScalarSchema = Schema.Union([Schema.Finite, Schema.String, Schema.Boolean, Schema.Null]);
const ParameterValueSchema = Schema.Union([Schema.Finite, Schema.String, Schema.Boolean]);
const RowSchema = Schema.Record(Schema.String, ScalarSchema);
const QueryResultSchema = Schema.Union([
  ScalarSchema,
  Schema.Array(ScalarSchema),
  Schema.Array(RowSchema),
]);
const QueryResultsSchema = Schema.Record(Schema.String, QueryResultSchema);
const PositiveIntegerSchema = Schema.Int.check(Schema.makeFilter(
  (value) => value > 0,
  { expected: 'a positive integer' },
));
const NonNegativeIntegerSchema = Schema.Int.check(Schema.makeFilter(
  (value) => value >= 0,
  { expected: 'a nonnegative integer' },
));
const ForecastSpecSchema = Schema.Struct({
  confidence_level: Schema.Finite.check(Schema.makeFilter(
    (value) => value > 0 && value < 100,
    { expected: 'a confidence level strictly between 0 and 100' },
  )),
  fill_missing: Schema.Boolean,
  horizon: PositiveIntegerSchema,
  ignore_last: NonNegativeIntegerSchema,
  period: Schema.Literals(['day', 'week', 'month', 'quarter', 'year']),
  prediction_intervals: Schema.Boolean,
  seasonal: Schema.Boolean,
  time_field: Schema.NonEmptyString,
  value_field: Schema.NonEmptyString,
});
const FigureSchema = Schema.Struct({
  fill: Schema.optional(Schema.NullOr(Schema.String)),
  fill_opacity: Schema.optional(Schema.NullOr(Schema.Finite)),
  form: Schema.Literals(FIGURE_FORMS),
  rotation: Schema.optional(Schema.NullOr(Schema.Finite)),
  stroke: Schema.optional(Schema.NullOr(Schema.String)),
  stroke_width: Schema.optional(Schema.NullOr(Schema.Finite)),
  text: Schema.optional(Schema.NullOr(Schema.String)),
});
const VisualSpecSchema = Schema.Struct({
  'shape': Schema.optional(Schema.NullOr(FigureSchema)),
  map_style: Schema.optional(Schema.NullOr(Schema.String)),
  image: Schema.optional(Schema.Struct({
    alt: Schema.optional(Schema.String),
    content_type: Schema.optional(Schema.String),
    fit: Schema.optional(Schema.Literals(['contain', 'cover', 'fill', 'none'])),
    href: Schema.optional(Schema.String),
    sha256: Schema.optional(Schema.String),
  })),
  custom_spec: Schema.optional(Schema.NullOr(Schema.declare((value): value is CustomVisualSpec => {
    try {
      parseCustomVisualSpec(value);
      return true;
    } catch {
      return false;
    }
  }))),
  data_roles: Schema.optional(Schema.Record(Schema.String, Schema.String)),
  analysis_target: Schema.optional(Schema.NonEmptyString),
  blended_sources: Schema.optional(Schema.Array(Schema.NonEmptyString)),
  explain_by: Schema.optional(Schema.Array(Schema.Struct({
    alias: Schema.NonEmptyString, entity: Schema.NonEmptyString, name: Schema.NonEmptyString,
  }))),
  format_string: Schema.optional(Schema.NullOr(Schema.String)),
  forecast: Schema.optional(Schema.NullOr(ForecastSpecSchema)),
  geometry: Schema.optional(Schema.Record(
    Schema.String,
    Schema.Union([Schema.Number, Schema.String]),
  )),
  kind: Schema.NonEmptyString,
  labels: Schema.optional(Schema.Record(Schema.String, Schema.String)),
  liveness_policy: Schema.optional(Schema.Literals([
    'requires_marks',
    'allows_empty_state',
    'decorative',
  ])),
  name: Schema.NonEmptyString,
  page: Schema.optional(Schema.String),
  parameter_domain: Schema.optional(Schema.Struct({
    options: Schema.optional(Schema.Array(Schema.Struct({ label: Schema.String, value: ParameterValueSchema }))),
    range: Schema.optional(Schema.Struct({
      max: Schema.optional(ParameterValueSchema),
      min: Schema.optional(ParameterValueSchema),
      step: Schema.optional(ParameterValueSchema),
    })),
  })),
  properties: Schema.optional(Schema.Struct({
    show_category_labels: Schema.optional(Schema.Boolean),
    show_data_labels: Schema.optional(Schema.Boolean),
  })),
  query: Schema.optional(Schema.NullOr(Schema.Record(Schema.String, Schema.Unknown))),
  role_formats: Schema.optional(Schema.Record(Schema.String, Schema.String)),
  role_labels: Schema.optional(Schema.Record(Schema.String, Schema.String)),
  selection_mode: Schema.optional(Schema.Literals(['single', 'multi', 'range', 'literal_list'])),
  connect_by: Schema.optional(Schema.String),
  horizontal: Schema.optional(Schema.Boolean),
  role_aggregations: Schema.optional(Schema.Record(Schema.String, Schema.String)),
  second_axis: Schema.optional(Schema.NullOr(Schema.Struct({
    end: Schema.optional(Schema.NullOr(Schema.Finite)),
    show: Schema.optional(Schema.NullOr(Schema.Boolean)),
    start: Schema.optional(Schema.NullOr(Schema.Finite)),
  }))),
  slicer_style: Schema.optional(Schema.Literals(['buttons', 'dropdown', 'list', 'range'])),
  stacked: Schema.optional(Schema.Boolean),
  title: Schema.optional(Schema.String),
});
const InteractionSpecSchema = Schema.Struct({
  data_role: Schema.optional(Schema.String),
  kind: Schema.NonEmptyString,
  name: Schema.NonEmptyString,
  source: Schema.NonEmptyString,
  target: Schema.NonEmptyString,
  values: Schema.optional(Schema.Array(Schema.Unknown)),
});
const AuthoredBookmarkSchema = Schema.Struct({
  active_drills: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
  active_filters: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
  active_selections: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
  analysis: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
  description: Schema.optional(Schema.String),
  id: Schema.NonEmptyString,
  map_views: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
  name: Schema.NonEmptyString,
  navigator_mark_selections: Schema.optional(Schema.Record(Schema.String, Schema.Struct({
    fieldRef: Schema.NonEmptyString,
    value: Schema.Union([Schema.String, Schema.Finite]),
  }))),
  navigator_selections: Schema.optional(Schema.Record(Schema.String, Schema.String)),
  parameter_states: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
  slicer_values: Schema.optional(Schema.Record(Schema.String, Schema.String)),
  target_page_id: Schema.NonEmptyString,
});
const RemoteBookmarkSchema = Schema.Struct({
  created_at: Schema.NonEmptyString,
  description: Schema.NullOr(Schema.String),
  id: Schema.NonEmptyString,
  is_owner: Schema.Boolean,
  name: Schema.NonEmptyString,
  owner_principal_id: Schema.NonEmptyString,
  project_id: Schema.NonEmptyString,
  shared_with: Schema.Array(Schema.String),
  state: Schema.Record(Schema.String, Schema.Unknown),
  updated_at: Schema.NonEmptyString,
  version_id: Schema.NonEmptyString,
  visibility: Schema.Literals(['private', 'shared', 'version']),
});
const RemoteBookmarkListSchema = Schema.Struct({
  items: Schema.Array(RemoteBookmarkSchema),
});
const RemoteBookmarkDeleteSchema = Schema.Struct({
  deleted: Schema.Boolean,
  id: Schema.NonEmptyString,
});
export type RemoteBookmark = Schema.Schema.Type<typeof RemoteBookmarkSchema>;
const decodeRemoteBookmark = Schema.decodeUnknownEffect(RemoteBookmarkSchema);
const decodeRemoteBookmarkList = Schema.decodeUnknownEffect(RemoteBookmarkListSchema);
const decodeRemoteBookmarkDelete = Schema.decodeUnknownEffect(RemoteBookmarkDeleteSchema);

const RuntimePayloadSchema = Schema.Struct({
  materialization_token: Schema.optional(Schema.NonEmptyString),
  page_id: Schema.optional(Schema.NonEmptyString),
  plan: Schema.Struct({
    schema_version: Schema.Literals([RENDER_PLAN_SCHEMA_VERSION]),
    visuals: Schema.Array(VisualSpecSchema),
    interactions: Schema.optional(Schema.Array(InteractionSpecSchema)),
    bookmarks: Schema.optional(Schema.Array(AuthoredBookmarkSchema)),
    description: Schema.optional(Schema.String),
    metadata: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
  }),
  results: Schema.Struct({
    schema_version: Schema.Literals([RUNTIME_RESULTS_SCHEMA_VERSION]),
    visuals: Schema.Record(Schema.String, QueryResultsSchema),
    forecast_models: Schema.optional(Schema.Record(
      Schema.String,
      Schema.Record(Schema.String, Schema.Unknown),
    )),
    row_limited: Schema.optional(Schema.Array(Schema.String)),
  }),
});
export type RuntimePayload = Schema.Schema.Type<typeof RuntimePayloadSchema>;
const decodeRuntimePayload = Schema.decodeUnknownEffect(RuntimePayloadSchema);
const decodePageResults = Schema.decodeUnknownEffect(Schema.Struct({
  materialization_token: RuntimePayloadSchema.fields.materialization_token,
  page_id: RuntimePayloadSchema.fields.page_id,
  results: RuntimePayloadSchema.fields.results,
}));

function endpointEffect(options: FetchRuntimeOptions) {
  if (options.endpoint) {return Effect.succeed(options.endpoint);}
  if (options.versionId) {return Effect.succeed(runtimeEndpointFor(options.versionId, options.baseUrl));}
  return Effect.fail(new RuntimeClientError({
    code: 'config',
    message: 'runtime client requires either an endpoint URL or a versionId',
  }));
}

function endpointForPage(endpoint: string, page: RuntimePageSelection | undefined, resultsOnly: boolean): string {
  if (!page) {return endpoint;}
  const hashIndex = endpoint.indexOf('#');
  const fragment = hashIndex === -1 ? '' : endpoint.slice(hashIndex);
  const address = hashIndex === -1 ? endpoint : endpoint.slice(0, hashIndex);
  const queryIndex = address.indexOf('?');
  const path = queryIndex === -1 ? address : address.slice(0, queryIndex);
  const params = new URLSearchParams(queryIndex === -1 ? '' : address.slice(queryIndex + 1));
  params.delete('page');
  params.delete('first_page');
  params.delete('materialization_token');
  params.delete('results_only');
  if (page === 'first') {params.set('first_page', 'true');}
  else {
    params.set('page', page.id);
    if (page.materializationToken) {params.set('materialization_token', page.materializationToken);}
    if (resultsOnly) {params.set('results_only', 'true');}
  }
  return `${path}?${params}${fragment}`;
}

function runtimeErrorFromHttp(error: HttpRequestError): RuntimeClientError {
  if (error.kind === 'config' || error.kind === 'network' || error.kind === 'aborted' || error.kind === 'response') {
    return new RuntimeClientError({
      cause: error.cause,
      code: error.kind,
      endpoint: error.endpoint,
      message: error.message,
    });
  }

  const status = error.status ?? 0;
  const code: RuntimeErrorCode = status === 401 || status === 403
    ? 'auth'
    : status === 404
      ? 'not_found'
      : status === 412
        ? 'materialization_changed'
      : status === 409 && error.errorCode === 'RUNTIME_NOT_MATERIALIZED'
        ? 'not_materialized'
      : status >= 500
        ? 'server'
        : 'client';
  return new RuntimeClientError({
    code,
    endpoint: error.endpoint,
    message: error.message,
    status,
  });
}

export const fetchRuntimeEffect = Effect.fn('DataViz.fetchRuntime')((options: FetchRuntimeOptions) =>
  Effect.gen(function* runFetchRuntime() {
    const page = options.page === 'first' ? undefined : options.page;
    const expectedToken = page?.materializationToken;
    const knownPlan = expectedToken ? page?.knownPlan : undefined;
    const endpoint = endpointForPage(yield* endpointEffect(options), options.page, !!knownPlan);
    const headers = {
      Accept: 'application/json',
      ...options.headers,
      ...(options.authToken && { Authorization: `Bearer ${options.authToken}` }),
    };

    const body = yield* requestJsonEffect({
      endpoint,
      trustedApiBaseUrl: options.trustedApiBaseUrl ?? options.baseUrl,
      fetchImpl: options.fetchImpl,
      headers,
      method: 'GET',
      signal: options.signal,
    }).pipe(Effect.mapError(runtimeErrorFromHttp));

    const decoded = knownPlan && typeof body === 'object' && body !== null && !('plan' in body)
      ? decodePageResults(body).pipe(Effect.map((data) => ({ ...data, plan: knownPlan })))
      : decodeRuntimePayload(body);
    const runtime = yield* decoded.pipe(
      Effect.mapError((cause) => new RuntimeClientError({
        cause,
        code: 'response',
        endpoint,
        message: `invalid runtime payload: ${cause.message}`,
      })),
    );
    const expectedPage = options.page === 'first'
      ? runtime.plan.visuals[0] && (runtime.plan.visuals[0].page || 'Overview')
      : options.page?.id;
    if (expectedToken && runtime.materialization_token !== expectedToken) {
      return yield* new RuntimeClientError({
        code: 'materialization_changed', endpoint, message: 'runtime materialization changed',
      });
    }
    if (options.page && (options.page !== 'first' || runtime.page_id !== undefined)
      && (runtime.page_id !== expectedPage || !runtime.materialization_token)) {
      return yield* new RuntimeClientError({
        code: 'response', endpoint, message: 'runtime response is for a different page',
      });
    }
    return runtime;
  }),
);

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

export function fetchRuntime(options: FetchRuntimeOptions): Promise<RuntimePayload> {
  return Effect.runPromise(fetchRuntimeEffect(options));
}

export interface BookmarkClientOptions {
  readonly runtimeEndpoint: string;
  readonly baseUrl?: string;
  readonly trustedApiBaseUrl?: string;
  readonly authToken?: string;
  readonly fetchImpl?: RuntimeFetch;
  readonly headers?: Record<string, string>;
  readonly signal?: AbortSignal;
}

export interface CreateRemoteBookmarkInput {
  readonly name: string;
  readonly description?: string | null;
  readonly visibility?: 'private' | 'shared' | 'version';
  readonly shared_with?: readonly string[];
  readonly state: RemoteBookmarkStatePayload;
}

export interface ShareRemoteBookmarkInput {
  readonly visibility: 'private' | 'shared' | 'version';
  readonly shared_with?: readonly string[];
}

function bookmarkHeaders(options: BookmarkClientOptions, jsonBody = false) {
  return {
    Accept: 'application/json',
    ...(jsonBody && { 'Content-Type': 'application/json' }),
    ...options.headers,
    ...(options.authToken && { Authorization: `Bearer ${options.authToken}` }),
  };
}

function requireBookmarksEndpoint(options: BookmarkClientOptions): Effect.Effect<string, RuntimeClientError> {
  if (!isVersionRuntimeEndpoint(options.runtimeEndpoint)) {
    return Effect.fail(new RuntimeClientError({
      code: 'config',
      endpoint: options.runtimeEndpoint,
      message: 'remote bookmarks require a version runtime endpoint',
    }));
  }
  return Effect.succeed(bookmarksEndpointForRuntime(options.runtimeEndpoint));
}

export const listRemoteBookmarksEffect = Effect.fn('DataViz.listRemoteBookmarks')(
  (options: BookmarkClientOptions) =>
    Effect.gen(function* runListBookmarks() {
      const endpoint = yield* requireBookmarksEndpoint(options);
      const body = yield* requestJsonEffect({
        endpoint,
        fetchImpl: options.fetchImpl,
        headers: bookmarkHeaders(options),
        method: 'GET',
        signal: options.signal,
        trustedApiBaseUrl: options.trustedApiBaseUrl ?? options.baseUrl,
      }).pipe(Effect.mapError(runtimeErrorFromHttp));
      const decoded = yield* decodeRemoteBookmarkList(body).pipe(
        Effect.mapError((cause) => new RuntimeClientError({
          cause,
          code: 'response',
          endpoint,
          message: `invalid bookmarks payload: ${cause.message}`,
        })),
      );
      return decoded.items;
    }),
);

export function listRemoteBookmarks(options: BookmarkClientOptions): Promise<readonly RemoteBookmark[]> {
  return Effect.runPromise(listRemoteBookmarksEffect(options));
}

export const createRemoteBookmarkEffect = Effect.fn('DataViz.createRemoteBookmark')(
  (options: BookmarkClientOptions, input: CreateRemoteBookmarkInput) =>
    Effect.gen(function* runCreateBookmark() {
      const endpoint = yield* requireBookmarksEndpoint(options);
      const body = yield* requestJsonEffect({
        body: JSON.stringify({
          description: input.description ?? null,
          name: input.name,
          shared_with: [...(input.shared_with ?? [])],
          state: input.state,
          visibility: input.visibility ?? 'private',
        }),
        endpoint,
        fetchImpl: options.fetchImpl,
        headers: bookmarkHeaders(options, true),
        method: 'POST',
        signal: options.signal,
        trustedApiBaseUrl: options.trustedApiBaseUrl ?? options.baseUrl,
      }).pipe(Effect.mapError(runtimeErrorFromHttp));
      return yield* decodeRemoteBookmark(body).pipe(
        Effect.mapError((cause) => new RuntimeClientError({
          cause,
          code: 'response',
          endpoint,
          message: `invalid bookmark response: ${cause.message}`,
        })),
      );
    }),
);

export function createRemoteBookmark(
  options: BookmarkClientOptions,
  input: CreateRemoteBookmarkInput,
): Promise<RemoteBookmark> {
  return Effect.runPromise(createRemoteBookmarkEffect(options, input));
}

export const shareRemoteBookmarkEffect = Effect.fn('DataViz.shareRemoteBookmark')(
  (options: BookmarkClientOptions, bookmarkId: string, input: ShareRemoteBookmarkInput) =>
    Effect.gen(function* runShareBookmark() {
      const base = yield* requireBookmarksEndpoint(options);
      const endpoint = `${base}/${encodeURIComponent(bookmarkId)}/share`;
      const body = yield* requestJsonEffect({
        body: JSON.stringify({
          shared_with: [...(input.shared_with ?? [])],
          visibility: input.visibility,
        }),
        endpoint,
        fetchImpl: options.fetchImpl,
        headers: bookmarkHeaders(options, true),
        method: 'POST',
        signal: options.signal,
        trustedApiBaseUrl: options.trustedApiBaseUrl ?? options.baseUrl,
      }).pipe(Effect.mapError(runtimeErrorFromHttp));
      return yield* decodeRemoteBookmark(body).pipe(
        Effect.mapError((cause) => new RuntimeClientError({
          cause,
          code: 'response',
          endpoint,
          message: `invalid bookmark share response: ${cause.message}`,
        })),
      );
    }),
);

export function shareRemoteBookmark(
  options: BookmarkClientOptions,
  bookmarkId: string,
  input: ShareRemoteBookmarkInput,
): Promise<RemoteBookmark> {
  return Effect.runPromise(shareRemoteBookmarkEffect(options, bookmarkId, input));
}

export const deleteRemoteBookmarkEffect = Effect.fn('DataViz.deleteRemoteBookmark')(
  (options: BookmarkClientOptions, bookmarkId: string) =>
    Effect.gen(function* runDeleteBookmark() {
      const base = yield* requireBookmarksEndpoint(options);
      const endpoint = `${base}/${encodeURIComponent(bookmarkId)}`;
      const body = yield* requestJsonEffect({
        endpoint,
        fetchImpl: options.fetchImpl,
        headers: bookmarkHeaders(options),
        method: 'DELETE',
        signal: options.signal,
        trustedApiBaseUrl: options.trustedApiBaseUrl ?? options.baseUrl,
      }).pipe(Effect.mapError(runtimeErrorFromHttp));
      return yield* decodeRemoteBookmarkDelete(body).pipe(
        Effect.mapError((cause) => new RuntimeClientError({
          cause,
          code: 'response',
          endpoint,
          message: `invalid bookmark delete response: ${cause.message}`,
        })),
      );
    }),
);

export function deleteRemoteBookmark(
  options: BookmarkClientOptions,
  bookmarkId: string,
): Promise<{ readonly deleted: boolean; readonly id: string }> {
  return Effect.runPromise(deleteRemoteBookmarkEffect(options, bookmarkId));
}

export interface RuntimeClientConfig {
  readonly baseUrl?: string;
  readonly authToken?: string;
  readonly fetchImpl?: RuntimeFetch;
  readonly headers?: Record<string, string>;
}

export interface GetRuntimeOptions {
  readonly signal?: AbortSignal;
  readonly endpoint?: string;
  readonly authToken?: string;
  readonly page?: RuntimePageSelection;
}

export class RuntimeClient {
  private readonly config: RuntimeClientConfig;

  constructor(config: RuntimeClientConfig = {}) {
    this.config = config;
  }

  getRuntime(versionId: string, options: GetRuntimeOptions = {}): Promise<RuntimePayload> {
    return fetchRuntime({
      authToken: options.authToken ?? this.config.authToken,
      baseUrl: this.config.baseUrl,
      endpoint: options.endpoint,
      fetchImpl: this.config.fetchImpl,
      headers: this.config.headers,
      page: options.page,
      signal: options.signal,
      versionId,
    });
  }
}

export function isRuntimeAbortedError(error: unknown): boolean {
  return error instanceof RuntimeClientError && error.code === 'aborted';
}

export function describeRuntimeError(error: unknown): string {
  if (error instanceof RuntimeClientError) {
    switch (error.code) {
      case 'aborted': {
        return '';
      }
      case 'auth': {
        return tr('Inicia sesión de nuevo o solicita acceso a este informe.', 'Sign in again or ask for access to this report.');
      }
      case 'not_found': {
        return tr('No se encontró la versión solicitada.', 'The requested version was not found.');
      }
      case 'client':
      case 'config':
      case 'network':
      case 'response':
      case 'server': {
        return tr('El servicio de datos no está disponible. Inténtalo de nuevo más tarde.', 'The data service is unavailable. Try again later.');
      }
      case 'materialization_changed': {
        return tr('El informe se actualizó.', 'The report was updated.');
      }
      case 'not_materialized': {
        return tr('Esta versión todavía no tiene datos.', 'This version has no data yet.');
      }
      default: {
        return error.message;
      }
    }
  }
  return error instanceof Error ? error.message : String(error);
}
