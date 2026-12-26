import { Schema } from 'effect';

import { projectEndpoint, requestProjectJson } from '../analysis/client';
import type { AnalysisConnection, AnalysisSnapshot } from '../analysis/client';
import { HttpRequestError } from '../runtime/http';
import type { RuntimeFetch } from '../runtime/http';
import { validateLegacyAuthTarget } from '../security/apiOrigin';

const SceneSchema = Schema.Struct({
  scene_id: Schema.NonEmptyString, kind: Schema.Literals(['metric', 'bar']), title: Schema.NonEmptyString,
  annotation: Schema.String, duration_seconds: Schema.Finite,
  binding: Schema.Struct({ row: Schema.Finite, column: Schema.NonEmptyString, evidence_id: Schema.NonEmptyString }),
  bar_maximum: Schema.NullOr(Schema.Finite),
});
const MotionSpecSchema = Schema.Struct({
  schema_version: Schema.Literal('1.0.0'), motion_id: Schema.NonEmptyString, snapshot_id: Schema.NonEmptyString,
  snapshot_hash: Schema.String, title: Schema.NonEmptyString, format: Schema.Literals(['landscape', 'portrait', 'square']),
  fps: Schema.Literals([24, 30, 60]), background: Schema.String, foreground: Schema.String, accent: Schema.String,
  scenes: Schema.Array(SceneSchema),
  audio: Schema.optional(Schema.NullOr(Schema.Struct({ asset_id: Schema.NonEmptyString, sha256: Schema.String, gain_db: Schema.Finite, fade_in_seconds: Schema.Finite, fade_out_seconds: Schema.Finite }))),
});
export type MotionSpec = Schema.Schema.Type<typeof MotionSpecSchema>;
export type MotionScene = Schema.Schema.Type<typeof SceneSchema>;

const MotionJobSchema = Schema.Struct({
  job_id: Schema.NonEmptyString, status: Schema.Literals(['prepared', 'queued', 'building', 'inspecting', 'rendering', 'completed', 'failed', 'cancelled', 'interrupted']),
  snapshot_id: Schema.NonEmptyString, spec_hash: Schema.String, snapshot_hash: Schema.optional(Schema.String),
  error: Schema.optional(Schema.NullOr(Schema.String)),
  output_url: Schema.optional(Schema.NullOr(Schema.String)),
});
export type MotionJob = Schema.Schema.Type<typeof MotionJobSchema>;

