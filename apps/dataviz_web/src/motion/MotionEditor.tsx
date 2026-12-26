import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';

import { describeAnalysisError } from '../analysis/client';
import type { AnalysisConnection, AnalysisSnapshot } from '../analysis/client';
import { changeMotionJob, draftMotion, fetchMotionArtifact, getMotionJob, prepareMotion, reviewMotion, validateMotionSpec } from './client';
import type { MotionJob, MotionScene, MotionSpec } from './client';
import { Rehearsal } from './Rehearsal';
import './motion.css';

const statuses = { prepared: 'Vista previa preparada', queued: 'Video en espera', building: 'Compilando video', inspecting: 'Validando composición', rendering: 'Generando video', completed: 'Video generado', failed: 'No se pudo generar', cancelled: 'Cancelado', interrupted: 'Trabajo interrumpido' };
const activeStatuses = new Set<MotionJob['status']>(['queued', 'building', 'inspecting', 'rendering']);
const MAX_POLL_FAILURES = 3;
const MAX_PREPARED_POLLS = 30;

const numberValue = (value: number | null) => (Number.isFinite(value) ? value ?? '' : '');

export function MotionEditor({ connection, snapshot }: { connection: AnalysisConnection; snapshot: AnalysisSnapshot }) {
  const [open, setOpen] = useState(false);
  const [spec, setSpec] = useState<MotionSpec | null>(null);
  const [job, setJob] = useState<MotionJob | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [confirmedJob, setConfirmedJob] = useState<MotionJob | null>(null);
  const [renderAccepted, setRenderAccepted] = useState(false);
  const [pollPaused, setPollPaused] = useState(false);
  const [reviewId, setReviewId] = useState('');
  const [target, setTarget] = useState({ index: 0 });
  const [previewScene, setPreviewScene] = useState(0);
  const [now, setNow] = useState(Date.now);
  const request = useRef<AbortController | null>(null);
  const poll = useRef<AbortController | null>(null);
  const scope = useMemo(() => Symbol('motion'), [connection.projectId, connection.versionId, connection.authToken, connection.baseUrl, connection.fetchImpl, snapshot]);
  const running = job !== null && (activeStatuses.has(job.status) || (renderAccepted && job.status === 'prepared'));
  useEffect(() => {const timer = window.setInterval(() => setNow(Date.now()), 10000); return () => window.clearInterval(timer);}, []);
  useLayoutEffect(() => {
    setSpec(null); setJob(null); setError(''); setBusy(false); setConfirmedJob(null);
    setRenderAccepted(false); setPollPaused(false); setPreviewScene(0); setReviewId(''); setTarget({ index: 0 });
    return () => {
      request.current?.abort();
      request.current = null;
      poll.current?.abort();
    };
  }, [scope]);
  useLayoutEffect(() => {
    if (!job || !running || busy || pollPaused) {return;}
    const currentJob = job;
    const controller = new AbortController();
    poll.current = controller;
    let timer: number;
    let failures = 0;
    let preparedReads = 0;
    function schedule(delay = 2000) {
      timer = window.setTimeout(() => {void refresh();}, delay);
    }
    async function refresh() {
      if (controller.signal.aborted) {return;}
      try {
        const next = await getMotionJob(connection, currentJob, controller.signal);
        if (controller.signal.aborted) {return;}
        failures = 0;
        setJob(next);
        if (next.status === 'prepared' && renderAccepted) {
          preparedReads += 1;
          if (preparedReads >= MAX_PREPARED_POLLS) {
            setError('El servicio aún no confirma que el video haya empezado.');
            setPollPaused(true);
            return;
          }
          schedule();
        } else if (activeStatuses.has(next.status)) {
          preparedReads = 0;
          schedule();
        }
      } catch (error) {
        if (controller.signal.aborted) {return;}
        failures += 1;
        if (failures >= MAX_POLL_FAILURES) {
          setError(describeAnalysisError(error));
          setPollPaused(true);
        } else {schedule(2000 * 2 ** failures);}
      }
    }
    schedule();
    return () => {window.clearTimeout(timer); controller.abort(); poll.current = null;};
  }, [job?.job_id, job?.spec_hash, scope, spec, running, renderAccepted, busy, pollPaused]);

  async function execute(work: (signal: AbortSignal) => Promise<void>) {
    if (request.current) {return;}
    poll.current?.abort();
    const controller = new AbortController(); request.current = controller; setBusy(true); setError('');
    try {await work(controller.signal);}
    catch (error) {if (!controller.signal.aborted) {setError(describeAnalysisError(error));}}
    if (request.current === controller) {setBusy(false); request.current = null;}
  }
  function edit(next: MotionSpec) {
    if (request.current || running) {return;}
    setSpec(next); setJob(null); setConfirmedJob(null); setError(''); setTarget({ index: Math.min(previewScene, next.scenes.length - 1) });
    setRenderAccepted(false); setPollPaused(false);
  }
  function loadReview() {
    void execute(async (signal) => {
      setJob(null); setConfirmedJob(null); setRenderAccepted(false); setPollPaused(false);
      const next = await reviewMotion(connection, snapshot, reviewId.trim(), signal);
      if (signal.aborted) {return;}
      setSpec(next.spec); setJob(next.job); setTarget({ index: 0 }); setReviewId('');
    });
  }
  function editScene(index: number, patch: Partial<MotionScene>) {
    if (spec) {edit({ ...spec, scenes: spec.scenes.map((scene, current) => current === index ? { ...scene, ...patch } : scene) });}
  }
  const firstNumericRow = snapshot.rows.findIndex((row) => snapshot.columns.some((column) => typeof row[column] === 'number'));
  const firstNumericColumn = firstNumericRow === -1 ? undefined : snapshot.columns.find((column) => typeof snapshot.rows[firstNumericRow][column] === 'number');
  const hasNumericData = firstNumericColumn !== undefined;
  const canRender = snapshot.freshness === 'fresh' && Date.parse(snapshot.expires_at) > now;
  let validation = '';
  if (spec) {try {validateMotionSpec(spec, snapshot);} catch (error) {validation = describeAnalysisError(error);}}
  async function download(asset: 'video' | 'captions') {
    if (!job) {return;}
    await execute(async (signal) => {
      const blob = await fetchMotionArtifact(connection, job, asset, signal);
      if (!signal.aborted) {
        const url = URL.createObjectURL(blob); const link = document.createElement('a'); link.href = url; link.download = `${job.job_id}.${asset === 'video' ? 'mp4' : 'vtt'}`; link.click(); window.setTimeout(() => URL.revokeObjectURL(url), 0);
      }
    });
  }
  const scene = spec?.scenes[previewScene];
  const previewValue = scene ? snapshot.rows[scene.binding.row]?.[scene.binding.column] : null;

  return <section className="dv-motion" aria-label="Video del análisis">
    <button type="button" className="dv-motion-toggle" aria-expanded={open} aria-controls={`motion-${snapshot.snapshot_id}`} onClick={() => setOpen((value) => !value)}>{open ? 'Ocultar editor de video' : 'Crear video de este análisis'}</button>
    <div id={`motion-${snapshot.snapshot_id}`} hidden={!open}>
      <div className="dv-motion-review">
        <label>ID del trabajo preparado<input value={reviewId} disabled={busy || running} maxLength={128} onChange={(event) => setReviewId(event.target.value)} /></label>
        <button type="button" disabled={busy || running || !reviewId.trim()} onClick={loadReview}>Revisar trabajo</button>
      </div>
      {!spec && <p><button type="button" disabled={busy || !hasNumericData} onClick={() => {void execute(async (signal) => {const next = await draftMotion(connection, snapshot, signal); if (!signal.aborted) {setSpec(next);}});}}>{busy && !reviewId ? 'Preparando escenas…' : 'Preparar escenas'}</button>{!hasNumericData && ' El análisis no contiene celdas numéricas.'}</p>}
      {!canRender && <p role="status">Actualiza el análisis y verifica la frescura del origen antes de generar el video.</p>}
      {spec && <fieldset disabled={busy || running}>
        <legend>Escenas del video</legend>
        {scene && <figure className={`dv-motion-preview dv-motion-preview-${spec.format}`} style={{ background: spec.background, color: spec.foreground }} aria-label={`Vista previa de escena ${previewScene + 1}`}>
          <figcaption>{scene.title}</figcaption><strong style={{ color: spec.accent }}>{String(previewValue ?? '—')}</strong>
          {scene.kind === 'bar' && typeof previewValue === 'number' && scene.bar_maximum !== null && scene.bar_maximum > 0 && <div className="dv-motion-bar" style={{ width: `${Math.min(100, Math.max(0, previewValue / scene.bar_maximum * 100))}%`, background: spec.accent }} />}
          <p>{scene.annotation}</p>
        </figure>}
        <Rehearsal spec={spec} enabled={open && !busy && !running && !validation} target={target} onScene={setPreviewScene} />
        <label>Título del video<input value={spec.title} maxLength={80} onChange={(event) => edit({ ...spec, title: event.target.value })} /></label>
        <label>Formato<select value={spec.format} onChange={(event) => {const format = event.target.value; if (format === 'landscape' || format === 'portrait' || format === 'square') {edit({ ...spec, format });}}}><option value="landscape">Horizontal</option><option value="portrait">Vertical</option><option value="square">Cuadrado</option></select></label>
        {spec.audio && <details><summary>Audio</summary><label>Volumen (dB)<input type="number" min={-60} max={0} value={numberValue(spec.audio.gain_db)} onChange={(event) => {if (spec.audio) {edit({ ...spec, audio: { ...spec.audio, gain_db: event.target.valueAsNumber } });}}} /></label><label>Entrada de audio (segundos)<input type="number" min={0} max={5} step={0.5} value={numberValue(spec.audio.fade_in_seconds)} onChange={(event) => {if (spec.audio) {edit({ ...spec, audio: { ...spec.audio, fade_in_seconds: event.target.valueAsNumber } });}}} /></label><label>Salida de audio (segundos)<input type="number" min={0} max={5} step={0.5} value={numberValue(spec.audio.fade_out_seconds)} onChange={(event) => {if (spec.audio) {edit({ ...spec, audio: { ...spec.audio, fade_out_seconds: event.target.valueAsNumber } });}}} /></label><button type="button" onClick={() => edit({ ...spec, audio: null })}>Quitar audio</button></details>}
        <ol className="dv-motion-scenes">{spec.scenes.map((scene, index) => <li key={scene.scene_id}>
          <label>Título de escena {index + 1}<input value={scene.title} maxLength={80} onChange={(event) => editScene(index, { title: event.target.value })} /></label>
          <label>Texto de escena {index + 1}<textarea rows={2} value={scene.annotation} maxLength={160} onChange={(event) => editScene(index, { annotation: event.target.value })} /></label>
          <div className="dv-motion-fields"><label>Duración de escena {index + 1} (segundos)<input type="number" min={2} max={12} step={0.5} value={numberValue(scene.duration_seconds)} onChange={(event) => editScene(index, { duration_seconds: event.target.valueAsNumber })} /></label>
            <label>Fila de escena {index + 1}<input type="number" min={1} max={snapshot.rows.length} step={1} value={numberValue(scene.binding.row + 1)} onChange={(event) => editScene(index, { binding: { ...scene.binding, row: event.target.valueAsNumber - 1 } })} /></label>
            <label>Dato de escena {index + 1}<select value={scene.binding.column} onChange={(event) => editScene(index, { binding: { ...scene.binding, column: event.target.value } })}>{snapshot.columns.filter((column) => typeof snapshot.rows[scene.binding.row]?.[column] === 'number').map((column) => <option key={column} value={column}>{column}: {String(snapshot.rows[scene.binding.row][column])}</option>)}</select></label>
          </div>
          <label>Composición de escena {index + 1}<select value={scene.kind} onChange={(event) => {const kind = event.target.value; if (kind === 'metric' || kind === 'bar') {const value = snapshot.rows[scene.binding.row]?.[scene.binding.column]; editScene(index, { kind, bar_maximum: kind === 'bar' ? Math.max(1, typeof value === 'number' ? value : 1) : null });}}}><option value="metric">Cifra</option><option value="bar">Barra</option></select></label>
          {scene.kind === 'bar' && <label>Máximo de barra {index + 1}<input type="number" min={0.01} step="any" value={numberValue(scene.bar_maximum)} onChange={(event) => editScene(index, { bar_maximum: event.target.valueAsNumber })} /></label>}
          <div className="dv-motion-actions"><button type="button" aria-pressed={previewScene === index} onClick={() => setTarget({ index })}>Ver escena {index + 1}</button><button type="button" disabled={index === 0} onClick={() => {const scenes = [...spec.scenes]; const previous = scenes[index - 1]; scenes[index - 1] = scenes[index]; scenes[index] = previous; edit({ ...spec, scenes });}}>Subir escena {index + 1}</button><button type="button" disabled={spec.scenes.length === 1} onClick={() => edit({ ...spec, scenes: spec.scenes.filter((_, current) => current !== index) })}>Eliminar escena {index + 1}</button></div>
        </li>)}</ol>
        <button type="button" disabled={spec.scenes.length >= 30 || !hasNumericData} onClick={() => {if (firstNumericColumn === undefined) {return;} let suffix = spec.scenes.length + 1; while (spec.scenes.some((scene) => scene.scene_id === `scene_${suffix}`)) {suffix += 1;} edit({ ...spec, scenes: [...spec.scenes, { scene_id: `scene_${suffix}`, kind: 'metric', title: firstNumericColumn, annotation: '', duration_seconds: 4, binding: { row: firstNumericRow, column: firstNumericColumn, evidence_id: snapshot.evidence[0].evidence_id }, bar_maximum: null }] });}}>Añadir escena</button>
        {!validation && <p>Duración total: {spec.scenes.reduce((total, scene) => total + scene.duration_seconds, 0)} segundos</p>}
      </fieldset>}
      {validation && <p role="alert">{validation}</p>}
      {spec && <div className="dv-motion-actions"><button type="button" disabled={busy || running || Boolean(validation) || !canRender} onClick={() => {void execute(async (signal) => {const next = await prepareMotion(connection, snapshot, spec, signal); if (!signal.aborted) {setJob(next); setConfirmedJob(null); setRenderAccepted(false); setPollPaused(false);}});}}>{job ? 'Regenerar vista previa' : 'Validar escenas'}</button></div>}
      {job && <div className="dv-motion-job"><label>ID del trabajo<input readOnly value={job.job_id} onFocus={(event) => event.currentTarget.select()} /></label><p role="status">{statuses[job.status === 'prepared' && renderAccepted ? 'queued' : job.status]}</p>{job.error && <p role="alert">{job.error}</p>}
        {job.status === 'prepared' && !running && <><label className="dv-motion-confirm"><input type="checkbox" checked={confirmedJob === job} onChange={(event) => setConfirmedJob(event.target.checked ? job : null)} />Confirmo generar este video con las escenas revisadas.</label><button type="button" disabled={busy || !canRender || Boolean(validation) || confirmedJob !== job} onClick={() => {void execute(async (signal) => {const next = await changeMotionJob(connection, job, 'render', signal); if (!signal.aborted) {setJob(next); setConfirmedJob(null); setRenderAccepted(true); setPollPaused(false);}});}}>Generar video</button></>}
        {running && <button type="button" disabled={busy} onClick={() => {void execute(async (signal) => {const next = await changeMotionJob(connection, job, 'cancel', signal); if (!signal.aborted) {setJob(next); setConfirmedJob(null); setPollPaused(false);}});}}>Cancelar video</button>}
        {running && pollPaused && <button type="button" disabled={busy} onClick={() => {setError(''); setPollPaused(false);}}>Reanudar consulta de estado</button>}
        {(job.status === 'failed' || job.status === 'cancelled' || job.status === 'interrupted') && <button type="button" disabled={busy || !canRender} onClick={() => {void execute(async (signal) => {const next = await changeMotionJob(connection, job, 'retry', signal); if (!signal.aborted) {setJob(next); setConfirmedJob(null); setRenderAccepted(false); setPollPaused(false);}});}}>Reintentar preparación</button>}
        {job.status === 'completed' && <div className="dv-motion-actions"><button type="button" disabled={busy} onClick={() => {void download('video');}}>Descargar video</button><button type="button" disabled={busy} onClick={() => {void download('captions');}}>Descargar subtítulos</button></div>}
      </div>}
      {error && <p className="dv-analysis-error" role="alert">{error}</p>}
    </div>
  </section>;
}
