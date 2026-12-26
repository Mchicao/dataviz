import { Effect, Schema } from 'effect';

import { HttpRequestError, requestJsonEffect } from '../runtime/http';
import type { RuntimeFetch } from '../runtime/http';

const Scalar = Schema.Union([Schema.String, Schema.Finite, Schema.Boolean, Schema.Null]);
const validTime = (value: string) => /(?:Z|[+-]\d{2}:\d{2})$/.test(value) && Number.isFinite(Date.parse(value));
const Evidence = Schema.Struct({
  evidence_id: Schema.NonEmptyString,
  source_ref: Schema.NonEmptyString,
  observed_at: Schema.String,
  content_hash: Schema.String,
  query_ref: Schema.NullOr(Schema.String),
});
const AnalysisSnapshotSchema = Schema.Struct({
  schema_version: Schema.Literal('1.0.0'),
  snapshot_id: Schema.NonEmptyString,
  tenant_id: Schema.NonEmptyString,
  project_id: Schema.NonEmptyString,
  query_hash: Schema.String,
  version_ref: Schema.NonEmptyString,
  created_at: Schema.String,
  expires_at: Schema.String,
  source_refs: Schema.Array(Schema.NonEmptyString),
  policy_ref: Schema.NonEmptyString,
  columns: Schema.Array(Schema.NonEmptyString),
  rows: Schema.Array(Schema.Record(Schema.String, Scalar)),
  evidence: Schema.Array(Evidence),
  freshness: Schema.Literals(['fresh', 'stale', 'unknown']),
  lineage_refs: Schema.Array(Schema.String),
  policy_decisions: Schema.Array(Schema.String),
});
export type AnalysisSnapshot = Schema.Schema.Type<typeof AnalysisSnapshotSchema>;

const ProposalCostSchema = Schema.Struct({
  level: Schema.Literals(['normal', 'high']),
  basis: Schema.optional(Schema.String), requires_user_confirmation: Schema.optional(Schema.Boolean),
  budgets: Schema.optional(Schema.Record(Schema.String, Schema.Finite)), totals: Schema.optional(Schema.Record(Schema.String, Schema.Finite)),
  visuals: Schema.optional(Schema.Array(Schema.Unknown)), warnings: Schema.optional(Schema.Array(Schema.String)),
});
const sameProposalCost = Schema.toEquivalence(ProposalCostSchema);
const PresentationOperationSchema = Schema.Struct({
  kind: Schema.Literals(['add', 'update', 'remove']), target: Schema.Literals(['page', 'visual']),
  name: Schema.NonEmptyString, page_id: Schema.NullOr(Schema.String), payload: Schema.NullOr(Schema.Record(Schema.String, Schema.Unknown)),
});
const DashboardProposalSchema = Schema.Struct({
  snapshot_id: Schema.NonEmptyString,
  preview: Schema.Struct({ project_id: Schema.NonEmptyString, base_version: Schema.Finite, base_checksum: Schema.String, candidate_checksum: Schema.String, semantic_diff: Schema.Unknown, presentation_operations: Schema.Array(PresentationOperationSchema), interaction_operations: Schema.Array(Schema.Unknown), cost_report: ProposalCostSchema }),
  proposal: Schema.Struct({ proposal_id: Schema.NonEmptyString, project_id: Schema.NonEmptyString, status: Schema.Literals(['pending', 'approved', 'rejected']), proposal_sha256: Schema.String, base_checksum: Schema.String, message: Schema.String, persisted: Schema.Boolean, cost_report: ProposalCostSchema, origin: Schema.optional(Schema.String) }),
});
export type DashboardProposal = Schema.Schema.Type<typeof DashboardProposalSchema>;
const AgentAnswerSchema = Schema.Struct({
  answer: Schema.String,
  citations: Schema.Array(Schema.String),
  snapshots: Schema.Array(AnalysisSnapshotSchema),
  knowledge: Schema.Array(Schema.Struct({ reference: Schema.String, payload: Schema.Unknown })),
  steps: Schema.Finite,
  provider: Schema.String,
  dashboard_proposals: Schema.optional(Schema.Array(DashboardProposalSchema)),
});
export type AgentAnswer = Schema.Schema.Type<typeof AgentAnswerSchema>;

const KnowledgeSearchSchema = Schema.Struct({
  schema_version: Schema.Literal('1.0.0'),
  as_of: Schema.String,
  project_id: Schema.NonEmptyString,
  items: Schema.Array(Schema.Struct({
    id: Schema.NonEmptyString,
    source_id: Schema.NonEmptyString,
    title: Schema.String,
    text: Schema.String,
    source_url: Schema.NullOr(Schema.String),
    updated_at: Schema.NullOr(Schema.String),
    observed_at: Schema.String,
    kind: Schema.String,
  })),
  truncated: Schema.Boolean,
});
export type KnowledgeSearch = Schema.Schema.Type<typeof KnowledgeSearchSchema>;

