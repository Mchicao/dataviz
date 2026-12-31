import { useEffect, useId, useMemo, useRef, useState } from 'react';
import type { MouseEvent } from 'react';
import { usePanelFocus } from '../usePanelFocus';
import { useReturnFocus } from '../useReturnFocus';
import { WorkspaceApi } from '../workspaces/api';
import type { DataRole } from '../workspaces/api';
import { ConnectionsApi } from './api';
import { connectionCopy } from './copy';
import type { ConnectionsLocale } from './copy';
import type { MigratedReport } from './migrated';
import { MigrationNotes } from './MigrationNotes';
import { ImportRun } from './importRun';
import type { ImportNotice, ImportPhase } from './importRun';
import { readPendingImport, savePendingImport } from './pendingImport';
import type { PendingImport } from './pendingImport';
import { useStagedUpload } from './stagedUpload';
import { UPLOAD_EXTENSIONS, UploadApi, fileProblem } from './upload';
import type { UploadedSource } from './upload';
import { rejectsFile, uploadError } from './uploadError';
import { Elapsed, fileSize } from './UploadProgress';
import './connections.css';

export interface ImportPanelProps {
  apiBaseUrl: string;
  projectId: string;
  pendingKey: string;
  projectHref: string;
  projectsHref: string;
  fetchImpl: typeof fetch;
  getAccessToken: () => Promise<string>;
  canManageConnections: boolean;
  locale: ConnectionsLocale;
  onBusyChange: (busy: boolean) => void;
  onImported?: () => void;
  onOpenDraft: (connections: boolean) => void;
  onClose: () => void;
}

const NO_REPORT: MigratedReport = { sources: [], warnings: [], advice: [], tablesWithCode: 0 };

function ImportResult({ name, ...props }: Omit<ImportPanelProps, 'onBusyChange' | 'onClose' | 'onImported' | 'pendingKey'> & { name: string }) {
  const { apiBaseUrl, projectId, fetchImpl, getAccessToken, canManageConnections, locale, onOpenDraft } = props;
  const copy = connectionCopy(locale).upload;
  const heading = useRef<HTMLHeadingElement>(null);
  const [report, setReport] = useState(NO_REPORT);
  const [roles, setRoles] = useState<DataRole[]>([]);
  const [incomplete, setIncomplete] = useState(false);
  const [review, setReview] = useState(0);
  useEffect(() => { if (document.activeElement?.contains(heading.current)) { heading.current?.focus(); } }, []);
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const config = { apiBaseUrl, fetchImpl, getAccessToken, projectId };
    if (canManageConnections) {
      new ConnectionsApi(config).migratedReport(signal).then((value) => { if (!signal.aborted) { setReport(value); } })
        .catch(() => { if (!signal.aborted) { setIncomplete(true); } });
    } else {
      new ConnectionsApi(config).discover(signal).then((state) => {
        if (signal.aborted) { return; }
        if (state.migration_review === undefined) { setIncomplete(true); } else { setReview(state.migration_review); }
      })
        .catch(() => { if (!signal.aborted) { setIncomplete(true); } });
    }
    new WorkspaceApi(config).listDataRoles(projectId, signal).then((value) => { if (!signal.aborted) { setRoles(value); } })
      .catch((error: { status?: number }) => { if (!signal.aborted && error.status !== 403 && error.status !== 404) { setIncomplete(true); } });
    return () => controller.abort();
  }, [apiBaseUrl, fetchImpl, getAccessToken, projectId, canManageConnections]);
  const tables = report.sources.filter((source) => source.status !== 'unsupported' && source.status !== 'loaded').length;
  const empty = roles.filter((role) => role.members.length === 0).map((role) => role.role);
  const open = (connections: boolean) => (event: MouseEvent) => {
    if (!event.ctrlKey && !event.metaKey && !event.shiftKey && !event.altKey) { onOpenDraft(connections); }
  };
  return <>
    <h3 ref={heading} tabIndex={-1}>{copy.done}</h3>
    <p role="status">{copy.saved(name)}</p>
    {incomplete && <p role="alert">{canManageConnections ? copy.incomplete : copy.reviewUnknown}</p>}
    {review > 0 && <p>{copy.askOwner(review)}</p>}
    <MigrationNotes warnings={report.warnings} advice={report.advice} locale={locale} />
    {tables > 0 && <p>{copy.pendingTables(tables)} <a href={props.projectHref} onClick={open(true)}>{copy.openConnections}</a></p>}
    {empty.length > 0 && <p>{copy.pendingRoles(empty)} <a href={props.projectsHref}>{copy.openProjects}</a></p>}
    <a className="dv-button-primary" href={props.projectHref} onClick={open(false)}>{copy.openDraft}</a>
  </>;
}

