import { useEffect, useId, useRef, useState } from 'react';
import type { ReviewFetch } from '../publication/api';
import { IRReview } from '../publication/PublicationReviewPanel';
import { publicationCopy } from '../publication/copy';
import { diffCanonicalAuthoring } from './diff';
import { ProposalChange } from './ProposalChange';
import { decideAgentProposal, ProposalError, readAgentProposal, readAgentProposals } from './proposalApi';
import type { ListedProposal, ProposalDecision, ProposalDetail } from './proposalApi';
import { proposalCopy } from './proposalCopy';
import './proposals.css';

interface Props {
  projectId: string;
  fetchReview: ReviewFetch;
  principalId: string;
  locale: 'en' | 'es';
  onApplied: () => void;
}

type Load<T> = { status: 'loading' } | { status: 'ready'; value: T } | { status: 'error'; reason: ProposalError['reason'] | 'uncertain' };

function failure(error: unknown): ProposalError['reason'] {
  return error instanceof ProposalError ? error.reason : 'unavailable';
}

function ProposalPreview({ item, projectId, fetchReview, principalId, locale, busy, onBusy, onApplied, onBack }: Props & {
  item: ListedProposal; busy: boolean; onBusy: (busy: boolean) => void; onBack: (rejected: boolean) => void;
}) {
  const t = proposalCopy[locale];
  const [state, setState] = useState<Load<ProposalDetail>>({ status: 'loading' });
  const [destructive, setDestructive] = useState(false);
  const [highCost, setHighCost] = useState(false);
  const mutation = useRef<AbortController | null>(null);
  useEffect(() => {
    const pending = new AbortController();
    readAgentProposal(fetchReview, projectId, item, pending.signal).then((value) => {
      if (!pending.signal.aborted) { setState({ status: 'ready', value }); }
    }).catch((error: unknown) => {
      if (!pending.signal.aborted) { setState({ status: 'error', reason: failure(error) }); }
    });
    return () => { pending.abort(); mutation.current?.abort(); };
  }, [fetchReview, projectId, item]);

  const decide = async (decision: ProposalDecision) => {
    if (mutation.current || state.status !== 'ready') { return; }
    const pending = new AbortController();
    mutation.current = pending;
    onBusy(true);
    try {
      const draft = await decideAgentProposal(fetchReview, state.value, decision, pending.signal);
      if (pending.signal.aborted) { return; }
      if (draft) { onApplied(); } else { onBack(true); }
    } catch (error) {
      const reason = failure(error);
      if (!pending.signal.aborted) { setState({ status: 'error', reason: reason === 'denied' || reason === 'conflict' ? reason : 'uncertain' }); }
    }
    if (!pending.signal.aborted) { onBusy(false); }
  };
  if (state.status === 'loading') { return <p role="status">{t.previewLoading}</p>; }
  if (state.status === 'error') { return <div role="alert"><p>{t[state.reason]}</p><button type="button" onClick={() => onBack(false)}>{t.reload}</button></div>; }
  const detail = state.value;
  const other = principalId.startsWith('agent:') || (detail.origin === 'external_agent' && detail.author === principalId);
  const canApprove = detail.current && !other;
  const changes = diffCanonicalAuthoring(detail.base, detail.candidate);
  return <>
    <strong>{detail.message || detail.proposal_id}</strong>
    <p>{t.author}: {detail.author} · {t.base}: v{detail.base_version}</p>
    {changes.length > 0 && <div className="dv-proposal-changes">{changes.map((change) => (
      <ProposalChange key={change.id} kind={change.kind}>{change.label} · {change.section}</ProposalChange>
    ))}</div>}
    <IRReview base={{ ir: detail.base }} target={{ ir: detail.candidate }} t={publicationCopy[locale]} />
    <p role={canApprove ? undefined : 'alert'}>{detail.current ? other ? t.other : t.draft : t.stale}</p>
    {canApprove && detail.destructive && <label><input type="checkbox" checked={destructive} disabled={busy} onChange={(event) => setDestructive(event.target.checked)} /> {t.destructive}</label>}
    {canApprove && detail.high_cost && <label><input type="checkbox" checked={highCost} disabled={busy} onChange={(event) => setHighCost(event.target.checked)} /> {t.highCost}</label>}
    <footer>
      <button type="button" disabled={busy} onClick={() => { void decide({ action: 'reject' }); }}>{t.reject}</button>
      <button type="button" disabled={!canApprove || busy || (detail.destructive && !destructive) || (detail.high_cost && !highCost)}
        onClick={() => { void decide({ action: 'approve', destructive, highCost }); }}>{t.approve}</button>
    </footer>
    {busy && <p role="status">{t.saving}</p>}
  </>;
}

