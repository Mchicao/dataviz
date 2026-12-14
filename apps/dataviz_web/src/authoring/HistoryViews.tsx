import React, { useEffect, useRef } from 'react';
import type { Document, RemoteVersionMetadata, SemanticDiff } from './types';
import type { CanonicalChange } from './diff';
import type { RemoteHistory } from './remoteHistory';
import './history.css';

export const ChangesView: React.FC<{
  currentDiff: SemanticDiff;
  canonicalChanges: CanonicalChange[];
}> = ({ currentDiff, canonicalChanges }) => (
  <section className="dv-workspace-panel" aria-labelledby="changes-heading">
    <div className="dv-workspace-heading"><div><span>Revisión</span><h1 id="changes-heading">Cambios sin publicar</h1></div><p>Compara el head actual con la última versión publicada.</p></div>
    {currentDiff.is_empty && canonicalChanges.length === 0 ? <div className="dv-audit-empty"><strong>No hay cambios pendientes</strong><p>Publica o continúa editando el dashboard.</p></div> : (
      <div className="dv-audit-list">
        {canonicalChanges.map((change) => <article key={change.id}><span className={`dv-audit-kind dv-audit-kind--${change.kind}`}>{change.kind}</span><div><strong>{change.label}</strong><small>{change.section}</small></div></article>)}
        {currentDiff.changes.map((change) => <article key={`${change.kind}-${change.target}-${change.name}`}><span className={`dv-audit-kind dv-audit-kind--${change.kind}`}>{change.kind}</span><div><strong>{change.name}</strong><small>{change.target} · Semantic IR</small></div></article>)}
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
    return { ...row, number: row.version_number, status: row.version_number === remote.published ? 'published' : 'draft', counts: detail ? `${detail.presentation.pages.reduce((n, page) => n + page.visuals.length, 0)} visuales · ${detail.semantic.metrics.length} métricas` : '', metadata: row };
  }) : [...document.versions].reverse().map((row) => ({ ...row, id: String(row.number), counts: `${row.presentation.visuals.length} visuales · ${row.model.metrics.length} métricas`, metadata: null }));
  return (
    <section className="dv-workspace-panel" aria-labelledby="history-heading">
      <div className="dv-workspace-heading"><h1 id="history-heading">Historial del proyecto</h1>{remote ? <><p role="status">{rows.length} versiones cargadas</p><button disabled={!remote.ready} onClick={() => remote.onRefresh()} type="button">Actualizar historial</button></> : <p>Cada cambio manual o agéntico crea una versión inmutable.</p>}</div>
      <ol aria-label="Versiones cargadas" className="dv-history-list">
        {rows.map((version) => <li key={version.id}><span className={`dv-version-dot dv-version-dot--${version.status}`} /><div><strong>v{version.number} · {version.message || 'Sin nota'}</strong><small>{new Date(version.created_at).toLocaleString()}{version.counts && ` · ${version.counts}`}</small></div><span className={`dv-version-status dv-version-status--${version.status}`}>{version.status}</span>{remote && version.metadata ? <button aria-label={`Ver versión ${version.number}`} disabled={remote.state.pending.has(version.id)} onClick={() => remote.onSelect(version.metadata!)} type="button">{remote.state.pending.has(version.id) ? 'Cargando…' : 'Ver'}</button> : version.number !== headNumber && <button aria-label={`Restaurar versión ${version.number}`} disabled={!canRevert} onClick={() => onRollback(version.number)} type="button">Restaurar</button>}</li>)}
      </ol>
      {remote?.state.page?.has_more && <button disabled={remote.state.loading} onClick={() => remote.onMore()} type="button">{remote.state.loading ? 'Cargando versiones…' : 'Cargar más versiones'}</button>}
    </section>
  );
};

export const HistoryPreviewHeader: React.FC<{ version: number; canRestore: boolean; onClose: () => void; onRestore: () => void }> = ({ version, canRestore, onClose, onRestore }) => {
  const ref = useRef<HTMLDivElement | null>(null);
  useEffect(() => { ref.current?.focus(); }, [version]);
  return <div className="dv-workspace-heading" ref={ref} tabIndex={-1} onKeyDown={(event) => { if (event.key === 'Escape') { onClose(); } }}><strong role="status">Vista previa de v{version}</strong><button onClick={() => onClose()} type="button">Cerrar vista previa</button>{canRestore && <button aria-label={`Restaurar versión ${version}`} onClick={() => onRestore()} type="button">Restaurar</button>}</div>;
};
