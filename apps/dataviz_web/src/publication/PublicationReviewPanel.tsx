import React, { useEffect, useId, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import { diff } from '../authoring/diff';
import { jsonEqual } from '../authoring/jsonEqual';
import { readReview, ReviewError } from './api';
import type { DataEvidence, PublicationReview, ReviewFetch, SourceEvidence } from './api';
import { publicationCopy } from './copy';
import './publication.css';

export interface PublicationReviewPanelProps {
  projectId: string;
  fetchReview: ReviewFetch;
  initialCandidateId?: string;
  locale: 'en' | 'es';
  onClose: () => void;
  requests?: (selectedId: string, busy: boolean, review: (candidateId: string) => void) => ReactNode;
}
type ReviewState = { status: 'idle' | 'loading' } | { status: 'ready'; review: PublicationReview } | { status: 'error'; reason: ReviewError['reason'] };
type Copy = typeof publicationCopy['en'] | typeof publicationCopy['es'];

function SourceCell({ source, t }: { source?: SourceEvidence; t: Copy }) {
  return source ? <><strong>{source.dataset_name}</strong><div>{t.rows}: {source.total_rows.toLocaleString()}</div><details><summary>{t.hashes}</summary><dl>{(['schema_sha256', 'logical_content_sha256', 'manifest_sha256'] as const).map((field) => <React.Fragment key={field}><dt>{t[field]}</dt><dd><code>{source[field]}</code></dd></React.Fragment>)}</dl></details></> : <>{t.missing}</>;
}
function DataStatus({ evidence, t }: { evidence: DataEvidence; t: Copy }) {
  return <><p>{t[evidence.status]}</p>{evidence.dataset_binding_sha256 && <details><summary>{t.hashes}</summary><code>{evidence.dataset_binding_sha256}</code></details>}</>;
}
function Inspection({ before, after, t }: { before: unknown; after: unknown; t: Copy }) {
  return <details><summary>{t.details}</summary><div className="dv-publication-pair"><div><h4>{t.before}</h4><pre>{JSON.stringify(before ?? null, null, 2)}</pre></div><div><h4>{t.after}</h4><pre>{JSON.stringify(after ?? null, null, 2)}</pre></div></div></details>;
}
type ReviewSnapshot = Pick<PublicationReview['diff']['target'], 'ir'>;
export function IRReview({ base, target, t }: { base: ReviewSnapshot | null; target: ReviewSnapshot; t: Copy }) {
  const semanticChanges = base ? diff(base.ir.semantic, target.ir.semantic).changes : [];
  return <section><h3>{t.ir}</h3>
    <h4>{t.semantic}</h4>
    {semanticChanges.length > 0 && <ul>{semanticChanges.map((change) => <li key={`${change.target}-${change.name}`}><strong>{change.name}</strong> · {change.target} · {t[change.kind]}<Inspection before={change.before} after={change.after} t={t} /></li>)}</ul>}
    <Inspection before={base?.ir.semantic} after={target.ir.semantic} t={t} />
    <h4>{t.presentation}</h4>
    <ul>{[...new Set([...(base?.ir.presentation.pages.map((page) => page.page_id) ?? []), ...target.ir.presentation.pages.map((page) => page.page_id)])].map((id) => {
      const before = base?.ir.presentation.pages.find((page) => page.page_id === id);
      const after = target.ir.presentation.pages.find((page) => page.page_id === id);
      if (jsonEqual(before, after)) { return null; }
      return <li key={id}><strong>{after?.display_name ?? before?.display_name ?? id}</strong> · {before ? after ? t.changed : t.removed : t.added}<Inspection before={before} after={after} t={t} /></li>;
    })}</ul>
    {(['semantic', 'presentation', 'interaction'] as const).map((section) => <details key={section}><summary>{t[section]} · {base && jsonEqual(base.ir[section], target.ir[section]) ? t.noChanges : t.changed}</summary><Inspection before={base?.ir[section]} after={target.ir[section]} t={t} /></details>)}
  </section>;
}
function ReviewEvidence({ review, t }: { review: PublicationReview; t: Copy }) {
  const { base, target, data_changes: changes } = review.diff;
  const names = [...new Set([...(base?.data.sources.map((source) => source.datasource) ?? []), ...target.data.sources.map((source) => source.datasource)])];
  return <>
    {review.published_version !== review.candidate.expected_published_version && <p role="alert">{t.stale}</p>}
    <dl className="dv-publication-versions"><dt>{t.base}</dt><dd>{base ? `v${base.version}` : t.initial}</dd><dt>{t.target}</dt><dd>v{target.version}</dd><dt>{t.current}</dt><dd>{review.published_version === null ? t.none : `v${review.published_version}`}</dd></dl>
    <section><h3>{t.data}</h3><div className="dv-publication-pair"><div><h4>{t.before}</h4>{base ? <DataStatus evidence={base.data} t={t} /> : <p>{t.initial}</p>}</div><div><h4>{t.after}</h4><DataStatus evidence={target.data} t={t} /></div></div>
      <p role={changes.comparison === 'unverifiable' ? 'alert' : undefined}>{changes.comparison === 'unverifiable' ? t.unverifiable : changes.comparison === 'initial' ? t.first : t.verified}</p>
      {names.length > 0 && <div className="dv-publication-table"><table><caption>{t.source}</caption><thead><tr><th scope="col">{t.source}</th><th scope="col">{t.changes}</th><th scope="col">{t.before}</th><th scope="col">{t.after}</th></tr></thead><tbody>{names.map((name) => {
        const change = changes.sources.find((item) => item.datasource === name);
        return <tr key={name}><th scope="row">{name}</th><td>{change ? <>{t[change.change]}{change.changed_fields.length > 0 && <ul>{change.changed_fields.map((field) => <li key={field}>{t[field]}</li>)}</ul>}</> : t.unverifiable}</td><td><SourceCell source={base?.data.sources.find((source) => source.datasource === name)} t={t} /></td><td><SourceCell source={target.data.sources.find((source) => source.datasource === name)} t={t} /></td></tr>;
      })}</tbody></table></div>}
    </section>
    <IRReview base={base} target={target} t={t} />
    <details><summary>{t.hashes}</summary><dl><dt>diff_sha256</dt><dd><code>{review.diff_sha256}</code></dd><dt>target_checksum</dt><dd><code>{review.candidate.target_checksum}</code></dd></dl></details>
  </>;
}

export function PublicationReviewEvidence({ review, locale = 'en' }: { review: PublicationReview; locale?: 'en' | 'es' }) {
  return <ReviewEvidence review={review} t={publicationCopy[locale]} />;
}

export function PublicationReviewPanel({ projectId, fetchReview, initialCandidateId = '', locale, onClose, requests }: PublicationReviewPanelProps) {
  const t = publicationCopy[locale];
  const id = useId();
  const heading = useRef<HTMLHeadingElement>(null);
  const [draft, setDraft] = useState(initialCandidateId);
  const [selection, setSelection] = useState({ attempt: 0, id: initialCandidateId });
  const [state, setState] = useState<ReviewState>({ status: initialCandidateId ? 'loading' : 'idle' });
  useEffect(() => {
    const opener = document.activeElement;
    heading.current?.focus();
    return () => { if (opener instanceof HTMLElement && opener.isConnected) { opener.focus(); } };
  }, []);
  useEffect(() => {
    if (!selection.id) { return; }
    const controller = new AbortController();
    setState({ status: 'loading' });
    const timeout = window.setTimeout(() => {
      controller.abort();
      setState({ reason: 'unavailable', status: 'error' });
    }, 30_000);
    void readReview(fetchReview, projectId, selection.id, controller.signal).then((review) => {
      if (!controller.signal.aborted) { setState({ review, status: 'ready' }); }
    }).catch((error: unknown) => {
      if (!controller.signal.aborted) { setState({ reason: error instanceof ReviewError ? error.reason : 'unavailable', status: 'error' }); }
    }).finally(() => { window.clearTimeout(timeout); });
    return () => { window.clearTimeout(timeout); controller.abort(); };
  }, [fetchReview, projectId, selection]);
  const review = (candidateId: string) => { setDraft(candidateId); setSelection(({ attempt }) => ({ attempt: attempt + 1, id: candidateId })); };
  return <section className="dv-publication-review" aria-labelledby={`${id}-heading`} onKeyDown={(event) => { if (event.key === 'Escape') { event.stopPropagation(); onClose(); } }}>
    <header><h2 id={`${id}-heading`} ref={heading} tabIndex={-1}>{t.title}</h2><button onClick={onClose} type="button">{t.close}</button></header>
    <p>{t.readonly}</p>
    {requests?.(selection.id, state.status === 'loading', review)}
    <form onSubmit={(event) => { event.preventDefault(); if (draft.trim()) { review(draft.trim()); } }}>
      <label htmlFor={`${id}-candidate`}>{t.id}</label><input autoComplete="off" id={`${id}-candidate`} maxLength={256} value={draft} onChange={(event) => setDraft(event.target.value)} />
      <button disabled={!draft.trim() || state.status === 'loading'} type="submit">{t.review}</button>
    </form>
    {state.status === 'loading' && <p role="status" aria-busy="true">{t.loading}</p>}
    {state.status === 'error' && <div role="alert"><p>{t[state.reason]}</p><button onClick={() => setSelection({ ...selection, attempt: selection.attempt + 1 })} type="button">{t.retry}</button></div>}
    {state.status === 'ready' && <ReviewEvidence review={state.review} t={t} />}
  </section>;
}
