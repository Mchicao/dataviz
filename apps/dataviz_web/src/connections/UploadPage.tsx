import { useEffect, useId, useRef, useState } from 'react';
import type { FormEvent } from 'react';
import { useReturnFocus } from '../useReturnFocus';
import { connectionCopy } from './copy';
import type { ConnectionsLocale } from './copy';
import { createUploadLinkApi, fileProblem, uploadExtension } from './upload';
import type { UploadLink, UploadLinkClient } from './upload';
import { rejectsFile, uploadError } from './uploadError';
import { Elapsed, fileSize } from './UploadProgress';
import { UploadFormSkeleton } from '../skeleton/RouteSkeletons';
import './connections.css';

const TOKEN = /^[\w-]{1,980}\.[\w-]{43}$/;

function takeToken(): string {
  const token = window.location.hash.slice(1);
  if (token) { window.history.replaceState(window.history.state, '', `${window.location.pathname}${window.location.search}`); }
  return TOKEN.test(token) ? token : '';
}

const reload = () => window.location.reload();

type Stage = 'opening' | 'ready' | 'uploading' | 'done' | 'closed';

export default function UploadPage({ locale }: { locale: ConnectionsLocale }) {
  const { upload: shared, link: copy } = connectionCopy(locale);
  const id = useId();
  const api = useRef<UploadLinkClient | null>(null);
  const input = useRef<HTMLInputElement>(null);
  const result = useRef<HTMLHeadingElement>(null);
  const retryOpen = useRef<HTMLButtonElement>(null);
  const work = useRef<AbortController | null>(null);
  const [form, returnFocus] = useReturnFocus<HTMLFormElement>();
  const [stage, setStage] = useState<Stage>('opening');
  const [attempt, setAttempt] = useState(0);
  const [link, setLink] = useState<UploadLink | null>(null);
  const [file, setFile] = useState<File | null>(null);
  const [failure, setFailure] = useState({ code: '', message: '' });
  const problem = failure.code;
  const setProblem = (code: string, message = '') => setFailure({ code, message });
  const [cancelled, setCancelled] = useState(false);
  const busy = stage === 'uploading';
  const extension = link ? uploadExtension(link.source_name) : '';
  const limit = link ? fileSize(link.max_bytes, locale) : '';

  useEffect(() => { document.title = `${copy.heading} · DataVIZ`; }, [copy.heading]);
  useEffect(() => {
    window.addEventListener('hashchange', reload);
    return () => { window.removeEventListener('hashchange', reload); work.current?.abort(); };
  }, []);
  useEffect(() => {
    if (!api.current) {
      const token = takeToken();
      if (!token) { setStage('closed'); return; }
      api.current = createUploadLinkApi((target, init) => fetch(target, init), '', token);
    }
    const controller = new AbortController();
    api.current.open(controller.signal).then((value) => {
      if (!controller.signal.aborted) { setLink(value); setProblem(''); setStage('ready'); }
    }).catch((error: unknown) => {
      if (controller.signal.aborted) { return; }
      const { code, message } = uploadError(error);
      if (code === 'UPLOAD_LINK_INVALID') { api.current = null; setStage('closed'); } else { setProblem(code, message); }
    });
    return () => controller.abort();
  }, [attempt]);
  useEffect(() => {
    if ((stage === 'done' || stage === 'closed') && document.activeElement === document.body) { result.current?.focus(); }
    else if (attempt > 0 && stage === 'ready' && document.activeElement === document.body) { input.current?.focus(); }
    else if (attempt > 0 && stage === 'opening' && problem && document.activeElement === document.body) { retryOpen.current?.focus(); }
  }, [stage, attempt, problem]);

  const choose = (files: FileList | File[] | null) => {
    if (stage !== 'ready' || !files || files.length === 0) { return; }
    const [next] = files;
    const code = files.length > 1 ? 'MULTIPLE_FILES'
      : uploadExtension(next.name) === extension ? fileProblem(next, link?.max_bytes)
      : 'WRONG_TYPE';
    if (code && input.current) { input.current.value = ''; }
    setFile(code ? null : next);
    setProblem(code);
    setCancelled(false);
  };

  const send = async (event: FormEvent) => {
    event.preventDefault();
    if (!file || !api.current || stage !== 'ready') { return; }
    const controller = new AbortController();
    work.current = controller;
    setProblem('');
    setCancelled(false);
    setStage('uploading');
    try {
      await api.current.upload(file, controller.signal);
      api.current = null;
      setStage('done');
    } catch (error) {
      const { code, message } = uploadError(error);
      const stopped = controller.signal.aborted;
      const closed = !stopped && code === 'UPLOAD_LINK_INVALID';
      const rejected = !stopped && rejectsFile(code);
      if (closed) { api.current = null; }
      if (rejected) { setFile(null); if (input.current) { input.current.value = ''; } }
      setCancelled(stopped);
      setProblem(stopped || closed ? '' : code, message);
      setStage(closed ? 'closed' : 'ready');
      if (!closed) { returnFocus(rejected ? 'input[type="file"]' : 'button[type="submit"]'); }
    }
    if (work.current === controller) { work.current = null; }
  };

  const errorText = problem && (problem === 'WRONG_TYPE' ? copy.wrongType(extension)
    : problem === 'UPLOAD_LINK_BUSY' ? copy.busy
    : problem === 'REQUEST_BODY_TOO_LARGE' && limit ? copy.tooLarge(limit)
    : Object.hasOwn(shared.errors, problem) ? shared.errors[problem] : <>{copy.unknown}{failure.message && <span lang="en"> {failure.message}</span>}</>);
  return <main className="dv-connections dv-import dv-upload" aria-labelledby={`${id}-title`}
    onDragOver={(event) => { event.preventDefault(); }}
    onDrop={(event) => {
      event.preventDefault();
      if (stage !== 'ready') { return; }
      const { files } = event.dataTransfer;
      if (input.current && files instanceof FileList) { input.current.files = files; }
      choose(files);
    }}>
    <h1 id={`${id}-title`}>{copy.heading}</h1>
    {stage === 'opening' && !problem && <UploadFormSkeleton label={copy.opening} />}
    {stage === 'opening' && problem && <>
      <p role="alert">{errorText}</p>
      <button ref={retryOpen} type="button" className="dv-button-primary" onClick={() => { setProblem(''); setAttempt((value) => value + 1); }}>{shared.retry}</button>
    </>}
    {stage === 'closed' && <><h2 ref={result} tabIndex={-1}>{copy.closed}</h2><p role="alert">{copy.ask}</p></>}
    {stage === 'done' && <><h2 ref={result} tabIndex={-1}>{copy.done}</h2><p role="status">{copy.back}</p></>}
    {link && (stage === 'ready' || busy) && <form ref={form} aria-busy={busy} onSubmit={(event) => { void send(event); }}>
      <p>{copy.expects(link.source_name)}</p>
      <p>{copy.until(new Date(link.expires_at).toLocaleTimeString(locale, { hour: '2-digit', minute: '2-digit' }))}</p>
      <label htmlFor={`${id}-file`}>{copy.file}</label>
      <input ref={input} id={`${id}-file`} type="file" accept={extension} disabled={busy}
        aria-describedby={`${id}-help${problem ? ` ${id}-error` : ''}`} aria-invalid={problem !== '' && !file}
        onChange={(event) => choose(event.target.files)} />
      <p id={`${id}-help`}>{copy.help(limit)}</p>
      <p role="status">{busy ? shared.phases.uploading : cancelled ? copy.cancelled : file && shared.selected(file.name, fileSize(file.size, locale))}</p>
      {busy && <><progress aria-label={copy.heading} /><Elapsed locale={locale} /></>}
      {errorText && <p role="alert" id={`${id}-error`}>{errorText}</p>}
      <div className="dv-migrated-row">
        <button type="submit" className="dv-button-primary" disabled={!file} aria-disabled={busy}>{problem && file ? shared.retry : copy.start}</button>
        {busy && <button type="button" className="dv-button-secondary" onClick={() => work.current?.abort()}>{shared.cancel}</button>}
      </div>
    </form>}
  </main>;
}
