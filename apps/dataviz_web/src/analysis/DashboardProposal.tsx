import { useEffect, useRef, useState } from 'react';
import { Schema } from 'effect';

import { describeAnalysisError, requestProjectJson } from './client';
import type { AnalysisConnection, DashboardProposal } from './client';

export function DashboardProposalPanel({ connection, item }: { connection: AnalysisConnection; item: DashboardProposal }) {
  const [status, setStatus] = useState(item.proposal.status);
  const [confirmed, setConfirmed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const controller = useRef<AbortController | null>(null);
  useEffect(() => {
    controller.current?.abort(); setStatus(item.proposal.status); setConfirmed(false); setBusy(false); setError('');
    return () => controller.current?.abort();
  }, [item, connection.projectId, connection.authToken, connection.versionId, connection.baseUrl]);
  const highCost = item.preview.cost_report.level === 'high';
  async function decide(action: 'approve' | 'reject') {
    controller.current?.abort(); const request = new AbortController(); controller.current = request; setBusy(true); setError('');
    try {
      const endpoint = `/agent/proposals/${encodeURIComponent(item.proposal.proposal_id)}/${action}`;
      const identity = { proposal_sha256: item.proposal.proposal_sha256, base_checksum: item.preview.base_checksum };
      await (action === 'approve'
        ? requestProjectJson(connection, endpoint, Schema.Struct({ id: Schema.NonEmptyString }), { ...identity, confirm_destructive: false, confirm_high_cost: highCost && confirmed }, request.signal)
        : requestProjectJson(connection, endpoint, Schema.Struct({ status: Schema.Literal('rejected') }), identity, request.signal));
      if (!request.signal.aborted) {setStatus(action === 'approve' ? 'approved' : 'rejected');}
    } catch (error) {if (!request.signal.aborted) {setError(describeAnalysisError(error));}}
    if (controller.current === request) {setBusy(false); controller.current = null;}
  }
  return <section className="dv-analysis-proposal" aria-label="Propuesta de dashboard">
    <h2>Propuesta de dashboard</h2><p>{item.proposal.message}</p>
    <p>Vista previa sobre la versión {item.preview.base_version}. Aprobar crea una nueva versión editable.{item.proposal.origin !== 'native_agent' && ' La aprobación requiere otra persona con permisos de edición.'}</p>
    <table><caption>Cambios propuestos</caption><thead><tr><th scope="col">Acción</th><th scope="col">Elemento</th><th scope="col">Nombre</th></tr></thead><tbody>{item.preview.presentation_operations.map((operation, index) => <tr key={`${operation.target}:${operation.name}:${index}`}><td>{{ add: 'Añadir', update: 'Modificar', remove: 'Eliminar' }[operation.kind]}</td><td>{operation.target === 'page' ? 'Página' : 'Visual'}</td><td>{operation.name}</td></tr>)}</tbody></table>
    <details><summary>Revisar operaciones y costo</summary><pre>{JSON.stringify(item.preview, null, 2)}</pre></details>
    {status === 'pending' ? <>
      {highCost && <label className="dv-analysis-proposal-confirm"><input type="checkbox" checked={confirmed} onChange={(event) => setConfirmed(event.target.checked)} />Confirmo el costo elevado de esta propuesta revisada.</label>}
      <div className="dv-analysis-proposal-actions"><button type="button" disabled={busy || (highCost && !confirmed)} onClick={() => {void decide('approve');}}>Aprobar dashboard</button><button type="button" disabled={busy} onClick={() => {void decide('reject');}}>Rechazar propuesta</button></div>
    </> : <p role="status">{status === 'approved' ? 'Dashboard aprobado. Abre el proyecto para editar o revertir su versión.' : 'Propuesta rechazada.'}</p>}
    {error && <p className="dv-analysis-error" role="alert">{error}</p>}
  </section>;
}
