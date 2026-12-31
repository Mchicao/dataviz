import { useEffect, useId, useRef, useState } from 'react';
import type { RemoteDurableVersion } from '../authoring/types';
import type { ConnectionState, ConnectionsApi, ModelTable } from './api';
import { connectionCopy } from './copy';
import type { ConnectionsLocale } from './copy';
import { useStagedUpload } from './stagedUpload';

interface Props {
  tables: ModelTable[];
  api: ConnectionsApi;
  state: ConnectionState;
  disabled: boolean;
  locale: ConnectionsLocale;
  onImported: (version: RemoteDurableVersion) => Promise<void>;
  onBaseReloaded: (state: ConnectionState, message: string) => void;
}

export function ModelCsvForm({ tables, api, state, disabled, locale, onImported, onBaseReloaded }: Props) {
  const es = locale === 'es';
  const copy = connectionCopy(locale);
  const id = useId();
  const loaded = new Set(state.sources.map((source) => source.id));
  const [entity, setEntity] = useState(() => (tables.find((item) => !loaded.has(item.entity)) ?? tables[0]).entity);
  const table = tables.find((item) => item.entity === entity);
  const [selection, setSelection] = useState<{ file: File; key: string }>();
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const active = useRef<AbortController | null>(null);
  const { staged, state: uploadState } = useStagedUpload(
    (next, signal) => api.uploadCsv(next, signal),
    (uploadKey) => api.deleteCsvUpload(uploadKey),
    api,
  );
  useEffect(() => () => active.current?.abort(), [api]);

  async function submit() {
    if (!selection || !table || disabled || active.current) { return; }
    const controller = new AbortController();
    active.current = controller;
    const { signal } = controller;
    setBusy(true); setError('');
    try {
      const uploadKey = await staged.wait(signal);
      if (signal.aborted) { return; }
      const result = await api.bind(entity, uploadKey, state, selection.key, signal);
      if (signal.aborted) { return; }
      staged.release();
      setSelection(undefined);
      try { await onImported(result.version); }
      catch { if (!signal.aborted) { setError(copy.reloadFailed); } }
    } catch (error_) {
      if (signal.aborted) { return; }
      if (error_ instanceof Error && 'code' in error_ && error_.code === 'UPLOAD_NOT_FOUND') {
        staged.invalidate();
        setError(error_.message);
      } else if (error_ instanceof Error && 'code' in error_ && error_.code === 'TABULAR_CONFLICT') {
        staged.discard();
        setSelection(undefined);
        try {
          const next = await api.discover(signal);
          if (!signal.aborted) { onBaseReloaded(next, error_.message); }
        } catch { if (!signal.aborted) { setError(copy.tabularReloadFailed); } }
      } else { setError(error_ instanceof Error ? error_.message : copy.importFailed); }
    }
    active.current = null;
    if (!signal.aborted) { setBusy(false); }
  }

  const uploadError = !error && !busy && uploadState.status === 'failed'
    ? (uploadState.error instanceof Error ? uploadState.error.message : copy.importFailed) : '';
  return <section aria-busy={busy} aria-labelledby={id}>
    <h4 id={id}>{es ? 'Cargar CSV en una tabla del modelo' : 'Load CSV into a model table'}</h4>
    <fieldset disabled={disabled || busy}>
      <label htmlFor={`${id}-table`}>{es ? 'Tabla del modelo' : 'Model table'}</label>
      <select id={`${id}-table`} value={entity} onChange={(event) => {
        staged.discard();
        setEntity(event.target.value); setSelection(undefined); setError('');
      }}>
        {tables.map((item) => <option value={item.entity} key={item.entity}>
          {item.entity} · {loaded.has(item.entity) ? (es ? 'Cargada' : 'Loaded') : copy.migrated.notLoaded}
        </option>)}
      </select>
      <p>{es ? 'Usa el nombre o el título de cada columna. Se ignoran el orden y las mayúsculas.' : 'Use each column name or caption. Order and capitalization do not matter.'}</p>
      <details>
        <summary>{copy.columns} ({table?.columns.length})</summary>
        <ul>{table?.columns.map((column) => <li key={column.name}>
          {[column.name, ...column.aliases].join(' / ')} ({column.data_type})
        </li>)}</ul>
      </details>
      <label htmlFor={`${id}-file`}>{es ? `CSV para ${entity}` : `CSV for ${entity}`}</label>
      <input key={entity} id={`${id}-file`} type="file" accept=".csv,text/csv" onChange={(event) => {
        const file = event.target.files?.[0];
        const valid = file && file.size > 0 && file.size <= state.max_import_bytes;
        setSelection(valid ? { file, key: crypto.randomUUID() } : undefined);
        setError(file && !valid ? copy.budget(state.max_import_bytes) : '');
        if (valid) { staged.pick(file); } else { staged.discard(); }
      }} />
      {!busy && uploadState.status === 'uploading' && <p role="status">{copy.uploadingFile}</p>}
      {!busy && uploadState.status === 'ready' && <p role="status">{copy.fileReady}</p>}
      <p>{es ? 'Hasta 64 MiB y 1.000.000 de filas. Se guarda un borrador.' : 'Up to 64 MiB and 1,000,000 rows. Saves a draft.'}</p>
      {loaded.has(entity) && <p>{es ? 'Se reemplazarán todas las filas de esta tabla.' : 'All rows in this table will be replaced.'}</p>}
      <button type="button" className="dv-button-primary" disabled={!selection || !table} onClick={() => { void submit(); }}>
        {es ? 'Cargar tabla' : 'Load table'}
      </button>
    </fieldset>
    {busy && <p role="status">{uploadState.status === 'uploading' ? copy.uploadingFile : copy.importing}</p>}
    {(error || uploadError) && <p role="alert">{error || uploadError}</p>}
  </section>;
}
