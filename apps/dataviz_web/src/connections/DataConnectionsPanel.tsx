import { useEffect, useId, useMemo, useRef, useState } from 'react';
import type { RemoteDurableVersion } from '../authoring/types';
import { ConnectionsApi, isTabularConflict } from './api';
import type { ConnectionsConfig, ConnectionState } from './api';
import { connectionCopy } from './copy';
import type { ConnectionsLocale } from './copy';
import { CsvSourceForm } from './CsvSourceForm';
import { DataPreparation } from './DataPreparation';
import { ModelCsvForm } from './ModelCsvForm';
import { MigratedSources } from './MigratedSources';
import { PostgresSourceForm } from './PostgresSourceForm';
import { RefreshSchedules } from './RefreshSchedules';
import { useStagedUpload } from './stagedUpload';
import './connections.css';

export interface DataConnectionsPanelProps extends ConnectionsConfig {
  canImport: boolean;
  onImported: (version: RemoteDurableVersion) => void | Promise<void>;
}

function liveLocaleConfig(config: Omit<ConnectionsConfig, 'locale'>, locale: { readonly current: ConnectionsLocale }): ConnectionsConfig {
  return { ...config, get locale() { return locale.current; } };
}

export function DataConnectionsPanel({ apiBaseUrl, projectId, getAccessToken, fetchImpl, canImport, onImported, locale = 'en' }: DataConnectionsPanelProps) {
  const copy = useMemo(() => connectionCopy(locale), [locale]);
  const localeRef = useRef(locale);
  localeRef.current = locale;
  const api = useMemo(() => new ConnectionsApi(liveLocaleConfig({ apiBaseUrl, projectId, getAccessToken, fetchImpl }, localeRef)),
    [apiBaseUrl, projectId, getAccessToken, fetchImpl]);
  const [state, setState] = useState<ConnectionState | null>(null);
  const [sourceId, setSourceId] = useState('');
  const [selection, setSelection] = useState<{ file: File; key: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [reload, setReload] = useState(0);
  const [savedImports, setSavedImports] = useState(0);
  const active = useRef<AbortController | null>(null);
  const fileInput = useRef<HTMLInputElement | null>(null);
  const id = useId();
  const { staged, state: uploadState } = useStagedUpload(
    (next, signal) => api.uploadCsv(next, signal),
    (uploadKey) => api.deleteCsvUpload(uploadKey),
    api,
  );

  useEffect(() => {
    const controller = new AbortController();
    active.current = controller;
    staged.discard();
    setState(null); setSelection(null); setError(''); setNotice(''); setBusy(true);
    api.discover(controller.signal).then((result) => {
      if (controller.signal.aborted) { return; }
      setState(result); setSourceId(result.sources[0]?.id ?? '');
    }).finally(() => { if (!controller.signal.aborted) { setBusy(false); } }).catch((error_: unknown) => {
      if (!controller.signal.aborted) { setError(error_ instanceof Error ? error_.message : connectionCopy(localeRef.current).loadFailed); }
    });
    return () => { controller.abort(); active.current?.abort(); };
  }, [api, reload, staged]);

  const latestCopy = () => connectionCopy(localeRef.current);
  const source = state?.sources.find((item) => item.id === sourceId);
  const advance = (next: ConnectionState) => { setState(next); setSavedImports((value) => value + 1); };
  const replaceBase = (canonical: ConnectionState, message: string) => {
    setState(canonical);
    setSourceId((current) => canonical.sources.some((item) => item.id === current) ? current : canonical.sources[0]?.id ?? '');
    setSelection(null);
    setError(message);
  };
  async function reimport() {
    if (!state || !source || !selection || !canImport || busy) { return; }
    const controller = new AbortController();
    active.current = controller;
    setBusy(true); setError(''); setNotice('');
    try {
      const uploadKey = await staged.wait(controller.signal);
      if (controller.signal.aborted) { return; }
      const result = await api.reimport(source.id, uploadKey, state, selection.key, controller.signal);
      if (controller.signal.aborted) { return; }
      staged.release();
      setNotice(latestCopy().saved(result.version.version_number));
      setSelection(null);
      if (fileInput.current) { fileInput.current.value = ''; }
      try {
        await onImported(result.version);
        const next = await api.discover(controller.signal);
        if (!controller.signal.aborted) { advance(next); }
      } catch {
        if (!controller.signal.aborted) { setError(latestCopy().reloadFailed); }
      }
    } catch (error_) {
      if (!controller.signal.aborted && error_ instanceof Error && 'code' in error_ && error_.code === 'UPLOAD_NOT_FOUND') {
        staged.invalidate();
        setError(error_.message);
      } else if (!controller.signal.aborted && isTabularConflict(error_)) {
        try {
          const canonical = await api.discover(controller.signal);
          if (controller.signal.aborted) { return; }
          replaceBase(canonical, error_.message);
          if (canonical.sources.some((item) => item.id === source.id)) { setSelection({ file: selection.file, key: crypto.randomUUID() }); }
          else { staged.discard(); }
        } catch { if (!controller.signal.aborted) { setError(latestCopy().tabularReloadFailed); } }
      } else if (!controller.signal.aborted) { setError(error_ instanceof Error ? error_.message : latestCopy().importFailed); }
    }
    if (!controller.signal.aborted) { setBusy(false); }
  }

  const acceptImport = async (version: RemoteDurableVersion) => {
    await onImported(version);
    const next = await api.discover(active.current?.signal ?? new AbortController().signal);
    if (active.current?.signal.aborted) { return; }
    advance(next);
    setNotice(latestCopy().saved(version.version_number));
  };

  return <section className="dv-connections" aria-label={copy.heading} aria-busy={busy}>
    <div className="dv-connections-heading">
      <h3>{copy.heading}</h3>
      <button type="button" className="dv-button-secondary" disabled={busy} onClick={() => setReload((value) => value + 1)}>{copy.reload}</button>
    </div>
    {busy && <p role="status">{selection ? (uploadState.status === 'uploading' ? copy.uploadingFile : copy.importing) : copy.loading}</p>}
    {(error || (!busy && uploadState.status === 'failed' && (uploadState.error instanceof Error ? uploadState.error.message : copy.importFailed)))
      && <p role="alert">{error || (uploadState.error instanceof Error ? uploadState.error.message : copy.importFailed)}</p>}
    {notice && <p role="status">{notice}</p>}
    {state?.status === 'ready' && !!state.model_tables?.length && canImport &&
      <ModelCsvForm key={`${projectId}-${state.base_version}-${state.base_checksum}`} tables={state.model_tables} api={api} state={state}
        disabled={busy} locale={locale} onBaseReloaded={replaceBase} onImported={acceptImport} />}
    {state?.status === 'ready' && (state.migrated_sources ?? state.migration_warnings) !== undefined && <MigratedSources key={`migrated-${projectId}`} api={api} state={state} canImport={canImport && !busy}
      locale={locale} onBaseReloaded={replaceBase} onImported={acceptImport} />}
    {state?.dataset_refresh_status === 'configured' && <RefreshSchedules key={`refresh-${projectId}-${state.base_version}`} api={api} profiles={state.postgres_profiles ?? []} canManage={canImport} locale={locale} />}
    {state?.status === 'ready' && (state.postgres_status === 'configured' || !state.migrated_sources) && <PostgresSourceForm key={`pg-${projectId}-${state.base_version}-${state.base_checksum}`} api={api}
      state={state} canImport={canImport && !busy} locale={locale} onBaseReloaded={replaceBase} onImported={acceptImport} />}
    {state?.status === 'ready' && canImport && !busy && <details key={`prep-${projectId}-${savedImports}`}>
      <summary>{locale === 'es' ? 'Preparar CSV' : 'Prepare CSV'}</summary>
      <DataPreparation api={api} state={state} locale={locale} onBaseReloaded={replaceBase} onImported={async (version) => {
        const signal = active.current?.signal;
        setError('');
        setNotice(latestCopy().saved(version.version_number));
        await onImported(version);
        if (!signal || signal.aborted) { return; }
        const next = await api.discover(signal);
        if (!signal.aborted) { advance(next); setSourceId(next.sources[0]?.id ?? ''); setSelection(null); }
      }} />
    </details>}
    {state?.status === 'ready' && <CsvSourceForm key={`${projectId}-${savedImports}`} api={api}
      state={state} canImport={canImport && !busy} locale={locale} onBaseReloaded={replaceBase} onImported={async (version) => {
        await onImported(version);
        setReload((value) => value + 1);
      }} />}
    {state && state.sources.length === 0 && (!state.model_tables?.length || state.status !== 'ready') && <p>{state.status === 'requires_snapshot_backfill'
      ? copy.backfill : copy.empty}</p>}
    {source && state && <>
      <label htmlFor={`${id}-source`}>{copy.source}</label>
      <select id={`${id}-source`} value={sourceId} disabled={busy} onChange={(event) => {
        staged.discard();
        setSourceId(event.target.value); setSelection(null); setError(''); setNotice('');
      }}>{state.sources.map((item) => <option key={item.id} value={item.id}>{item.name}</option>)}</select>
      <p>{copy.rows(source.row_count, state.base_version)}</p>
      <details><summary>{copy.columns}</summary>
        <table><thead><tr><th>{copy.column}</th><th>{copy.type}</th><th>{copy.nullable}</th></tr></thead>
          <tbody>{source.schema.map((field) => <tr key={field.name}><td>{field.name}</td><td>{field.physical_type}</td><td>{field.nullable ? copy.yes : copy.no}</td></tr>)}</tbody>
        </table>
      </details>
      {source.refresh_modes.includes('csv_reimport') && <>
        <label htmlFor={`${id}-file`}>{copy.file}</label>
        <input ref={fileInput} key={`${sourceId}-${reload}`} id={`${id}-file`} type="file" accept=".csv,text/csv" disabled={busy || !canImport}
          onChange={(event) => {
            const file = event.target.files?.[0];
            setError(''); setNotice('');
            if (!file) { staged.discard(); setSelection(null); return; }
            if (file.size === 0 || file.size > state.max_import_bytes) {
              staged.discard();
              setSelection(null); setError(copy.budget(state.max_import_bytes)); return;
            }
            setSelection({ file, key: crypto.randomUUID() });
            staged.pick(file);
          }} />
        {!busy && uploadState.status === 'uploading' && <p role="status">{copy.uploadingFile}</p>}
        {!busy && uploadState.status === 'ready' && <p role="status">{copy.fileReady}</p>}
        <p>{copy.rules}</p>
        <button type="button" className="dv-button-primary" disabled={busy || !canImport || !selection} onClick={reimport}>{copy.action}</button>
        {!canImport && <p>{copy.noPermission}</p>}
      </>}
    </>}
  </section>;
}
