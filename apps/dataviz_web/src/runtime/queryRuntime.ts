import * as Data from 'effect/Data';
import * as Schema from 'effect/Schema';

export { fn, mapError, result, runPromise, try as attempt } from 'effect/Effect';
export { requestJsonEffect } from './http';
export { queryBody, queryEndpointForRuntime, resultsFromDataset } from './queryBody';

const ScalarSchema = Schema.Union([Schema.String, Schema.Finite, Schema.Boolean, Schema.Null]);
const RowSchema = Schema.Record(Schema.String, ScalarSchema);
const QueryBatchSchema = Schema.Struct({
  results: Schema.Array(Schema.Union([
    Schema.Struct({
      dataset: Schema.Struct({ has_more: Schema.optionalKey(Schema.Boolean), rows: Schema.Array(RowSchema) }),
      error: Schema.optionalKey(Schema.Never),
      status: Schema.Literal(200),
    }),
    Schema.Struct({
      dataset: Schema.optionalKey(Schema.Never),
      error: Schema.NonEmptyString,
      status: Schema.Int.check(Schema.makeFilter((status) => status >= 400 && status <= 599)),
    }),
  ])),
});
export const decodeQueryBatch = Schema.decodeUnknownEffect(QueryBatchSchema);

export class QueryRefreshError extends Data.TaggedError('QueryRefreshError')<{
  readonly cause?: unknown;
  readonly message: string;
  readonly status?: number;
}> {}