export interface AnalysisConnection {
  readonly projectId: string;
  readonly authToken?: string;
  readonly baseUrl?: string;
  readonly versionId?: string;
  readonly fetchImpl?: RuntimeFetch;
}
interface FieldExpression { readonly kind: 'field_ref'; readonly name: string }
export type Aggregation = 'none' | 'sum' | 'avg' | 'count' | 'min' | 'max';
interface AggregateExpression { readonly kind: 'agg'; readonly name: Exclude<Aggregation, 'none'>; readonly children: readonly [FieldExpression] }
export interface AnalysisQuery {
  readonly from_datasource: string;
  readonly select: readonly { readonly expression: FieldExpression | AggregateExpression; readonly alias: string }[];
  readonly group_by: readonly FieldExpression[];
  readonly filters: readonly { readonly op: 'eq'; readonly expression: FieldExpression; readonly values: readonly [string] }[];
  readonly limit: number;
}

export function buildAnalysisQuery(values: { source: string; field: string; aggregation: Aggregation; group: string; filterField: string; filterValue: string }): AnalysisQuery {
  const source = values.source.trim();
  const field = values.field.trim();
  if (!source || !field) {throw new Error('Indica una fuente y un campo.');}
  if (Boolean(values.filterField.trim()) !== Boolean(values.filterValue.trim())) {throw new Error('Completa el campo y el valor del filtro.');}
  const expression: FieldExpression = { kind: 'field_ref', name: field };
  const group = values.group.trim();
  const grouping: FieldExpression[] = group ? [{ kind: 'field_ref', name: group }] : [];
  return {
    from_datasource: source,
    select: [
      ...(values.aggregation === 'none' ? [] : grouping.map((item) => ({ expression: item, alias: item.name }))),
      { expression: values.aggregation === 'none' ? expression : { kind: 'agg', name: values.aggregation, children: [expression] }, alias: field },
    ],
    group_by: values.aggregation === 'none' ? [] : grouping,
    filters: values.filterField.trim() ? [{ op: 'eq', expression: { kind: 'field_ref', name: values.filterField.trim() }, values: [values.filterValue] }] : [],
    limit: 100,
  };
}

export function projectEndpoint(connection: AnalysisConnection): string {
  if (!connection.projectId.trim() || !connection.authToken?.trim()) {throw new Error('El host debe proporcionar un proyecto y una sesión autenticada.');}
  const base = (connection.baseUrl ?? '').replace(/\/+$/, '');
  if (base) {
    const url = new URL(base, 'https://dataviz.invalid');
    if (!['http:', 'https:'].includes(url.protocol) || url.username || url.password || url.search || url.hash) {throw new Error('La dirección del servicio no es válida.');}
  }
  return `${base}/api/projects/${encodeURIComponent(connection.projectId)}`;
}

export async function requestProjectJson<T>(connection: AnalysisConnection, suffix: string, schema: Schema.Codec<T, unknown>, body?: object, signal?: AbortSignal): Promise<T> {
  const endpoint = `${projectEndpoint(connection)}${suffix}`;
  return Effect.runPromise(requestJsonEffect({
    endpoint,
    trustedApiBaseUrl: connection.baseUrl,
    method: body ? 'POST' : 'GET',
    headers: { Accept: 'application/json', Authorization: `Bearer ${connection.authToken}`, ...(body ? { 'Content-Type': 'application/json' } : {}) },
    body: body ? JSON.stringify(body) : undefined,
    signal,
    fetchImpl: connection.fetchImpl,
  }).pipe(Effect.flatMap((body) => Schema.decodeUnknownEffect(schema)(body).pipe(
    Effect.mapError((cause) => new HttpRequestError({ endpoint, kind: 'response', cause, message: 'La respuesta del servicio no cumple el contrato de análisis.' })),
  ))));
}

