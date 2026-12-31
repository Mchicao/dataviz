import { useEffect, useId, useMemo, useRef, useState } from 'react';
import { usePanelFocus } from '../usePanelFocus';
import { useReturnFocus } from '../useReturnFocus';
import type { CatalogProject, WorkspaceApi } from '../workspaces/api';
import { errorMessage, workspaceCopy } from '../workspaces/copy';
import { connectionCopy } from './copy';
import type { ConnectionsLocale } from './copy';
import { ImportRun } from './importRun';
import type { ImportNotice, ImportPhase } from './importRun';
import PowerBiDownload from './PowerBiDownload';
import { useStagedUpload } from './stagedUpload';
import { UploadApi, createWorkspaceUploadApi, fileProblem } from './upload';
import type { UploadedSource } from './upload';
import { rejectsFile, uploadError } from './uploadError';
import { Elapsed, fileSize } from './UploadProgress';
import './connections.css';

const text = {
  en: {
    heading: 'Convert Tableau to Power BI', file: 'Tableau file', projectName: 'Project name', start: 'Convert',
    help: 'TWB or TWBX, up to 1 GB. You can also drop the file here.',
    rules: 'You get a Power BI project to download. The dashboard is also saved as a new DataVIZ project, where you can review it.',
    creating: 'Creating the project…', wrongType: 'Choose a Tableau file: TWB or TWBX.',
  },
  es: {
    heading: 'Convertir de Tableau a Power BI', file: 'Archivo de Tableau', projectName: 'Nombre del proyecto', start: 'Convertir',
    help: 'TWB o TWBX, hasta 1 GB. También puedes arrastrar el archivo aquí.',
    rules: 'Obtendrás un proyecto de Power BI para descargar. El dashboard también se guarda como un proyecto nuevo de DataVIZ, donde puedes revisarlo.',
    creating: 'Creando el proyecto…', wrongType: 'Elige un archivo de Tableau: TWB o TWBX.',
  },
};

const TABLEAU = /\.twbx?$/i;
const MAX_NAME = 100;
const projectName = (file: string) => file.replace(TABLEAU, '').trim().slice(0, MAX_NAME).trim() || 'Tableau';

interface Problem { message: string; detail: string }
interface Attempt { file: File; key: string; project?: CatalogProject; run?: ImportRun }

export interface ConvertPanelProps {
  api: WorkspaceApi;
  apiBaseUrl: string;
  fetchImpl: typeof fetch;
  workspaceId: string;
  projectHref: (project: CatalogProject) => string;
  locale: ConnectionsLocale;
  onCreated: (project: CatalogProject) => void;
  onClose: () => void;
}

