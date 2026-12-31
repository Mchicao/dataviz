import { useEffect, useId, useRef, useState } from 'react';
import type { RemoteDurableVersion } from '../authoring/types';
import type { ConnectionsApi, ConnectionState, CsvColumn, CsvPreview } from './api';
import { isTabularConflict } from './api';
import { connectionCopy } from './copy';
import type { ConnectionsLocale } from './copy';
import { useStagedUpload } from './stagedUpload';

export function CsvSourceForm({ api, state, canImport, locale, onImported, onBaseReloaded }: {
  api: ConnectionsApi; state: ConnectionState; canImport: boolean; locale: ConnectionsLocale;
  onImported: (version: RemoteDurableVersion) => void | Promise<void>;
  onBaseReloaded: (state: ConnectionState, message: string) => void;
}) {
  const copy = connectionCopy(locale);
  const id = useId();
  const [name, setName] = useState('');
  const [file, setFile] = useState<File | null>(null);
  const [preview, setPreview] = useState<CsvPreview | null>(null);
  const [key, setKey] = useState(() => crypto.randomUUID());
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [saved, setSaved] = useState(false);
  const controller = useRef<AbortController | null>(null);
  const { staged, state: uploadState } = useStagedUpload(
    (next, signal) => api.uploadCsv(next, signal),
    (uploadKey) => api.deleteCsvUpload(uploadKey),
    api,
  );
  useEffect(() => () => controller.current?.abort(), []);

  function changeColumn(index: number, update: Partial<CsvColumn>) {
    setPreview((current) => current && { ...current, schema: current.schema.map((field, i) => i === index ? { ...field, ...update } : field) });
    setKey(crypto.randomUUID()); setError('');
  }

  async function submit(create: boolean) {
    if (!file || !canImport || busy || saved || (create && (!preview || !name.trim()))) { return; }
    const pending = new AbortController(); controller.current = pending;
    setBusy(true); setError('');
    try {
      const uploadKey = await staged.wait(pending.signal);
      if (pending.signal.aborted) { return; }
      if (!create) {
        const next = await api.preview(uploadKey, pending.signal);
        if (!pending.signal.aborted) { setPreview(next); setKey(crypto.randomUUID()); }
      } else if (preview) {
        const result = await api.create(name.trim(), uploadKey, preview.schema, state, key, pending.signal);
        if (pending.signal.aborted) { return; }
        staged.release();
        setSaved(true);
        try { await onImported(result.version); }
        catch { if (!pending.signal.aborted) { setError(copy.reloadFailed); } }
      }
    } catch (error_) {
      if (!pending.signal.aborted && error_ instanceof Error && 'code' in error_ && error_.code === 'UPLOAD_NOT_FOUND') {
        staged.invalidate();
        setError(error_.message);
      } else if (!pending.signal.aborted && isTabularConflict(error_)) {
        setKey(crypto.randomUUID());
        try {
          const canonical = await api.discover(pending.signal);
          if (!pending.signal.aborted) { onBaseReloaded(canonical, error_.message); }
        } catch { if (!pending.signal.aborted) { setError(copy.tabularReloadFailed); } }
      } else if (!pending.signal.aborted) { setError(error_ instanceof Error ? error_.message : copy.importFailed); }
    }
    if (!pending.signal.aborted) { setBusy(false); }
  }

  const disabled = busy || !canImport || saved;
  const uploadError = !error && !busy && !saved && uploadState.status === 'failed'
    ? (uploadState.error instanceof Error ? uploadState.error.message : copy.importFailed) : '';
  return <details>
    <summary>{copy.createHeading}</summary>
    <fieldset disabled={disabled}>
      <label htmlFor={`${id}-name`}>{copy.sourceName}</label>
      <input id={`${id}-name`} value={name} maxLength={128} onChange={(event) => { setName(event.target.value); setKey(crypto.randomUUID()); }} />
      <label htmlFor={`${id}-file`}>{copy.newFile}</label>
      <input id={`${id}-file`} type="file" accept=".csv,text/csv" onChange={(event) => {
        const next = event.target.files?.[0]; setPreview(null); setError(''); setKey(crypto.randomUUID());
        if (!next || next.size === 0 || next.size > state.max_import_bytes) {
          staged.discard();
          setFile(null); if (next) { setError(copy.budget(state.max_import_bytes)); } return;
        }
        setFile(next);
        staged.pick(next);
      }} />
      {!busy && !saved && uploadState.status === 'uploading' && <p role="status">{copy.uploadingFile}</p>}
      {!busy && !saved && !preview && uploadState.status === 'ready' && <p role="status">{copy.fileReady}</p>}
      <button type="button" className="dv-button-secondary" disabled={!file} onClick={() => submit(false)}>{copy.preview}</button>
      {preview && <>
        <p>{copy.rows(preview.row_count, state.base_version)}</p>
        <p>{copy.textDefault}</p>
        <table><thead><tr><th>{copy.column}</th><th>{copy.type}</th><th>{copy.nullable}</th></tr></thead>
          <tbody>{preview.schema.map((field, index) => <tr key={field.name}>
            <td>{field.name}</td><td>
              <select aria-label={`${copy.type}: ${field.name}`} value={field.physical_type} onChange={(event) => {
                const value = event.target.value;
                if (value === 'string' || value === 'int64' || value === 'decimal' || value === 'boolean' || value === 'date') {
                  changeColumn(index, { physical_type: value, precision: value === 'decimal' ? 38 : undefined, scale: value === 'decimal' ? 2 : undefined });
                }
              }}>{['string', 'int64', 'decimal', 'boolean', 'date'].map((type) => <option key={type} value={type}>{type}</option>)}</select>
              {field.physical_type === 'decimal' && <>
                <label>{copy.precision}<input aria-label={`${copy.precision}: ${field.name}`} type="number" min={1} max={38} value={field.precision} onChange={(event) => changeColumn(index, { precision: Number(event.target.value) })} /></label>
                <label>{copy.scale}<input aria-label={`${copy.scale}: ${field.name}`} type="number" min={0} max={field.precision} value={field.scale} onChange={(event) => changeColumn(index, { scale: Number(event.target.value) })} /></label>
              </>}
            </td><td><input type="checkbox" aria-label={`${copy.nullable}: ${field.name}`} checked={field.nullable} onChange={(event) => changeColumn(index, { nullable: event.target.checked })} /></td>
          </tr>)}</tbody>
        </table>
        <button type="button" className="dv-button-primary" disabled={!name.trim()} onClick={() => submit(true)}>{copy.create}</button>
      </>}
    </fieldset>
    {busy && <p role="status">{uploadState.status === 'uploading' ? copy.uploadingFile : copy.importing}</p>}
    {saved && <p role="status">{locale === 'es' ? 'Fuente guardada. No se publicó.' : 'Source saved. Not published.'}</p>}
    {(error || uploadError) && <p role="alert">{error || uploadError}</p>}
  </details>;
}
