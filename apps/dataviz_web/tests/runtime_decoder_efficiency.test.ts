import { expect, test } from 'vitest';
import * as Effect from 'effect/Effect';
import * as Schema from 'effect/Schema';

import { fetchRuntime, RuntimeClientError } from '../src/runtime/client';
import { HttpRequestError } from '../src/runtime/http';
import { decodeQueryBatch } from '../src/runtime/queryRuntime';
import { QueryRefreshError } from '../src/runtime/query';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../src/runtime/types';

test.each([399, 400, 400.5, 599, 600])('checks integer query failure status %s', async (status) => {
  const batch = { results: [{ error: 'UNAVAILABLE', status }] };
  const decoded = await Effect.runPromise(Effect.result(decodeQueryBatch(batch)));
  expect(decoded._tag).toBe(status === 400 || status === 599 ? 'Success' : 'Failure');
});

class PreviousRuntimeError extends Schema.TaggedError<PreviousRuntimeError>()('RuntimeClientError', {
  cause: Schema.optional(Schema.Defect()),
  code: Schema.Literals(['config', 'network', 'aborted', 'auth', 'not_found', 'server', 'client', 'response']),
  endpoint: Schema.optional(Schema.String),
  message: Schema.String,
  status: Schema.optional(Schema.Number),
}) {}

class PreviousHttpError extends Schema.TaggedError<PreviousHttpError>()('HttpRequestError', {
  cause: Schema.optional(Schema.Defect()),
  endpoint: Schema.String,
  kind: Schema.Literals(['config', 'network', 'aborted', 'http', 'response']),
  message: Schema.String,
  status: Schema.optional(Schema.Number),
}) {}

class PreviousQueryError extends Schema.TaggedError<PreviousQueryError>()('QueryRefreshError', {
  cause: Schema.optional(Schema.Defect()),
  message: Schema.String,
}) {}

test.each([undefined, null, false, new Error('transport failure')])('preserves operational error identity, serialization and Effect failures (cause: %s)', async (cause) => {
  const message = 'request failed';
  const pairs = [
    [new RuntimeClientError({ cause, code: 'server', endpoint: '/runtime', message, status: 503 }),
      new PreviousRuntimeError({ cause, code: 'server', endpoint: '/runtime', message, status: 503 })],
    [new HttpRequestError({ cause, endpoint: '/query', kind: 'http', message, status: 429 }),
      new PreviousHttpError({ cause, endpoint: '/query', kind: 'http', message, status: 429 })],
    [new QueryRefreshError({ cause, message }), new PreviousQueryError({ cause, message })],
  ];
  for (const [error, previous] of pairs) {
    expect(error).toBeInstanceOf(Error);
    expect(error.name).toBe(previous.name);
    expect(error.message).toBe(previous.message);
    expect(error.cause).toBe(previous.cause);
    expect({ ...error }).toEqual({ ...previous });
    expect(error.toJSON()).toEqual(previous.toJSON());
    await expect(Effect.runPromise(Effect.flip(error))).resolves.toBe(error);
  }
});

function decode(visual: object, results: object = {}, plan: object = {}) {
  return fetchRuntime({
    endpoint: '/runtime',
    fetchImpl: async () => ({
      json: async () => ({
        ignored: 'envelope',
        plan: {
          schema_version: RENDER_PLAN_SCHEMA_VERSION,
          visuals: [{ kind: 'bar', name: 'sales', ...visual }],
          ...plan,
        },
        results: { ignored: 'results', schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: { sales: results } },
      }),
      ok: true,
      status: 200,
      statusText: '',
    }),
  });
}

test('decodes matrix placement and rejects unsafe cell colors and arbitrary objects', async () => {
  const totals = { columns: [0], row_position: 'top', rows: [0, 1] };
  const bars = { negative: '#bb1100', positive: '#11aaff' };
  const cell_formats = { 'measure:Units': { bars } };
  const { plan } = await decode({ cell_formats, kind: 'matrix', totals });
  expect(plan.visuals[0]).toMatchObject({ cell_formats, totals });
  await expect(decode({ totals: { ...totals, row_position: 'left' } })).rejects.toMatchObject({ code: 'response' });
  for (const invalid of [{ positive: 'url(bad)' }, { ...bars, extra: {} }, { ...bars, reverse: 1 }]) {
    await expect(decode({ cell_formats: { 'measure:Units': { bars: invalid } } })).rejects.toMatchObject({ code: 'response' });
  }
});

