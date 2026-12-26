import { useEffect, useState } from 'react';
import { publicationActionCopy } from './actionCopy';
import { readPublicationRequests, ReviewError } from './api';
import type { PublicationRequest, ReviewFetch } from './api';
import { publicationCopy } from './copy';

type State = { status: 'loading' | 'denied' | 'error' | 'unsupported' } | { status: 'ready'; items: PublicationRequest[] };

export function PublicationRequests({ projectId, fetchReview, principalId, locale, revision, selectedId, busy, onReview }: {
  projectId: string; fetchReview: ReviewFetch; principalId: string; locale: 'en' | 'es'; revision: string; selectedId: string;
  busy: boolean; onReview: (candidateId: string, approvalId: string | null) => void;
}) {
  const t = publicationActionCopy[locale];
  const [state, setState] = useState<State>({ status: 'loading' });
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    readPublicationRequests(fetchReview, projectId, controller.signal).then((items) => {
      if (!controller.signal.aborted) { setState(items ? { items, status: 'ready' } : { status: 'unsupported' }); }
    }).catch((error: unknown) => {
      if (!controller.signal.aborted) { setState({ status: error instanceof ReviewError && error.reason === 'denied' ? 'denied' : 'error' }); }
    });
    return () => controller.abort();
  }, [fetchReview, projectId, revision, attempt]);
  if (state.status === 'unsupported') { return null; }
  const date = new Intl.DateTimeFormat(locale, { dateStyle: 'medium', timeStyle: 'short' });
  return <section aria-label={t.requests}>
    <h3>{t.requests}</h3>
    {state.status === 'loading' && <p role="status">{t.requestsLoading}</p>}
    {state.status === 'denied' && <p>{t.requestsDenied}</p>}
    {state.status === 'error' && <div role="alert"><p>{t.requestsFailed}</p><button type="button" onClick={() => { setState({ status: 'loading' }); setAttempt(attempt + 1); }}>{publicationCopy[locale].retry}</button></div>}
    {state.status === 'ready' && state.items.length === 0 && <p>{t.requestsEmpty}</p>}
    {state.status === 'ready' && state.items.length > 0 && <div className="dv-publication-table dv-publication-requests"><table>
      <thead><tr><th scope="col">{t.version}</th><th scope="col">{t.kind}</th><th scope="col">{t.requestedBy}</th><th scope="col">{t.requestedAt}</th><th scope="col">{t.status}</th><td /></tr></thead>
      <tbody>{state.items.map((item) => <tr key={item.candidate_id} aria-current={item.candidate_id === selectedId || undefined}>
        <th scope="row">v{item.target_version}</th>
        <td data-label={t.kind}>{item.kind === 'rollback' ? t.rollbackKind : t.publishKind}</td>
        <td className="dv-publication-person" data-label={t.requestedBy}>{item.requested_by === principalId ? t.you : item.requested_by}</td>
        <td data-label={t.requestedAt}><time dateTime={item.requested_at}>{date.format(new Date(item.requested_at))}</time></td>
        <td data-label={t.status}>{item.approved ? t.approvedStatus : t.waiting}</td>
        <td><button type="button" disabled={busy} onClick={() => onReview(item.candidate_id, item.approval_id)}>{t.reviewVersion(item.target_version)}</button></td>
      </tr>)}</tbody>
    </table></div>}
  </section>;
}