function checkedSnapshot(snapshot: AnalysisSnapshot, connection: AnalysisConnection): AnalysisSnapshot {
  const validHash = (value: string) => /^[0-9a-f]{64}$/.test(value);
  const columns = new Set(snapshot.columns);
  if (snapshot.project_id !== connection.projectId) {
    throw new Error('El resultado pertenece a otro proyecto. Recarga el análisis.');
  }
  if (connection.versionId && snapshot.version_ref !== connection.versionId) {
    throw new Error(`La versión ${connection.versionId} ya no es la actual del proyecto (vigente: ${snapshot.version_ref}). Recarga para analizar sobre la versión vigente.`);
  }
  if (!validHash(snapshot.query_hash) || !validTime(snapshot.created_at) || !validTime(snapshot.expires_at)
    || Date.parse(snapshot.expires_at) <= Date.parse(snapshot.created_at)
    || snapshot.source_refs.length === 0 || snapshot.evidence.length === 0 || columns.size !== snapshot.columns.length
    || snapshot.rows.length > 10000
    || snapshot.rows.some((row) => Object.keys(row).length !== columns.size || Object.keys(row).some((key) => !columns.has(key)) || Object.values(row).some((value) => typeof value === 'number' && !Number.isFinite(value)))
    || snapshot.evidence.some((item) => !snapshot.source_refs.includes(item.source_ref) || !validHash(item.content_hash) || !validTime(item.observed_at) || Date.parse(item.observed_at) > Date.parse(snapshot.created_at))) {
    throw new Error('El resultado no cumple el contrato de análisis: hash, vigencia o evidencias inválidas.');
  }
  return snapshot;
}

export async function openAnalysis(connection: AnalysisConnection, id: string, signal?: AbortSignal): Promise<AnalysisSnapshot> {
  const ref = id.trim();
  if (!/^[a-zA-Z0-9_-]{1,128}$/.test(ref)) {throw new Error('Identificador de análisis inválido.');}
  const result = checkedSnapshot(await requestProjectJson(connection, `/analysis/${ref}`, AnalysisSnapshotSchema, undefined, signal), connection);
  if (result.snapshot_id !== ref) {throw new Error('El resultado no corresponde al análisis solicitado.');}
  return result;
}

export async function runAnalysis(connection: AnalysisConnection, query: AnalysisQuery, signal?: AbortSignal): Promise<AnalysisSnapshot> {
  return checkedSnapshot(await requestProjectJson(connection, '/analysis', AnalysisSnapshotSchema, { query, ...(connection.versionId ? { version_id: connection.versionId } : {}) }, signal), connection);
}

export async function askAnalysis(connection: AnalysisConnection, question: string, signal?: AbortSignal): Promise<AgentAnswer> {
  const answer = await requestProjectJson(connection, '/agent/analysis', AgentAnswerSchema, { question: question.trim(), ...(connection.versionId ? { version_id: connection.versionId } : {}) }, signal);
  answer.snapshots.forEach((snapshot) => checkedSnapshot(snapshot, connection));
  const references = new Set([...answer.snapshots.flatMap((snapshot) => [snapshot.snapshot_id, ...snapshot.evidence.map((item) => item.evidence_id)]), ...answer.knowledge.map((item) => item.reference)]);
  if (answer.citations.some((citation) => !references.has(citation))) {throw new Error('La respuesta cita una evidencia que no está disponible.');}
  for (const item of answer.dashboard_proposals ?? []) {
    if (!answer.snapshots.some((snapshot) => snapshot.snapshot_id === item.snapshot_id) || item.preview.project_id !== connection.projectId || item.proposal.project_id !== connection.projectId || item.proposal.base_checksum !== item.preview.base_checksum || !item.proposal.persisted
      || [item.preview.base_checksum, item.preview.candidate_checksum, item.proposal.proposal_sha256].some((hash) => !/^[0-9a-f]{64}$/.test(hash))
      || !sameProposalCost(item.preview.cost_report, item.proposal.cost_report)) {throw new Error('La propuesta no corresponde al análisis o proyecto revisado.');}
  }
  return answer;
}

export async function searchKnowledge(connection: AnalysisConnection, text: string, signal?: AbortSignal): Promise<KnowledgeSearch> {
  const result = await requestProjectJson(connection, `/knowledge/search?q=${encodeURIComponent(text.trim())}`, KnowledgeSearchSchema, undefined, signal);
  if (result.project_id !== connection.projectId) {throw new Error('El conocimiento recibido pertenece a otro proyecto.');}
  if (!validTime(result.as_of) || result.items.some((item) => !validTime(item.observed_at) || (item.updated_at !== null && !validTime(item.updated_at)))) {
    throw new Error('Las fechas del conocimiento recibido no son válidas. Vuelve a buscar.');
  }
  return result;
}

export function describeAnalysisError(error: unknown): string {
  if (error instanceof HttpRequestError) {
    if (error.kind === 'aborted') {return 'Consulta cancelada.';}
    if (error.status === 401) {return 'La sesión ha vencido. Vuelve a autenticarte en el host.';}
    if (error.status === 403) {return 'Tu sesión no tiene acceso a estos datos.';}
    if (error.status === 429) {return 'Se alcanzó el límite de consultas. Inténtalo más tarde.';}
    if (error.status === 404) {return 'El proyecto o la versión no está disponible.';}
    return 'No se pudo consultar el servicio. Comprueba la conexión e inténtalo nuevamente.';
  }
  return error instanceof Error ? error.message : 'No se pudo completar la consulta.';
}