function showDialog(dialog: HTMLDialogElement | null) {
  if (!dialog) { return; }
  dialog.showModal();
  return () => dialog.close();
}

export default function AgentProposals(props: Props) {
  const { fetchReview, projectId, locale } = props;
  const t = proposalCopy[locale];
  const headingId = useId();
  const heading = useRef<HTMLHeadingElement>(null);
  const [state, setState] = useState<Load<ListedProposal[]>>({ status: 'loading' });
  const [revision, setRevision] = useState(0);
  const [open, setOpen] = useState(false);
  const [selected, setSelected] = useState<ListedProposal>();
  const [busy, setBusy] = useState(false);
  const [rejected, setRejected] = useState(false);
  useEffect(() => {
    const pending = new AbortController();
    readAgentProposals(fetchReview, projectId, pending.signal).then((value) => {
      if (!pending.signal.aborted) { setState({ status: 'ready', value }); }
    }).catch((error: unknown) => {
      if (!pending.signal.aborted) { setState({ status: 'error', reason: failure(error) }); }
    });
    return () => pending.abort();
  }, [fetchReview, projectId, revision]);
  useEffect(() => { heading.current?.focus(); }, [open, selected, revision]);
  const reload = (afterReject = false) => {
    setRejected(afterReject);
    setSelected(undefined);
    setState({ status: 'loading' });
    setRevision((value) => value + 1);
  };
  if (!open && state.status === 'error' && state.reason === 'unsupported') { return null; }
  const pending = state.status === 'ready' ? state.value.filter((item) => item.status === 'pending').length : 0;
  const date = new Intl.DateTimeFormat(locale, { dateStyle: 'medium', timeStyle: 'short' });
  return <>
    <button className="dv-agent-review-trigger" type="button" aria-haspopup="dialog" aria-expanded={open} onClick={() => { setOpen(true); reload(); }}>
      {t.title}{pending > 0 && ` (${t.pendingCount(pending === 50 ? '50+' : String(pending))})`}
    </button>
    {open && <dialog ref={showDialog} aria-labelledby={headingId} className="dv-publication-review dv-agent-review"
      onKeyDown={(event) => event.stopPropagation()}
      onCancel={(event) => { event.preventDefault(); if (!busy) { setOpen(false); } }}>
      <header>
        <h2 ref={heading} tabIndex={-1} id={headingId}>{selected ? t.preview : t.title}</h2>
        {selected && <button type="button" disabled={busy} onClick={() => reload()}>{t.back}</button>}
        <button type="button" disabled={busy} onClick={() => setOpen(false)}>{publicationCopy[locale].close}</button>
      </header>
      {selected ? <ProposalPreview {...props} item={selected} busy={busy} onBusy={setBusy} onBack={reload}
        onApplied={() => { setOpen(false); reload(); props.onApplied(); }} /> : <>
        {rejected && <p role="status">{t.saved}</p>}
        {state.status === 'loading' && <p role="status">{t.loading}</p>}
        {state.status === 'error' && <div role="alert"><p>{t[state.reason]}</p>
          {state.reason !== 'denied' && state.reason !== 'unsupported' && <button type="button" onClick={() => reload()}>{publicationCopy[locale].retry}</button>}
        </div>}
        {state.status === 'ready' && (state.value.length === 0 ? <p>{t.empty}</p> : <div className="dv-publication-table dv-publication-requests"><table>
          <thead><tr><th scope="col">{t.proposal}</th><th scope="col">{t.author}</th><th scope="col">{t.date}</th><th scope="col">{t.base}</th><th scope="col">{t.status}</th><td /></tr></thead>
          <tbody>{state.value.map((item) => <tr key={item.proposal_id}>
            <th scope="row">{item.message || item.proposal_id}</th>
            <td data-label={t.author}>{item.author}</td>
            <td data-label={t.date}><time dateTime={item.created_at}>{date.format(new Date(item.created_at))}</time></td>
            <td data-label={t.base}>v{item.base_version}</td>
            <td data-label={t.status}>{t[item.status]}</td>
            <td>{item.status === 'pending' && <button type="button" onClick={() => setSelected(item)}>{t.preview}</button>}</td>
          </tr>)}</tbody>
        </table></div>)}
      </>}
    </dialog>}
  </>;
}