export default function ImportPanel({ onBusyChange, onClose, onImported, pendingKey, ...props }: ImportPanelProps) {
  const { apiBaseUrl, projectId, fetchImpl, locale } = props;
  const copy = connectionCopy(locale).upload;
  const id = useId();
  const api = useMemo(() => new UploadApi(fetchImpl, apiBaseUrl, projectId), [fetchImpl, apiBaseUrl, projectId]);
  const panel = usePanelFocus<HTMLElement>(true, 'h2');
  const [form, returnFocus] = useReturnFocus<HTMLFormElement>();
  const input = useRef<HTMLInputElement>(null);
  const [file, setFile] = useState<File | null>(null);
  const [pending, setPending] = useState(() => readPendingImport(pendingKey));
  const [taken, setTaken] = useState(false);
  const [check, setCheck] = useState<'checking' | 'ready' | 'failed'>('checking');
  const [phase, setPhase] = useState<ImportPhase | null>(null);
  const [ahead, setAhead] = useState(0);
  const [stopping, setStopping] = useState(false);
  const [notice, setNotice] = useState<ImportNotice | null>(null);
  const [problem, setProblem] = useState<{ code: string; message: string } | null>(null);
  const [imported, setImported] = useState('');
  const work = useRef<ImportRun | null>(null);
  const busy = phase !== null;
  const { staged, state: uploadState } = useStagedUpload<UploadedSource>(
    (next, signal) => api.upload(next, signal),
    (uploaded) => api.deleteUpload(uploaded.source_key),
    api,
  );

  const follow = (subject: File | PendingImport) => new ImportRun(api, subject, {
    onNotice: (value) => {
      setNotice((shown) => value ?? (shown === 'offline' ? null : shown));
      if (value === 'cancelFailed') { setStopping(false); }
    },
    onPhase: (value, jobs) => { setPhase(value); setAhead(jobs); },
    onStart: (start) => savePendingImport(pendingKey, { start, name: subject.name }),
    onJob: (job) => { savePendingImport(pendingKey, job ? { id: job, name: subject.name } : null); },
  }, subject instanceof File ? staged : undefined);
  useEffect(() => {
    if (pending) {
      work.current = follow(pending);
      void run(pending);
    }
    return () => work.current?.dispose();
  }, [api]);
  useEffect(() => {
    if (pending || imported || check !== 'checking') { return; }
    const controller = new AbortController();
    api.hasContent(controller.signal).then((value) => { if (!controller.signal.aborted) { setTaken(value); setCheck('ready'); } })
      .catch(() => { if (!controller.signal.aborted) { setCheck('failed'); } });
    return () => controller.abort();
  }, [api, pending, imported, check]);
  useEffect(() => { onBusyChange(busy); }, [busy, onBusyChange]);
  const handledError = useRef<unknown>(null);
  useEffect(() => {
    if (busy || uploadState.status !== 'failed' || !uploadState.error || handledError.current === uploadState.error) { return; }
    handledError.current = uploadState.error;
    const { code, message } = uploadError(uploadState.error);
    if (code === 'CANCELLED' || (uploadState.error instanceof DOMException && uploadState.error.name === 'AbortError')) { return; }
    setProblem({ code, message });
    if (rejectsFile(code)) {
      staged.discard();
      setFile(null);
      work.current = null;
      if (input.current) { input.current.value = ''; }
    }
  }, [busy, uploadState, staged]);

  const choose = (files: FileList | File[] | null | undefined) => {
    if (busy || taken || check === 'failed' || !files || files.length === 0) { return; }
    setNotice(null);
    const [next] = files;
    const code = files.length > 1 ? 'MULTIPLE_FILES' : fileProblem(next);
    setFile(code ? null : next);
    setPending(null);
    if (code) { staged.discard(); } else { staged.pick(next); }
    work.current = code ? null : follow(next);
    setProblem(code ? { code, message: '' } : null);
  };

  const run = async (subject: File | PendingImport) => {
    const current = work.current;
    setProblem(null);
    setNotice(null);
    const outcome = await current?.start();
    if (!outcome || work.current !== current) { return; }
    const kept = !(subject instanceof File) && readPendingImport(pendingKey) !== null;
    if (!kept) { setPending(null); }
    const rejected = outcome.status === 'failed' && rejectsFile(outcome.code);
    if (outcome.status === 'failed') { setProblem({ code: outcome.code, message: outcome.message }); }
    if (rejected) { staged.discard(); setFile(null); work.current = null; if (input.current) { input.current.value = ''; } }
    if (outcome.status === 'completed') { setImported(subject.name); onImported?.(); }
    setNotice(outcome.status === 'cancelled' || outcome.status === 'unknown' ? outcome.status : null);
    setPhase(null);
    setStopping(false);
    returnFocus(rejected || !(subject instanceof File || kept) ? 'input[type="file"]' : 'button[type="submit"]');
  };

  const subject = file ?? pending;
  const blocked = (taken || check === 'failed') && !busy;
  const canStart = !blocked && (check === 'ready' || Boolean(pending));
  const code = taken ? 'IDEMPOTENCY_CONFLICT' : check === 'failed' ? 'CHECK_FAILED' : problem?.code;
  const known = code && Object.hasOwn(copy.errors, code);
  const errorText = code && (known ? copy.errors[code] : copy.unknown);
  const detail = !known && problem?.message;
  return <section className="dv-connections dv-import" role="dialog" ref={panel} aria-labelledby={`${id}-title`}
    onDragOver={(event) => { event.preventDefault(); }}
    onDrop={(event) => {
      event.preventDefault();
      if (busy || imported) { return; }
      const { files } = event.dataTransfer;
      if (input.current && files instanceof FileList) { input.current.files = files; }
      choose(files);
    }}
    onKeyDown={(event) => {
      if (event.key === 'Escape' && !busy && !event.defaultPrevented && !event.nativeEvent.isComposing) { event.stopPropagation(); onClose(); }
    }}>
    <div className="dv-connections-heading">
      <h2 id={`${id}-title`} tabIndex={-1}>{copy.heading}</h2>
      {!busy && <button type="button" className="dv-button-secondary" onClick={onClose}>{copy.close}</button>}
    </div>
    {imported ? <ImportResult {...props} name={imported} /> : <form ref={form} onSubmit={(event) => {
      event.preventDefault();
      if (subject && !busy && canStart) { void run(subject); }
    }}>
      <label htmlFor={`${id}-file`}>{copy.file}</label>
      <input ref={input} id={`${id}-file`} type="file" accept={UPLOAD_EXTENSIONS.join(',')} disabled={busy || blocked}
        aria-describedby={`${id}-help${errorText ? ` ${id}-error` : ''}`} aria-invalid={problem !== null && !file}
        onChange={(event) => choose(event.target.files)} />
      <p id={`${id}-help`}>{copy.help}</p>
      <p>{copy.rules}</p>
      {pending && <p>{pending.name}</p>}
      <p role="status">{phase ? copy.phases[phase] : file && (uploadState.status === 'uploading'
        ? `${copy.selected(file.name, fileSize(file.size, locale))} · ${connectionCopy(locale).uploadingFile}`
        : uploadState.status === 'ready'
          ? `${copy.selected(file.name, fileSize(file.size, locale))} · ${connectionCopy(locale).fileReady}`
          : copy.selected(file.name, fileSize(file.size, locale)))}</p>
      <p role="status">{phase === 'waiting' && ahead > 0 && copy.ahead(ahead)}</p>
      <p role="status">{notice && copy.notices[notice]}</p>
      {busy && <>
        <progress aria-label={copy.heading} />
        <Elapsed key={phase === 'uploading' ? 'upload' : 'migration'} locale={locale} />
      </>}
      {errorText && <div role="alert" id={`${id}-error`}><p>{errorText}{code === 'IDEMPOTENCY_CONFLICT' && <> <a href={props.projectsHref}>{copy.openProjects}</a></>}</p>{detail && !blocked && <p lang="en">{detail}</p>}</div>}
      <div className="dv-migrated-row">
        {check === 'failed' && <button type="button" onClick={() => setCheck('checking')}>{copy.retry}</button>}
        <button type="submit" className="dv-button-primary" disabled={!subject || !canStart} aria-disabled={busy}>{problem && subject ? copy.retry : copy.start}</button>
        {busy && <button type="button" className="dv-button-secondary" aria-disabled={stopping} onClick={() => { if (!stopping) { setStopping(true); work.current?.cancel(); } }}>{stopping ? copy.cancelling : copy.cancel}</button>}
      </div>
    </form>}
  </section>;
}
