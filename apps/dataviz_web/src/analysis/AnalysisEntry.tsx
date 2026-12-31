import { useEffect, useRef, useState } from 'react';

import { askAnalysis, buildAnalysisQuery, describeAnalysisError, openAnalysis, runAnalysis, searchKnowledge } from './client';
import type { AgentAnswer, Aggregation, AnalysisConnection, AnalysisSnapshot, KnowledgeSearch } from './client';
import { DashboardProposalPanel } from './DashboardProposal';
import { MotionEditor } from '../motion/MotionEditor';
import { AnalysisResultSkeleton } from '../skeleton/RouteSkeletons';
import './analysis.css';

const freshnessLabels = { fresh: 'Actualizado', stale: 'Desactualizado', unknown: 'Actualización sin verificar' };
const formatTime = (value: string) => new Intl.DateTimeFormat('es', { dateStyle: 'medium', timeStyle: 'short' }).format(new Date(value));

function Snapshot({ snapshot, connection }: { snapshot: AnalysisSnapshot; connection: AnalysisConnection }) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {const timer = window.setInterval(() => setNow(Date.now()), 10000); return () => window.clearInterval(timer);}, []);
  return <section className="dv-analysis-result" aria-label="Resultado de análisis">
    <header><h2>Resultado</h2><p>{freshnessLabels[snapshot.freshness]} · {formatTime(snapshot.created_at)}</p></header>
    {Date.parse(snapshot.expires_at) <= now && <p role="status">Esta evidencia venció. Ejecuta la consulta nuevamente antes de reutilizarla.</p>}
    {snapshot.rows.length > 0 ? <div className="dv-analysis-table-scroll" tabIndex={0} aria-label="Tabla de resultados"><table>
      <caption>{snapshot.rows.length} filas · Versión {snapshot.version_ref}</caption>
      <thead><tr>{snapshot.columns.map((column) => <th scope="col" key={column}>{column}</th>)}</tr></thead>
      <tbody>{snapshot.rows.map((row, index) => <tr key={index}>{snapshot.columns.map((column) => <td key={column}>{row[column] === null ? '—' : String(row[column])}</td>)}</tr>)}</tbody>
    </table></div> : <p>No hay filas para esta consulta y tus permisos actuales.</p>}
    <details><summary>Ver evidencias y procedencia</summary>
      <dl><dt>Snapshot</dt><dd>{snapshot.snapshot_id}</dd><dt>Versión</dt><dd>{snapshot.version_ref}</dd><dt>Válido hasta</dt><dd>{formatTime(snapshot.expires_at)}</dd><dt>Política aplicada</dt><dd>{snapshot.policy_ref}</dd></dl>
      <ul className="dv-analysis-evidence">{snapshot.evidence.map((item) => <li key={item.evidence_id}>
        <strong>{item.source_ref}</strong><span>Observada {formatTime(item.observed_at)}</span><code>{item.content_hash}</code>
      </li>)}</ul>
      {snapshot.policy_decisions.length > 0 && <p>Decisiones: {snapshot.policy_decisions.join(', ')}</p>}
      {snapshot.lineage_refs.length > 0 && <p>Dependencias: {snapshot.lineage_refs.join(', ')}</p>}
    </details>
    <MotionEditor connection={connection} snapshot={snapshot} />
  </section>;
}

