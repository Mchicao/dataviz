import React, { useEffect, useRef } from 'react';
import type { Document, RemoteVersionMetadata, SemanticDiff } from './types';
import type { CanonicalChange } from './diff';
import type { RemoteHistory } from './remoteHistory';
import './history.css';
import { contentCounts, versionStatus } from './historyLabels';
import { counted, tr } from '../uiText';

const changeKind = (kind: CanonicalChange['kind']) => ({
  added: tr('agregado', 'added'), changed: tr('modificado', 'changed'), removed: tr('eliminado', 'removed'),
})[kind];

const changeTarget = (target: string) => ({
  entity: tr('Tabla', 'Table'), filter: tr('Filtro', 'Filter'), metric: tr('Métrica', 'Metric'),
  parameter: tr('Parámetro', 'Parameter'), relationship: tr('Relación', 'Relationship'),
})[target] ?? target;

export const ChangesView: React.FC<{
  currentDiff: SemanticDiff;
  canonicalChanges: CanonicalChange[];
}> = ({ currentDiff, canonicalChanges }) => (
  <section className="dv-workspace-panel" aria-labelledby="changes-heading">
    <div className="dv-workspace-heading"><div><span>{tr('Revisión', 'Review')}</span><h1 id="changes-heading">{tr('Cambios sin publicar', 'Unpublished changes')}</h1></div><p>{tr('Compara la versión de trabajo con la última versión publicada.', 'Compares the current version with the last published version.')}</p></div>
    {currentDiff.is_empty && canonicalChanges.length === 0 ? <div className="dv-audit-empty"><strong>{tr('No hay cambios pendientes', 'No pending changes')}</strong><p>{tr('Publica o continúa editando el dashboard.', 'Publish or keep editing the dashboard.')}</p></div> : (
      <div className="dv-audit-list">
        {canonicalChanges.map((change) => <article key={change.id}><span className={`dv-audit-kind dv-audit-kind--${change.kind}`}>{changeKind(change.kind)}</span><div><strong>{change.label}</strong><small>{change.section}</small></div></article>)}
        {currentDiff.changes.map((change) => <article key={`${change.kind}-${change.target}-${change.name}`}><span className={`dv-audit-kind dv-audit-kind--${change.kind}`}>{changeKind(change.kind)}</span><div><strong>{change.name}</strong><small>{changeTarget(change.target)}</small></div></article>)}
      </div>
    )}
  </section>
);

export const HistoryView: React.FC<{
  canRevert: boolean; document: Document; headNumber: number; onRollback: (version: number) => void;
  remote?: { state: ReturnType<RemoteHistory['snapshot']>; published: number | null; ready: boolean; onMore: () => void; onRefresh: () => void; onSelect: (row: RemoteVersionMetadata) => void };
}> = ({ canRevert, document, headNumber, onRollback, remote }) => {
  const rows = remote ? (remote.state.page?.versions ?? []).map((row) => {
    const detail = remote.state.details.get(row.id);
    return { ...row, number: row.version_number, status: row.version_number === remote.published ? 'published' : 'draft', counts: detail ? contentCounts(detail.presentation.pages.reduce((n, page) => n + page.visuals.length, 0), detail.semantic.metrics.length) : '', metadata: row };
  }) : [...document.versions].reverse().map((row) => ({ ...row, id: String(row.number), counts: contentCounts(row.presentation.visuals.length, row.model.metrics.length), metadata: null }));
  return (
    <section className="dv-workspace-panel" aria-labelledby="history-heading">
      <div className="dv-workspace-heading"><h1 id="history-heading">{tr('Historial del proyecto', 'Project history')}</h1>{remote ? <><p role="status">{counted(rows.length, ['versión cargada', 'versiones cargadas'], ['version loaded', 'versions loaded'])}</p><button disabled={!remote.ready} onClick={() => remote.onRefresh()} type="button">{tr('Actualizar historial', 'Refresh history')}</button></> : <p>{tr('Cada cambio, manual o del asistente, crea una versión inmutable.', 'Every manual or agent change creates an immutable version.')}</p>}</div>
      <ol aria-label={tr('Versiones cargadas', 'Loaded versions')} className="dv-history-list">
        {rows.map((version) => <li key={version.id}><span className={`dv-version-dot dv-version-dot--${version.status}`} /><div><strong>v{version.number} · {version.message || tr('Sin nota', 'No note')}</strong><small>{new Date(version.created_at).toLocaleString()}{version.counts && ` · ${version.counts}`}</small></div><span className={`dv-version-status dv-version-status--${version.status}`}>{versionStatus(version.status)}</span>{remote && version.metadata ? <button aria-label={tr(`Ver versión ${version.number}`, `View version ${version.number}`)} disabled={remote.state.pending.has(version.id)} onClick={() => remote.onSelect(version.metadata!)} type="button">{remote.state.pending.has(version.id) ? tr('Cargando…', 'Loading…') : tr('Ver', 'View')}</button> : version.number !== headNumber && <button aria-label={tr(`Restaurar versión ${version.number}`, `Restore version ${version.number}`)} disabled={!canRevert} onClick={() => onRollback(version.number)} type="button">{tr('Restaurar', 'Restore')}</button>}</li>)}
      </ol>
      {remote?.state.page?.has_more && <button disabled={remote.state.loading} onClick={() => remote.onMore()} type="button">{remote.state.loading ? tr('Cargando versiones…', 'Loading versions…') : tr('Cargar más versiones', 'Load more versions')}</button>}
    </section>
  );
};

export const HistoryPreviewHeader: React.FC<{ version: number; canRestore: boolean; onClose: () => void; onRestore: () => void }> = ({ version, canRestore, onClose, onRestore }) => {
  const ref = useRef<HTMLDivElement | null>(null);
  useEffect(() => { ref.current?.focus(); }, [version]);
  return <div className="dv-workspace-heading" ref={ref} tabIndex={-1} role="group" aria-labelledby="dv-history-preview-title">
    <strong id="dv-history-preview-title">{tr('Vista previa de v', 'Preview of v')}{version}</strong>
    <button onClick={onClose} type="button">{tr('Cerrar vista previa', 'Close preview')}</button>
    {canRestore && <button aria-label={tr(`Restaurar versión ${version}`, `Restore version ${version}`)} onClick={onRestore} type="button">{tr('Restaurar', 'Restore')}</button>}
  </div>;
};
