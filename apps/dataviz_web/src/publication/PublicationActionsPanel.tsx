import { useEffect, useId, useRef, useState } from 'react';
import { PublicationReviewEvidence, PublicationReviewPanel } from './PublicationReviewPanel';
import type { PublicationReviewPanelProps } from './PublicationReviewPanel';
import { PublicationRequests } from './PublicationRequests';
import { ReviewError } from './api';
import { activatePublication, approvePublication, readGovernedReview, samePublicationReview } from './actions';
import type { GovernedPublicationReview, PublicationApproval, PublicationPrincipal, PublicationRecord } from './actions';
import { publicationActionCopy } from './actionCopy';
import { publicationCopy } from './copy';

interface PublicationActionPermissions {
  readonly canRequest: boolean;
  readonly canApprove: boolean;
  readonly canActivate: boolean;
  readonly canRollback: boolean;
}
export interface PublicationActionsPanelProps extends Omit<PublicationReviewPanelProps, 'locale' | 'requests'> {
  readonly locale?: 'en' | 'es';
  readonly contextKey: string | number | symbol;
  readonly principal?: PublicationPrincipal;
  readonly permissions: PublicationActionPermissions;
  readonly onActivated: (record: PublicationRecord, signal: AbortSignal) => void | Promise<void>;
}
type VerifiedProps = PublicationActionsPanelProps & { principal: PublicationPrincipal; isCurrentContext: () => boolean };
type Action = 'approve' | 'activate';
type Failure = ReviewError['reason'] | 'cancelled';
interface Operation {
  readonly controller: AbortController;
  readonly timer: number;
  sent?: Action;
  activationApprovalId?: string;
  saved?: boolean;
}

export function PublicationActionsPanel(props: PublicationActionsPanelProps) {
  const { projectId, initialCandidateId, contextKey, fetchReview, permissions: p, principal } = props;
  const dependencies = [projectId, initialCandidateId, contextKey, fetchReview, principal?.id, principal?.tenantId, principal?.organizationId, p.canRequest, p.canApprove, p.canActivate, p.canRollback];
  const context = useRef({ dependencies, revision: 0 });
  if (dependencies.some((value, index) => value !== context.current.dependencies[index])) {
    context.current = { dependencies, revision: context.current.revision + 1 };
  }
  if (!principal || !(p.canApprove || p.canActivate || p.canRollback)) {
    const locale = props.locale ?? 'en';
    const requests: PublicationReviewPanelProps['requests'] = principal && p.canRequest && !initialCandidateId
      ? (selectedId, busy, review) => <PublicationRequests projectId={projectId} fetchReview={fetchReview} principalId={principal.id} locale={locale}
          revision="" selectedId={selectedId} busy={busy} onReview={review} />
      : undefined;
    return <PublicationReviewPanel key={context.current.revision} projectId={projectId} initialCandidateId={initialCandidateId} fetchReview={fetchReview} locale={locale} onClose={props.onClose} requests={requests} />;
  }
  const revision = context.current.revision;
  return <ActionsSession key={revision} {...props} principal={principal} isCurrentContext={() => context.current.revision === revision} />;
}

