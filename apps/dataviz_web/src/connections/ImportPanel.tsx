import { useEffect, useId, useMemo, useRef, useState } from 'react';
import type { FormEvent, MouseEvent } from 'react';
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
import { UPLOAD_EXTENSIONS, UploadApi, fileProblem } from './upload';
import { rejectsFile } from './uploadError';
import { Elapsed, fileSize } from './UploadProgress';
import './connections.css';

export interface ImportPanelProps {
  apiBaseUrl: string;
  projectId: string;
  projectHref: string;
  projectsHref: string;
  fetchImpl: typeof fetch;
  getAccessToken: () => Promise<string>;
  canManageConnections: boolean;
  locale: ConnectionsLocale;
  onBusyChange: (busy: boolean) => void;
  onOpenDraft: (connections: boolean) => void;
  onClose: () => void;
}

const NO_REPORT: MigratedReport = { sources: [], warnings: [], advice: [] };

function ImportResult({ name, ...props }: Omit<ImportPanelProps, 'onBusyChange' | 'onClose'> & { name: string }) {
  const { apiBaseUrl, projectId, fetchImpl, getAccessToken, canManageConnections, locale, onOpenDraft } = props;
  const copy = connectionCopy(locale).upload;
  const heading = useRef<HTMLHeadingElement>(null);
  const [report, setReport] = useState(NO_REPORT);
  const [roles, setRoles] = useState<DataRole[]>([]);
  const [incomplete, setIncomplete] = useState(false);
  useEffect(() => { if (document.activeElement === document.body) { heading.current?.focus(); } }, []);
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const config = { apiBaseUrl, fetchImpl, getAccessToken, projectId };
    if (canManageConnections) {
      new ConnectionsApi(config).migratedReport(signal).then((value) => { if (!signal.aborted) { setReport(value); } })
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
    {incomplete && <p role="alert">{copy.incomplete}</p>}
    <MigrationNotes warnings={report.warnings} advice={report.advice} locale={locale} />
    {tables > 0 && <p>{copy.pendingTables(tables)} <a href={props.projectHref} onClick={open(true)}>{copy.openConnections}</a></p>}
    {empty.length > 0 && <p>{copy.pendingRoles(empty)} <a href={props.projectsHref}>{copy.openProjects}</a></p>}
    <a className="dv-button-primary" href={props.projectHref} onClick={open(false)}>{copy.openDraft}</a>
  </>;
}

export default function ImportPanel({ onBusyChange, onClose, ...props }: ImportPanelProps) {
  const { apiBaseUrl, projectId, fetchImpl, locale } = props;
  const copy = connectionCopy(locale).upload;
  const id = useId();
  const api = useMemo(() => new UploadApi(fetchImpl, apiBaseUrl, projectId), [fetchImpl, apiBaseUrl, projectId]);
  const panel = usePanelFocus<HTMLElement>(true, 'h2');
  const [form, returnFocus] = useReturnFocus<HTMLFormElement>();
  const input = useRef<HTMLInputElement>(null);
  const [file, setFile] = useState<File | null>(null);
  const [phase, setPhase] = useState<ImportPhase | null>(null);
  const [ahead, setAhead] = useState(0);
  const [stopping, setStopping] = useState(false);
  const [notice, setNotice] = useState<ImportNotice | null>(null);
  const [problem, setProblem] = useState<{ code: string; message: string } | null>(null);
  const [imported, setImported] = useState('');
  const work = useRef<ImportRun | null>(null);
  const busy = phase !== null;

  useEffect(() => () => work.current?.dispose(), [api]);
  useEffect(() => { onBusyChange(busy); }, [busy, onBusyChange]);

  const choose = (files: FileList | File[] | null | undefined) => {
    if (busy || !files || files.length === 0) { return; }
    setNotice(null);
    const [next] = files;
    const code = files.length > 1 ? 'MULTIPLE_FILES' : fileProblem(next);
    setFile(code ? null : next);
    work.current = code ? null : new ImportRun(api, next, {
      onNotice: (value) => {
        setNotice((shown) => value ?? (shown === 'offline' ? null : shown));
        if (value === 'cancelFailed') { setStopping(false); }
      },
      onPhase: (value, jobs) => { setPhase(value); setAhead(jobs); },
    });
    setProblem(code ? { code, message: '' } : null);
  };

  const run = async (event: FormEvent) => {
    event.preventDefault();
    if (!file || busy) { return; }
    setProblem(null);
    setNotice(null);
    const outcome = await work.current?.start();
    if (!outcome) { return; }
    const rejected = outcome.status === 'failed' && rejectsFile(outcome.code);
    if (outcome.status === 'failed') { setProblem({ code: outcome.code, message: outcome.message }); }
    if (rejected) { setFile(null); work.current = null; if (input.current) { input.current.value = ''; } }
    if (outcome.status === 'completed') { setImported(file.name); }
    setNotice(outcome.status === 'cancelled' ? 'cancelled' : null);
    setPhase(null);
    setStopping(false);
    returnFocus(rejected ? 'input[type="file"]' : 'button[type="submit"]');
  };

  const errorText = problem && (copy.errors[problem.code] ?? copy.unknown(problem.code));
  const detail = problem?.message && (problem.code === 'INVALID_MIGRATION_INPUT' || !copy.errors[problem.code]) ? problem.message : '';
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
    {imported ? <ImportResult {...props} name={imported} /> : <form ref={form} onSubmit={(event) => { void run(event); }}>
      <label htmlFor={`${id}-file`}>{copy.file}</label>
      <input ref={input} id={`${id}-file`} type="file" accept={UPLOAD_EXTENSIONS.join(',')} disabled={busy}
        aria-describedby={`${id}-help${problem ? ` ${id}-error` : ''}`} aria-invalid={problem !== null && !file}
        onChange={(event) => choose(event.target.files)} />
      <p id={`${id}-help`}>{copy.help}</p>
      <p>{copy.rules}</p>
      <p role="status">{phase ? copy.phases[phase] : file && copy.selected(file.name, fileSize(file.size, locale))}</p>
      <p role="status">{phase === 'waiting' && ahead > 0 && copy.ahead(ahead)}</p>
      <p role="status">{notice && copy.notices[notice]}</p>
      {busy && <>
        <progress aria-label={copy.heading} />
        <Elapsed key={phase === 'uploading' ? 'upload' : 'migration'} locale={locale} />
      </>}
      {errorText && <div role="alert" id={`${id}-error`}><p>{errorText}</p>{detail && <p lang="en">{detail}</p>}</div>}
      <div className="dv-migrated-row">
        <button type="submit" className="dv-button-primary" disabled={!file} aria-disabled={busy}>{problem && file ? copy.retry : copy.start}</button>
        {busy && <button type="button" className="dv-button-secondary" aria-disabled={stopping} onClick={() => { if (!stopping) { setStopping(true); work.current?.cancel(); } }}>{stopping ? copy.cancelling : copy.cancel}</button>}
      </div>
    </form>}
  </section>;
}