type Work = 'query' | 'agent' | 'knowledge' | 'open';
export default function AnalysisEntry(connection: AnalysisConnection) {
  const [panelOpen, setPanelOpen] = useState(true);
  const [active, setActive] = useState<Work | null>(null);
  const [error, setError] = useState('');
  const [source, setSource] = useState('');
  const [field, setField] = useState('');
  const [aggregation, setAggregation] = useState<Aggregation>('sum');
  const [group, setGroup] = useState('');
  const [filterField, setFilterField] = useState('');
  const [filterValue, setFilterValue] = useState('');
  const [question, setQuestion] = useState('');
  const [search, setSearch] = useState('');
  const [snapshotId, setSnapshotId] = useState('');
  const [snapshot, setSnapshot] = useState<AnalysisSnapshot | null>(null);
  const [answer, setAnswer] = useState<AgentAnswer | null>(null);
  const [knowledge, setKnowledge] = useState<KnowledgeSearch | null>(null);
  const pending = useRef<AbortController | null>(null);
  const connected = Boolean(connection.authToken?.trim() && connection.projectId.trim());
  const busy = active !== null;

  useEffect(() => () => pending.current?.abort(), []);
  useEffect(() => {
    pending.current?.abort();
    pending.current = null;
    setActive(null);
    setSnapshotId('');
    setSnapshot(null);
    setAnswer(null);
    setKnowledge(null);
    setError('');
  }, [connection.authToken, connection.projectId, connection.versionId, connection.baseUrl]);

  async function execute(kind: Work, work: (signal: AbortSignal) => Promise<void>) {
    pending.current?.abort();
    const controller = new AbortController();
    pending.current = controller;
    setError('');
    setActive(kind);
    if (kind === 'query' || kind === 'open') {setSnapshot(null);}
    if (kind === 'agent') {setAnswer(null);}
    if (kind === 'knowledge') {setKnowledge(null);}
    try {await work(controller.signal);}
    catch (error) {if (pending.current === controller && !controller.signal.aborted) {setError(describeAnalysisError(error));}}
    if (pending.current === controller) {setActive(null); pending.current = null;}
  }

  const retain = (signal: AbortSignal, update: () => void) => {if (!signal.aborted) {update();}};
  return <div className="dv-analysis-shell">
    <header className="dv-analysis-header"><a href="?mode=authoring">DataVIZ</a><h1>Análisis</h1><span>{connection.projectId || 'Sin proyecto'}</span></header>
    {!connected && <p className="dv-analysis-connection" role="status">Conexión requerida. Abre esta vista desde un host que proporcione un proyecto y una sesión autenticada.</p>}
    <div className={`dv-analysis-workspace${panelOpen ? '' : ' dv-analysis-workspace-collapsed'}`}>
      <aside className="dv-analysis-panel" aria-label="Consultas">
        <button className="dv-analysis-collapse" type="button" aria-expanded={panelOpen} aria-controls="dv-analysis-controls" onClick={() => setPanelOpen((open) => !open)}>{panelOpen ? 'Ocultar consultas' : 'Consultas'}</button>
        <div id="dv-analysis-controls" hidden={!panelOpen}>
          <form onSubmit={(event) => {event.preventDefault(); void execute('open', async (signal) => {const result = await openAnalysis(connection, snapshotId, signal); retain(signal, () => setSnapshot(result));});}}>
            <h2>Análisis guardado</h2>
            <label htmlFor="dv-snapshot-id">Identificador del análisis</label>
            <input id="dv-snapshot-id" value={snapshotId} onChange={(event) => setSnapshotId(event.target.value)} required maxLength={128} />
            <button type="submit" disabled={!connected || busy || !snapshotId.trim()}>{active === 'open' ? 'Abriendo…' : 'Abrir análisis'}</button>
          </form>
          <form onSubmit={(event) => {event.preventDefault(); void execute('agent', async (signal) => {const result = await askAnalysis(connection, question, signal); retain(signal, () => setAnswer(result));});}}>
            <h2>Pregunta al agente</h2>
            <label htmlFor="dv-analysis-question">Pregunta</label><textarea id="dv-analysis-question" value={question} onChange={(event) => setQuestion(event.target.value)} rows={3} required maxLength={2000} />
            <button type="submit" className="dv-analysis-primary" disabled={!connected || busy || !question.trim()}>{active === 'agent' ? 'Consultando…' : 'Consultar'}</button>
          </form>
          <form onSubmit={(event) => {event.preventDefault(); void execute('query', async (signal) => {const query = buildAnalysisQuery({ source, field, aggregation, group, filterField, filterValue }); const result = await runAnalysis(connection, query, signal); retain(signal, () => setSnapshot(result));});}}>
            <h2>Consulta manual</h2>
            <label htmlFor="dv-analysis-source">Fuente</label><input id="dv-analysis-source" value={source} onChange={(event) => setSource(event.target.value)} required />
            <label htmlFor="dv-analysis-field">Campo</label><input id="dv-analysis-field" value={field} onChange={(event) => setField(event.target.value)} required />
            <label htmlFor="dv-analysis-aggregation">Operación</label><select id="dv-analysis-aggregation" value={aggregation} onChange={(event) => {const value = event.target.value; if (value === 'none' || value === 'sum' || value === 'avg' || value === 'count' || value === 'min' || value === 'max') {setAggregation(value);}}}>
              <option value="sum">Suma</option><option value="avg">Promedio</option><option value="count">Recuento</option><option value="min">Mínimo</option><option value="max">Máximo</option><option value="none">Valores</option>
            </select>
            {aggregation !== 'none' && <><label htmlFor="dv-analysis-group">Agrupar por (opcional)</label><input id="dv-analysis-group" value={group} onChange={(event) => setGroup(event.target.value)} /></>}
            <details><summary>Filtro</summary><label htmlFor="dv-analysis-filter">Campo del filtro</label><input id="dv-analysis-filter" value={filterField} onChange={(event) => setFilterField(event.target.value)} /><label htmlFor="dv-analysis-filter-value">Igual a</label><input id="dv-analysis-filter-value" value={filterValue} onChange={(event) => setFilterValue(event.target.value)} /></details>
            <button type="submit" disabled={!connected || busy || !source.trim() || !field.trim()}>{active === 'query' ? 'Ejecutando…' : 'Ejecutar consulta'}</button>
          </form>
          <form onSubmit={(event) => {event.preventDefault(); void execute('knowledge', async (signal) => {const result = await searchKnowledge(connection, search, signal); retain(signal, () => setKnowledge(result));});}}>
            <h2>Conocimiento empresarial</h2><label htmlFor="dv-analysis-search">Buscar</label><input id="dv-analysis-search" value={search} onChange={(event) => setSearch(event.target.value)} required maxLength={500} />
            <button type="submit" disabled={!connected || busy || !search.trim()}>{active === 'knowledge' ? 'Buscando…' : 'Buscar conocimiento'}</button>
          </form>
        </div>
      </aside>
      <main className="dv-analysis-content" aria-busy={busy}>
        {busy && <div className="dv-analysis-pending" role="status"><p>{active === 'knowledge' ? 'Buscando fuentes autorizadas…' : 'Consultando datos autorizados…'}</p><button type="button" onClick={() => {const request = pending.current; pending.current = null; request?.abort(); setError('Consulta cancelada.'); setActive(null);}}>Cancelar</button></div>}
        {busy && active && <AnalysisResultSkeleton kind={active} />}
        {error && <p className="dv-analysis-error" role="alert">{error}</p>}
        {!busy && !error && !snapshot && !answer && !knowledge && <div className="dv-analysis-empty"><h2>Explora los datos de tu proyecto</h2><p>Haz una pregunta, ejecuta una consulta o busca conocimiento. Cada resultado muestra su versión, fecha y evidencias disponibles.</p></div>}
        {answer && <section className="dv-analysis-answer"><h2>Respuesta</h2><p className="dv-analysis-answer-text">{answer.answer}</p>{answer.citations.length > 0 && <p>Referencias: {answer.citations.join(', ')}</p>}{answer.snapshots.map((item) => <Snapshot key={item.snapshot_id} snapshot={item} connection={connection} />)}{answer.dashboard_proposals?.map((item) => <DashboardProposalPanel key={item.proposal.proposal_id} connection={connection} item={item} />)}{answer.knowledge.length > 0 && <details><summary>Conocimiento utilizado</summary><ul>{answer.knowledge.map((item) => <li key={item.reference}><strong>{item.reference}</strong><pre>{JSON.stringify(item.payload, null, 2)}</pre></li>)}</ul></details>}</section>}
        {snapshot && <Snapshot snapshot={snapshot} connection={connection} />}
        {knowledge && <section className="dv-analysis-knowledge"><h2>Conocimiento encontrado</h2><p>Consultado {formatTime(knowledge.as_of)}</p>{knowledge.items.length === 0 ? <p>No se encontraron documentos para esta búsqueda y tus permisos actuales.</p> : <ul>{knowledge.items.map((item) => <li key={`${item.source_id}:${item.id}`}><h3>{item.title || item.id}</h3><p>{item.text}</p><p>Fuente: {item.source_id} · Observada {formatTime(item.observed_at)}</p>{item.source_url && /^https?:\/\//.test(item.source_url) && <a href={item.source_url} target="_blank" rel="noreferrer">Abrir fuente</a>}</li>)}</ul>}{knowledge.truncated && <p>Hay más resultados. Acota la búsqueda.</p>}</section>}
      </main>
    </div>
  </div>;
}