test('accepts results without a plan only for the requested page and pinned revision', async () => {
  const { plan, results } = await decode({});
  const materializationToken = 'a'.repeat(64);
  const page = { id: 'Detail', materializationToken, knownPlan: plan };
  const body = { page_id: page.id, materialization_token: materializationToken, results };
  const response = (value: unknown) => ({ json: async () => value, ok: true, status: 200, statusText: '' });
  const options = {
    endpoint: '/runtime?results_only=true&first_page=true#report',
    fetchImpl: async () => response(body),
  };
  const next = await fetchRuntime({ ...options, page });
  expect(next.plan).toBe(plan);
  expect(next.results).toEqual(results);
  await expect(fetchRuntime({ ...options, page: 'first' })).rejects.toMatchObject({
    code: 'response', endpoint: '/runtime?first_page=true#report',
  });
  await expect(fetchRuntime({ ...options, page: { id: page.id, materializationToken } })).rejects.toMatchObject({
    code: 'response', endpoint: `/runtime?page=Detail&materialization_token=${materializationToken}#report`,
  });
  await expect(fetchRuntime({ ...options, page: { id: page.id, knownPlan: plan } })).rejects.toMatchObject({
    code: 'response', endpoint: '/runtime?page=Detail#report',
  });
  await expect(fetchRuntime({ ...options, page: { ...page, id: 'Other' } })).rejects.toMatchObject({ code: 'response' });
  await expect(fetchRuntime({ ...options, page: { ...page, materializationToken: 'b'.repeat(64) } }))
    .rejects.toMatchObject({ code: 'materialization_changed' });
  for (const invalid of [{ ...body, results: {} }, { ...body, plan: null }, { ...body, page_id: undefined }]) {
    await expect(fetchRuntime({ ...options, page, fetchImpl: async () => response(invalid) }))
      .rejects.toMatchObject({ code: 'response' });
  }
});

test('strips undeclared structured fields while retaining opaque analytical metadata', async () => {
  const query = { dimensions: ['Region'], extension: { filter: { values: [true, null, 1.5] } } };
  const metadata = { lineage: { version: 'v1' }, extensions: ['public', { owner: 'synthetic' }] };
  const payload = await decode({
    ignored: 'visual',
    format_string: '$#,##0.00',
    properties: { ignored: 'properties', show_category_labels: false, show_data_labels: true },
    query,
  }, { values: [true, false, null, 'region', -1.25] }, { ignored: 'plan', metadata });

  expect(payload).not.toHaveProperty('ignored');
  expect(payload.plan).not.toHaveProperty('ignored');
  expect(payload.results).not.toHaveProperty('ignored');
  expect(payload.plan.visuals[0]).toEqual({
    format_string: '$#,##0.00',
    kind: 'bar',
    name: 'sales',
    properties: { show_category_labels: false, show_data_labels: true },
    query,
  });
  expect(payload.plan.metadata).toEqual(metadata);
});

test('retains explicit optional undefined values and nullable rendering metadata', async () => {
  const payload = await decode({
    custom_spec: null,
    data_roles: undefined,
    forecast: null,
    format_string: null,
    properties: { show_data_labels: undefined },
    query: null,
  });
  expect(payload.plan.visuals[0]).toEqual({
    custom_spec: null,
    data_roles: undefined,
    forecast: null,
    format_string: null,
    kind: 'bar',
    name: 'sales',
    properties: { show_data_labels: undefined },
    query: null,
  });
});

test('preserves the existing geometry and open visual-kind contracts', async () => {
  const geometry = { height: Number.POSITIVE_INFINITY, width: Number.NaN, x: -12.5, y: '25%' };
  const payload = await decode({ geometry, kind: 'future_visual', name: ' ' });
  expect(payload.plan.visuals[0]).toEqual({ geometry, kind: 'future_visual', name: ' ' });
});

test('retains valid custom specs without injecting parser defaults', async () => {
  const custom_spec = {
    layers: [{ mark: 'bar', x_role: 'x_axis', y_role: 'y_axis' }],
    max_data_points: 10,
    schema_version: '1.0.0',
  };
  const payload = await decode({ custom_spec, kind: 'custom_visual' });
  expect(payload.plan.visuals[0].custom_spec).toEqual(custom_spec);
});

test.each([
  { values: [] },
  { values: [null, true, 'region', -1.25, 1e100] },
  { values: [{ Region: 'West', Sales: -1.25, Active: true, Missing: null }] },
])('preserves supported empty, scalar-column and row result arrays: %j', async ({ values }) => {
  const payload = await decode({}, { values });
  expect(payload.results.visuals.sales.values).toEqual(values);
});

test.each([
  { values: { Sales: 1 } },
  { values: [[1]] },
  { values: [{ Sales: [1] }] },
  { values: [1, { Sales: 1 }] },
  { values: [undefined] },
  { values: [Number.NaN] },
  { values: [{ Sales: Number.NaN }] },
])('rejects malformed query result shapes: %j', async ({ values }) => {
  await expect(decode({}, { values })).rejects.toBeInstanceOf(RuntimeClientError);
});