function ActionsSession({ projectId, initialCandidateId = '', fetchReview, principal, permissions, locale = 'en', onClose, onActivated, isCurrentContext }: VerifiedProps) {
  const t = publicationActionCopy[locale];
  const r = publicationCopy[locale];
  const id = useId();
  const heading = useRef<HTMLHeadingElement>(null);
  const operation = useRef<Operation | null>(null);
  const reloadHost = useRef(onActivated);
  reloadHost.current = onActivated;
  const [draft, setDraft] = useState(initialCandidateId);
  const [selection, setSelection] = useState<{ id: string; attempt: number; approvalId: string | null }>({ approvalId: null, attempt: 0, id: initialCandidateId });
  const [review, setReview] = useState<GovernedPublicationReview | null>(null);
  const [busy, setBusy] = useState<'review' | Action | 'reload' | null>(null);
  const [error, setError] = useState<Failure | null>(null);
  const [blocked, setBlocked] = useState(false);
  const [approval, setApproval] = useState<PublicationApproval | null>(null);
  const [approvalId, setApprovalId] = useState('');
  const [approveConfirmed, setApproveConfirmed] = useState(false);
  const [activateConfirmed, setActivateConfirmed] = useState(false);
  const [retryApprovalId, setRetryApprovalId] = useState<string | null>(null);
  const [result, setResult] = useState<PublicationRecord | null>(null);
  const [reloadFailed, setReloadFailed] = useState(false);

  function dispose() {
    const current = operation.current;
    if (current) { window.clearTimeout(current.timer); current.controller.abort(); operation.current = null; }
    return current;
  }
  function cancel(reason: Failure = 'cancelled') {
    const current = dispose();
    if (current?.sent === 'activate' && current.activationApprovalId && !current.saved) { setRetryApprovalId(current.activationApprovalId); }
    setApproveConfirmed(false); setActivateConfirmed(false); setBusy(null);
    if (current?.saved) { setReloadFailed(true); }
    else { setError(reason); }
  }
  function begin(): Operation {
    const controller = new AbortController();
    const current: Operation = { controller, timer: window.setTimeout(() => {
      if (operation.current === current) { cancel('unavailable'); }
    }, 30_000) };
    operation.current = current;
    return current;
  }
  function active(current: Operation) { return isCurrentContext() && operation.current === current && !current.controller.signal.aborted; }
  function finish(current: Operation) {
    window.clearTimeout(current.timer);
    if (active(current)) { operation.current = null; setBusy(null); }
  }
  useEffect(() => {
    const opener = document.activeElement;
    heading.current?.focus();
    return () => { dispose(); if (opener instanceof HTMLElement && opener.isConnected) { opener.focus(); } };
  }, []);
  useEffect(() => {
    if (!selection.id) { return; }
    setReview(null); setApproval(null); setApprovalId(selection.approvalId ?? ''); setResult(null); setRetryApprovalId(null);
    setApproveConfirmed(false); setActivateConfirmed(false); setError(null); setBlocked(false); setReloadFailed(false); setBusy('review');
    const current = begin();
    void readGovernedReview(fetchReview, projectId, selection.id, principal, current.controller.signal).then((value) => {
      if (active(current)) { setReview(value); }
    }).catch((error_: unknown) => {
      if (active(current)) { setError(error_ instanceof ReviewError ? error_.reason === 'denied' ? 'not_found' : error_.reason : 'unavailable'); }
    }).finally(() => { finish(current); });
    return () => { dispose(); };
  }, [selection]);

  const stale = review !== null && review.published_version !== review.candidate.expected_published_version;
  const approved = Boolean(approval ?? selection.approvalId);
  const selfApproval = review?.candidate.requested_by === principal.id;
  const canActivate = review?.candidate.kind === 'rollback' ? permissions.canRollback : permissions.canActivate;
  const disabled = Boolean(busy || blocked || stale || result || !review);

  async function reloadCanonical(record: PublicationRecord, current: Operation) {
    try {
      await reloadHost.current(record, current.controller.signal);
      if (active(current)) { setReloadFailed(false); }
    } catch { if (active(current)) { setReloadFailed(true); } }
  }
  function submit(action: Action) {
    if (!isCurrentContext() || operation.current || disabled || !review) { return; }
    if (action === 'approve' ? !permissions.canApprove || selfApproval || !approveConfirmed || approved || Boolean(retryApprovalId)
      : !canActivate || !activateConfirmed || !approvalId.trim() || approvalId.length > 200) { return; }
    const selectedApprovalId = retryApprovalId ?? approvalId.trim();
    setApproveConfirmed(false); setActivateConfirmed(false); setError(null); setBusy(action);
    const current = begin();
    if (action === 'activate') { current.activationApprovalId = selectedApprovalId; }
    const save = async () => {
      if (!(action === 'activate' && retryApprovalId)) {
        const fresh = await readGovernedReview(fetchReview, projectId, review.candidate.id, principal, current.controller.signal);
        if (!active(current)) { return; }
        if (!samePublicationReview(review, fresh) || fresh.published_version !== fresh.candidate.expected_published_version) { throw new ReviewError('stale'); }
      }
      if (!active(current)) { return; }
      current.sent = action;
      if (action === 'approve') {
        const saved = await approvePublication(fetchReview, review, principal, current.controller.signal);
        if (active(current)) { setApproval(saved); setApprovalId(saved.id); }
      } else {
        const saved = await activatePublication(fetchReview, review, principal, selectedApprovalId, current.controller.signal, approval ?? undefined);
        if (!active(current)) { return; }
        current.saved = true;
        setResult(saved); setRetryApprovalId(null);
        await reloadCanonical(saved, current);
      }
    };
    void save().catch((error_: unknown) => {
      if (!active(current)) { return; }
      const reason = error_ instanceof ReviewError ? error_.reason : 'unavailable';
      setError(reason);
      if (reason === 'denied' || reason === 'stale') { setBlocked(true); setRetryApprovalId(null); }
      else if (reason === 'approval_rejected') { setApproval(null); setRetryApprovalId(null); }
      else if (current.sent === 'activate') { setRetryApprovalId(selectedApprovalId); }
    }).finally(() => { finish(current); });
  }
  function selectCandidate(candidateId: string, savedApprovalId: string | null = null) {
    if (operation.current || !candidateId) { return; }
    setDraft(candidateId); setReview(null); setApproveConfirmed(false); setActivateConfirmed(false);
    setSelection({ approvalId: savedApprovalId, attempt: selection.attempt + 1, id: candidateId });
  }
  function close() { dispose(); onClose(); }

  return <section className="dv-publication-review" aria-labelledby={`${id}-heading`} onKeyDown={(event) => { if (event.key === 'Escape') { event.stopPropagation(); close(); } }}>
    <header><h2 id={`${id}-heading`} ref={heading} tabIndex={-1}>{t.title}</h2><button onClick={close} type="button">{r.close}</button></header>
    {!initialCandidateId && <PublicationRequests projectId={projectId} fetchReview={fetchReview} principalId={principal.id} locale={locale}
      revision={`${approval?.id ?? ''}:${result?.id ?? ''}`} selectedId={selection.id} busy={Boolean(busy)} onReview={selectCandidate} />}
    <details open={initialCandidateId ? true : undefined}><summary>{t.manual}</summary>
      <form onSubmit={(event) => { event.preventDefault(); selectCandidate(draft.trim()); }}>
        <label htmlFor={`${id}-candidate`}>{r.id}</label><input id={`${id}-candidate`} autoComplete="off" maxLength={256} disabled={Boolean(busy)} value={draft} onChange={(event) => setDraft(event.target.value)} />
        <button type="submit" disabled={Boolean(busy) || !draft.trim()}>{review ? t.reload : r.review}</button>
      </form>
    </details>
    {busy && <div role="status" aria-busy="true"><p>{busy === 'review' ? r.loading : t.pending}</p><button type="button" onClick={() => cancel()}>{t.cancel}</button></div>}
    {error && <p role="alert">{t[error]}</p>}
    {review && <>
      <dl><dt>{r.id}</dt><dd><code>{review.candidate.id}</code></dd><dt>{t.kind}</dt><dd>{review.candidate.kind === 'rollback' ? t.rollbackKind : t.publishKind}</dd></dl>
      <PublicationReviewEvidence review={review} locale={locale} />
      <section className="dv-publication-actions" aria-label={t.title}>
        {permissions.canApprove && <fieldset disabled={disabled || selfApproval || approved || Boolean(retryApprovalId)}>
          <legend>{t.approve}</legend>
          {selfApproval ? <p>{t.selfApproval}</p> : selection.approvalId && !approval && <p>{t.approved}</p>}
          <label><input type="checkbox" checked={approveConfirmed} onChange={(event) => setApproveConfirmed(event.target.checked)} />{t.approveConfirm}</label>
          <button type="button" disabled={!approveConfirmed} onClick={() => { void submit('approve'); }}>{t.approve}</button>
        </fieldset>}
        {approval && <div role="status"><h3>{t.approved}</h3><dl><dt>{t.approvalId}</dt><dd><code>{approval.id}</code></dd><dt>{t.approver}</dt><dd>{approval.approved_by}</dd><dt>{t.savedAt}</dt><dd><time dateTime={approval.approved_at}>{approval.approved_at}</time></dd></dl></div>}
        {canActivate && <fieldset disabled={disabled}>
          <legend>{review.candidate.kind === 'rollback' ? t.rollback : t.activate}</legend>
          <label htmlFor={`${id}-approval`}>{t.approvalId}</label>
          <input id={`${id}-approval`} autoComplete="off" maxLength={200} readOnly={Boolean(retryApprovalId) || Boolean(approval)} value={approvalId} onChange={(event) => { setApprovalId(event.target.value); setActivateConfirmed(false); }} />
          {retryApprovalId && <p>{t.uncertain}</p>}
          <label><input type="checkbox" checked={activateConfirmed} onChange={(event) => setActivateConfirmed(event.target.checked)} />{t.activateConfirm}</label>
          <button type="button" disabled={!activateConfirmed || !approvalId.trim()} onClick={() => { void submit('activate'); }}>{retryApprovalId ? t.retryActivation : review.candidate.kind === 'rollback' ? t.rollback : t.activate}</button>
        </fieldset>}
        {result && <div role="status"><h3>{t.activated}</h3><dl><dt>{t.recordId}</dt><dd><code>{result.id}</code></dd><dt>{r.target}</dt><dd>v{result.target_version}</dd><dt>{t.approvalId}</dt><dd><code>{result.approval_id}</code></dd><dt>{t.approver}</dt><dd>{result.approved_by}</dd><dt>{t.activatedBy}</dt><dd>{result.published_by}</dd><dt>{t.savedAt}</dt><dd><time dateTime={result.published_at}>{result.published_at}</time></dd></dl></div>}
        {reloadFailed && result && <div role="alert"><p>{t.reloadFailed}</p><button type="button" disabled={Boolean(busy)} onClick={() => {
          if (operation.current) { return; }
          setBusy('reload'); const current = begin();
          current.saved = true;
          void reloadCanonical(result, current).finally(() => { finish(current); });
        }}>{t.reloadProject}</button></div>}
      </section>
    </>}
  </section>;
}