export function validateMotionSpec(spec: MotionSpec, snapshot: AnalysisSnapshot): void {
  if (spec.snapshot_id !== snapshot.snapshot_id || !/^[0-9a-f]{64}$/.test(spec.snapshot_hash)) {throw new Error('El video debe usar el análisis y la huella revisados.');}
  if (!/^[a-z][a-z0-9_]{0,63}$/.test(spec.motion_id) || !spec.title.trim() || spec.title.length > 80 || spec.scenes.length < 1 || spec.scenes.length > 30
    || [spec.background, spec.foreground, spec.accent].some((color) => !/^#[0-9a-f]{6}$/i.test(color))) {throw new Error('Revisa el título, las escenas y los colores del video.');}
  const ids = new Set<string>();
  let duration = 0;
  for (const scene of spec.scenes) {
    const value = snapshot.rows[scene.binding.row]?.[scene.binding.column];
    if (!/^[a-z][a-z0-9_]{0,63}$/.test(scene.scene_id) || ids.has(scene.scene_id) || !scene.title.trim() || scene.title.length > 80 || scene.annotation.length > 160
      || !Number.isFinite(scene.duration_seconds) || scene.duration_seconds < 2 || scene.duration_seconds > 12
      || !Number.isInteger(scene.binding.row) || !snapshot.columns.includes(scene.binding.column) || !snapshot.evidence.some((evidence) => evidence.evidence_id === scene.binding.evidence_id)
      || typeof value !== 'number' || !Number.isFinite(value)
      || (scene.kind === 'bar' && (scene.bar_maximum === null || !Number.isFinite(scene.bar_maximum) || scene.bar_maximum <= 0 || value < 0 || value > scene.bar_maximum))
      || (scene.kind === 'metric' && scene.bar_maximum !== null)) {throw new Error('Cada escena necesita una celda numérica autorizada, título, duración de 2 a 12 segundos y escala válida.');}
    ids.add(scene.scene_id);
    duration += scene.duration_seconds;
  }
  if (duration > 180) {throw new Error('El video no puede exceder 180 segundos.');}
  if (spec.audio && (!/^[0-9a-f]{64}$/.test(spec.audio.sha256) || !Number.isFinite(spec.audio.gain_db) || spec.audio.gain_db < -60 || spec.audio.gain_db > 0 || !Number.isFinite(spec.audio.fade_in_seconds) || !Number.isFinite(spec.audio.fade_out_seconds) || spec.audio.fade_in_seconds < 0 || spec.audio.fade_out_seconds < 0 || spec.audio.fade_in_seconds > 5 || spec.audio.fade_out_seconds > 5)) {throw new Error('Revisa el volumen y las transiciones del audio autorizado.');}
}

export async function draftMotion(connection: AnalysisConnection, snapshot: AnalysisSnapshot, signal?: AbortSignal): Promise<MotionSpec> {
  const result = await requestProjectJson(connection, '/motion/draft', Schema.Struct({ spec: MotionSpecSchema }), { snapshot_id: snapshot.snapshot_id }, signal);
  validateMotionSpec(result.spec, snapshot);
  return result.spec;
}

function checkedJob(job: MotionJob, snapshotId: string): MotionJob {
  if (job.snapshot_id !== snapshotId || !/^[0-9a-f]{64}$/.test(job.spec_hash)) {throw new Error('El trabajo de video no corresponde al análisis solicitado.');}
  return job;
}

export async function reviewMotion(connection: AnalysisConnection, snapshot: AnalysisSnapshot, jobId: string, signal?: AbortSignal) {
  if (!/^[a-zA-Z0-9_-]{1,128}$/.test(jobId)) {throw new Error('Revisa el ID del trabajo de video.');}
  const { spec, job } = await requestProjectJson(connection, `/motion/${encodeURIComponent(jobId)}/review`,
    Schema.Struct({ spec: MotionSpecSchema, job: MotionJobSchema }), undefined, signal);
  validateMotionSpec(spec, snapshot);
  checkedJob(job, snapshot.snapshot_id);
  if (snapshot.project_id !== connection.projectId || (connection.versionId && snapshot.version_ref !== connection.versionId)
    || job.job_id !== jobId || job.status !== 'prepared' || (job.snapshot_hash !== undefined && job.snapshot_hash !== spec.snapshot_hash)) {
    throw new Error('El trabajo no está preparado para este análisis.');
  }
  return { spec, job };
}

export async function prepareMotion(connection: AnalysisConnection, snapshot: AnalysisSnapshot, spec: MotionSpec, signal?: AbortSignal): Promise<MotionJob> {
  validateMotionSpec(spec, snapshot);
  return checkedJob(await requestProjectJson(connection, '/motion', MotionJobSchema, { snapshot_id: snapshot.snapshot_id, spec }, signal), snapshot.snapshot_id);
}

export async function getMotionJob(connection: AnalysisConnection, job: MotionJob, signal?: AbortSignal): Promise<MotionJob> {
  const result = checkedJob(await requestProjectJson(connection, `/motion/${encodeURIComponent(job.job_id)}`, MotionJobSchema, undefined, signal), job.snapshot_id);
  if (result.job_id !== job.job_id || result.spec_hash !== job.spec_hash) {throw new Error('El trabajo de video cambió. Genera una nueva vista previa.');}
  return result;
}

export async function changeMotionJob(connection: AnalysisConnection, job: MotionJob, action: 'render' | 'cancel' | 'retry', signal?: AbortSignal): Promise<MotionJob> {
  const result = checkedJob(await requestProjectJson(connection, `/motion/${encodeURIComponent(job.job_id)}/${action}`, MotionJobSchema, { spec_hash: job.spec_hash }, signal), job.snapshot_id);
  if (action !== 'retry' && (result.job_id !== job.job_id || result.spec_hash !== job.spec_hash)) {throw new Error('La confirmación no corresponde al video revisado.');}
  return result;
}

export async function fetchMotionArtifact(connection: AnalysisConnection, job: MotionJob, asset: 'video' | 'captions', signal?: AbortSignal, fetchImpl: RuntimeFetch = connection.fetchImpl ?? fetch): Promise<Blob> {
  if (job.status !== 'completed') {throw new Error('Espera a que termine la generación del video.');}
  const endpoint = `${projectEndpoint(connection)}/motion/${encodeURIComponent(job.job_id)}/${asset}`;
  try {
    validateLegacyAuthTarget(endpoint, connection.baseUrl);
  } catch (error) {
    throw new HttpRequestError({ cause: error, endpoint, kind: 'config', message: 'authorization is restricted to trusted API origins' });
  }
  const response = await fetchImpl(endpoint, { method: 'GET', headers: { Authorization: `Bearer ${connection.authToken}` }, signal, redirect: 'error' });
  if (!response.ok || !response.blob) {throw new HttpRequestError({ endpoint, kind: 'http', status: response.status, message: 'No se pudo descargar el artefacto autorizado.' });}
  return response.blob();
}