export default function ConvertPanel({ api, apiBaseUrl, fetchImpl, workspaceId, projectHref, locale, onCreated, onClose }: ConvertPanelProps) {
  const t = text[locale];
  const fullCopy = useMemo(() => connectionCopy(locale), [locale]);
  const copy = fullCopy.upload;
  const id = useId();
  const panel = usePanelFocus<HTMLElement>(true, 'h2');
  const [form, returnFocus] = useReturnFocus<HTMLFormElement>();
  const input = useRef<HTMLInputElement>(null);
  const attempt = useRef<Attempt | null>(null);
  const [file, setFile] = useState<File | null>(null);
  const [name, setName] = useState('');
  const [phase, setPhase] = useState<'creating' | ImportPhase | null>(null);
  const [ahead, setAhead] = useState(0);
  const [stopping, setStopping] = useState(false);
  const [notice, setNotice] = useState<ImportNotice | null>(null);
  const [problem, setProblem] = useState<Problem | null>(null);
  const [converted, setConverted] = useState<CatalogProject | null>(null);
  const busy = phase !== null;
  const wsUpload = useMemo(() => createWorkspaceUploadApi(fetchImpl, apiBaseUrl, workspaceId), [fetchImpl, apiBaseUrl, workspaceId]);
  const { staged, state: uploadState } = useStagedUpload<UploadedSource>(
    (next, signal) => wsUpload.upload(next, signal),
    (uploaded) => wsUpload.deleteUpload(uploaded.source_key),
    wsUpload,
  );
  useEffect(() => () => {
    attempt.current?.run?.dispose();
    attempt.current = null;
  }, []);
  const handledError = useRef<unknown>(null);
  useEffect(() => {
    if (busy || uploadState.status !== 'failed' || !uploadState.error || handledError.current === uploadState.error) { return; }
    handledError.current = uploadState.error;
    const { code, message } = uploadError(uploadState.error);
    if (code === 'CANCELLED' || (uploadState.error instanceof DOMException && uploadState.error.name === 'AbortError')) { return; }
    const known = Object.hasOwn(copy.errors, code) ? copy.errors[code] : undefined;
    setProblem({ message: known ?? copy.unknown, detail: known ? '' : message });
    if (rejectsFile(code)) {
      staged.discard();
      attempt.current = null;
      setFile(null);
      if (input.current) { input.current.value = ''; }
    }
  }, [busy, uploadState, copy, staged]);

  const choose = (files: FileList | null) => {
    if (busy || !files || files.length === 0) { return; }
    const [next] = files;
    const code = files.length > 1 ? 'MULTIPLE_FILES' : fileProblem(next);
    const message = code ? copy.errors[code] : TABLEAU.test(next.name) ? '' : t.wrongType;
    attempt.current = message ? null : { file: next, key: crypto.randomUUID() };
    setFile(message ? null : next);
    if (message) { staged.discard(); }
    else {
      setName((current) => current.trim() ? current : projectName(next.name));
      staged.pick(next);
    }
    setNotice(null);
    setProblem(message ? { message, detail: '' } : null);
  };

  const importInto = async (current: Attempt, project: CatalogProject) => {
    current.run ??= new ImportRun(new UploadApi(fetchImpl, apiBaseUrl, project.id), current.file, {
      onJob: () => null,
      onNotice: (value) => {
        setNotice((shown) => value ?? (shown === 'offline' ? null : shown));
        if (value === 'cancelFailed') { setStopping(false); }
      },
      onPhase: (value, jobs) => { setPhase(value); setAhead(jobs); },
    }, staged);
    const outcome = await current.run.start();
    if (!outcome || attempt.current !== current) { return; }
    if (outcome.status === 'completed') { setConverted(project); return; }
    if (outcome.status !== 'failed') { setNotice(outcome.status); return; }
    const known = Object.hasOwn(copy.errors, outcome.code) ? copy.errors[outcome.code] : undefined;
    setProblem({ message: known ?? copy.unknown, detail: known ? '' : outcome.message });
    if (rejectsFile(outcome.code)) {
      staged.discard();
      attempt.current = null;
      setFile(null);
      if (input.current) { input.current.value = ''; }
    }
  };

  const convert = async () => {
    const { current } = attempt;
    if (!current || busy) { return; }
    setProblem(null);
    setNotice(null);
    setPhase('creating');
    try {
      if (!current.project) {
        const chosen = name.trim().slice(0, MAX_NAME) || projectName(current.file.name);
        const { project } = await api.createProject(workspaceId, { name: chosen }, current.key);
        current.project = project;
        onCreated(project);
      }
      if (attempt.current === current) { await importInto(current, current.project); }
    } catch (error) {
      setProblem({ message: errorMessage(workspaceCopy[locale], error), detail: '' });
    }
    setPhase(null);
    setStopping(false);
    returnFocus(attempt.current ? 'button[type="submit"]' : 'input[type="file"]');
  };

  if (converted) {
    return <PowerBiDownload apiBaseUrl={apiBaseUrl} projectId={converted.id} projectHref={projectHref(converted)} fetchImpl={fetchImpl} locale={locale} onClose={onClose} />;
  }
  return <section className="dv-connections dv-import" role="dialog" ref={panel} aria-labelledby={`${id}-title`}
    onDragOver={(event) => { event.preventDefault(); }}
    onDrop={(event) => {
      event.preventDefault();
      if (busy) { return; }
      const { files } = event.dataTransfer;
      if (input.current && files instanceof FileList) { input.current.files = files; }
      choose(files);
    }}
    onKeyDown={(event) => {
      if (event.key === 'Escape' && !busy && !event.defaultPrevented && !event.nativeEvent.isComposing) { event.stopPropagation(); onClose(); }
    }}>
    <div className="dv-connections-heading">
      <h2 id={`${id}-title`} tabIndex={-1}>{t.heading}</h2>
      {!busy && <button type="button" className="dv-button-secondary" onClick={onClose}>{copy.close}</button>}
    </div>
    <form ref={form} onSubmit={(event) => { event.preventDefault(); void convert(); }}>
      <label htmlFor={`${id}-file`}>{t.file}</label>
      <input ref={input} id={`${id}-file`} type="file" accept=".twb,.twbx" disabled={busy}
        aria-describedby={`${id}-help${problem ? ` ${id}-error` : ''}`} aria-invalid={problem !== null && !file}
        onChange={(event) => choose(event.target.files)} />
      {file && <>
        <label htmlFor={`${id}-name`}>{t.projectName}</label>
        <input id={`${id}-name`} maxLength={MAX_NAME} disabled={busy || Boolean(attempt.current?.project)} value={name}
          onChange={(event) => {
            setName(event.target.value);
            if (attempt.current && !attempt.current.project) { attempt.current.key = crypto.randomUUID(); }
          }} />
      </>}
      <p id={`${id}-help`}>{t.help}</p>
      <p>{t.rules}</p>
      <p role="status">{phase === 'creating' ? t.creating : phase ? copy.phases[phase] : file && (uploadState.status === 'uploading'
        ? `${copy.selected(file.name, fileSize(file.size, locale))} · ${fullCopy.uploadingFile}`
        : uploadState.status === 'ready'
          ? `${copy.selected(file.name, fileSize(file.size, locale))} · ${fullCopy.fileReady}`
          : copy.selected(file.name, fileSize(file.size, locale)))}</p>
      <p role="status">{phase === 'waiting' && ahead > 0 && copy.ahead(ahead)}</p>
      <p role="status">{notice && copy.notices[notice]}</p>
      {busy && <>
        <progress aria-label={t.heading} />
        <Elapsed locale={locale} />
      </>}
      {problem && <div role="alert" id={`${id}-error`}><p>{problem.message}</p>{problem.detail && <p lang="en">{problem.detail}</p>}</div>}
      <div className="dv-migrated-row">
        <button type="submit" className="dv-button-primary" disabled={!file} aria-disabled={busy}>{problem && file ? copy.retry : t.start}</button>
        {busy && phase !== 'creating' && <button type="button" className="dv-button-secondary" aria-disabled={stopping} onClick={() => { if (!stopping) { setStopping(true); attempt.current?.run?.cancel(); } }}>{stopping ? copy.cancelling : copy.cancel}</button>}
      </div>
    </form>
  </section>;
}
