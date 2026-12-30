import { useEffect, useRef, useState } from 'react';
import type { RemoteDurableVersion } from '../authoring/types';
import type { ConnectionState, ConnectionsApi } from './api';
import { isTabularConflict } from './api';
import { connectionCopy } from './copy';
import type { ConnectionsLocale } from './copy';
import type { Preparation, Sample, Step } from './preparation';
import { StepEditor, stepNames, typeNames } from './StepEditor';

interface InputTable { id: string; alias: string; file?: File }
interface Page { sample: Sample; offset: number; previous: number[] }
interface Edit { index: number; step: Step }

function typeStep(field?: Sample['schema'][number]): Step {
  const suggested = field?.suggested_type ?? field;
  const physical_type = suggested?.physical_type ?? 'string';
  return { op: 'change_type', column: field?.name ?? '', physical_type, nullable: field?.nullable ?? true,
    ...(physical_type === 'decimal' ? { precision: suggested?.precision ?? 38, scale: suggested?.scale ?? 2 } : {}) };
}

async function readCsv(file: File, signal: AbortSignal, invalid: string) {
  const bytes = await file.arrayBuffer();
  signal.throwIfAborted();
  try { return new TextDecoder('utf-8', { fatal: true }).decode(bytes); }
  catch (error) { throw new Error(`${file.name}: ${invalid}`, { cause: error }); }
}

function description(step: Step, es: boolean) {
  if ('columns' in step) { return step.columns.join(', '); }
  if ('table' in step) { return step.table; }
  if (step.op === 'calculate') { return step.to; }
  if (step.op === 'skip') { return step.count; }
  if (step.op === 'change_type') { return `${step.column} (${typeNames(es)[step.physical_type]})`; }
  if (step.op === 'rename') { return `${step.column} → ${step.to}`; }
  return step.column;
}

export function DataPreparation({ api, state, locale, onImported, onBaseReloaded }: {
  api: ConnectionsApi; state: ConnectionState; locale: ConnectionsLocale;
  onImported: (version: RemoteDurableVersion) => Promise<void>;
  onBaseReloaded: (state: ConnectionState, message: string) => void;
}) {
  const es = locale === 'es';
  const copy = connectionCopy(locale);
  const names = stepNames(es);
  const labels = typeNames(es);
  const sources = state.sources.filter((source) => source.refresh_modes.includes('csv_reimport'));
  const [target, setTarget] = useState('');
  const [name, setName] = useState('');
  const [file, setFile] = useState<File>();
  const [tables, setTables] = useState<InputTable[]>([]);
  const [steps, setSteps] = useState<Step[]>([]);
  const [edit, setEdit] = useState<Edit>();
  const [page, setPage] = useState<Page>();
  const [key, setKey] = useState(() => crypto.randomUUID());
  const [busy, setBusy] = useState(false);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState('');
  const active = useRef<AbortController | null>(null);
  const editor = useRef<HTMLFormElement>(null);
  const editing = edit?.index;
  useEffect(() => { editor.current?.querySelector('select')?.focus(); }, [editing]);
  useEffect(() => () => active.current?.abort(), [api]);
  const aliases = tables.map((table) => table.alias.trim());
  const invalidTables = tables.some((table) => !table.file || !table.alias.trim()) || new Set(aliases).size !== aliases.length;
  const files = [file, ...tables.map((table) => table.file)];
  const limit = Math.min(state.max_import_bytes, 8 * 1024 * 1024);
  const overBudget = files.some((item) => item?.size === 0) || files.reduce((sum, item) => sum + (item?.size ?? 0), 0) > limit;
  const ready = file && !invalidTables && !overBudget;
  const sample = page?.sample;

  function invalidate() {
    setPage(undefined); setError(''); setKey(crypto.randomUUID());
  }

  async function run(task: (signal: AbortSignal) => Promise<void>) {
    if (active.current || saved) { return; }
    const controller = new AbortController();
    active.current = controller; setBusy(true); setError('');
    try { await task(controller.signal); }
    catch (error_) {
      if (!controller.signal.aborted && isTabularConflict(error_)) {
        setKey(crypto.randomUUID());
        try {
          const canonical = await api.discover(controller.signal);
          if (!controller.signal.aborted) { onBaseReloaded(canonical, error_.message); }
        } catch { if (!controller.signal.aborted) { setError(copy.tabularReloadFailed); } }
      } else if (!controller.signal.aborted) { setError(error_ instanceof Error ? error_.message : copy.importFailed); }
    }
    if (!controller.signal.aborted) { active.current = null; setBusy(false); }
  }

  async function input(signal: AbortSignal, recipe: Step[]): Promise<Preparation> {
    if (!file || !ready) { throw new Error(copy.importFailed); }
    const invalid = es ? 'Usa un CSV con codificación UTF-8.' : 'Use a UTF-8 CSV.';
    const csv_text = await readCsv(file, signal, invalid);
    const entries = await Promise.all(tables.map(async (table) => {
      if (!table.file) { throw new Error(copy.importFailed); }
      return [table.alias.trim(), await readCsv(table.file, signal, invalid)];
    }));
    return { csv_text, tables: Object.fromEntries(entries), steps: recipe };
  }

  function preview(recipe: Step[], offset = 0, previous: number[] = []) {
    return run(async (signal) => {
      const result = await api.sample(await input(signal, recipe), offset, signal);
      if (!signal.aborted) { setPage({ sample: result, offset, previous }); }
    });
  }

  function apply(recipe: Step[]) {
    invalidate(); setSteps(recipe); setEdit(undefined);
    if (ready) { void preview(recipe); }
  }

  function move(index: number, by: number) {
    const next = [...steps];
    next.splice(index + by, 0, ...next.splice(index, 1));
    apply(next);
  }

  function save() {
    if (!sample || edit || !(target || name.trim())) { return; }
    return run(async (signal) => {
      const result = await api.savePrepared(await input(signal, steps), target ? 'reimport' : 'create', target || name.trim(), state, key, signal);
      if (signal.aborted) { return; }
      setSaved(true);
      try { await onImported(result.version); }
      catch (error_) { throw new Error(copy.reloadFailed, { cause: error_ }); }
    });
  }

  function updateTable(id: string, update: Partial<InputTable>) {
    invalidate(); setTables(tables.map((item) => item.id === id ? { ...item, ...update } : item));
  }

  return <section className="dv-prep" aria-busy={busy}>
    <p>{es ? 'Preparación de archivos de hasta 8 MiB y 100.000 filas en total.' : 'Prepare up to 8 MiB and 100,000 rows in total.'}</p>
    <fieldset disabled={busy || saved}>
      <div className="dv-prep-line">
        <label>{es ? 'Destino' : 'Destination'}<select value={target} onChange={(event) => {
          setTarget(event.target.value); setKey(crypto.randomUUID()); setError('');
        }}><option value="">{es ? 'Nueva fuente' : 'New source'}</option>
          {sources.map((source) => <option key={source.id} value={source.id}>{es ? 'Reimportar' : 'Reimport'}: {source.name}</option>)}
        </select></label>
        {target ? <button type="button" className="dv-button-secondary" disabled={!!edit} onClick={() => run(async (signal) => {
          const loaded = await api.recipe(target, signal);
          if (!signal.aborted) { invalidate(); setSteps(loaded); }
        })}>{steps.length ? (es ? 'Reemplazar con pasos guardados' : 'Replace with saved steps') : (es ? 'Cargar pasos guardados' : 'Load saved steps')}</button>
          : <label>{es ? 'Nombre de destino' : 'Destination name'}<input value={name} maxLength={128} onChange={(event) => {
            setName(event.target.value); setKey(crypto.randomUUID());
          }} /></label>}
      </div>
      {target && <p>{copy.rules}</p>}
      <label>{es ? 'CSV principal' : 'Primary CSV'}<input type="file" accept=".csv,text/csv" onChange={(event) => {
        invalidate(); setFile(event.target.files?.[0]);
      }} /></label>
      {tables.map((table, index) => <div key={table.id} className="dv-prep-line">
        <label>Alias {index + 1}<input value={table.alias} onChange={(event) => updateTable(table.id, { alias: event.target.value })} /></label>
        <label>{es ? 'CSV secundario' : 'Secondary CSV'} {index + 1}<input type="file" accept=".csv,text/csv"
          onChange={(event) => updateTable(table.id, { file: event.target.files?.[0] })} /></label>
        <button type="button" className="dv-button-secondary" onClick={() => {
          invalidate(); setTables(tables.filter((item) => item.id !== table.id));
        }}>{es ? 'Quitar tabla' : 'Remove table'}</button>
      </div>)}
      {invalidTables && <p>{es ? 'Cada tabla necesita un archivo y un alias único.' : 'Each table needs a file and a unique alias.'}</p>}
      {overBudget && <p role="alert">{es ? 'Usa archivos no vacíos. Límite total en bytes:' : 'Use nonempty files. Combined byte limit:'} {limit.toLocaleString(locale)}</p>}
      <div className="dv-prep-line">
        <button type="button" className="dv-button-secondary" onClick={() => {
          invalidate(); setTables([...tables, { id: crypto.randomUUID(), alias: '' }]);
        }}>{es ? 'Añadir tabla CSV' : 'Add CSV table'}</button>
        <button type="button" className="dv-button-secondary" disabled={!ready || !!edit} onClick={() => preview(steps)}>
          {es ? 'Vista previa' : 'Preview'}</button>
      </div>
    </fieldset>
    {busy && !saved && <div className="dv-prep-line"><span role="status">{es ? 'Procesando…' : 'Processing…'}</span>
      <button type="button" className="dv-button-secondary" onClick={() => {
        active.current?.abort(); active.current = null; setBusy(false);
      }}>{es ? 'Cancelar solicitud' : 'Cancel request'}</button></div>}
    {error && <p role="alert">{error}</p>}
    <fieldset disabled={busy || saved}>
      {page && sample && <>
        <div className="dv-prep-line"><span role="status">{sample.rows.length ? `${page.offset + 1}–${page.offset + sample.rows.length}` : '0'} {es ? 'de' : 'of'} {sample.row_count.toLocaleString(locale)} {es ? 'filas' : 'rows'}</span>
          {!!page.previous.length && <button type="button" className="dv-button-secondary" onClick={() => preview(steps, page.previous.at(-1), page.previous.slice(0, -1))}>{es ? 'Anterior' : 'Previous'}</button>}
          {sample.next_offset !== null && <button type="button" className="dv-button-secondary" onClick={() => preview(steps, sample.next_offset ?? 0, [...page.previous, page.offset])}>{es ? 'Siguiente' : 'Next'}</button>}
        </div>
        <div className="dv-prep-grid" key={page.offset}>
          <table aria-label={es ? 'Muestra de datos' : 'Data sample'}><thead><tr>{sample.schema.map((field) => <th scope="col" key={field.name}>
            <button type="button" disabled={!!edit || steps.length >= 64} onClick={() => setEdit({ index: steps.length, step: typeStep(field) })}>{field.name}</button>
            <span>{es ? 'Aplicado' : 'Applied'}: {labels[field.physical_type]}</span>
            {field.suggested_type && field.suggested_type.physical_type !== field.physical_type && <span>{es ? 'Inferido' : 'Inferred'}: {labels[field.suggested_type.physical_type]}</span>}
          </th>)}</tr></thead><tbody>{sample.rows.map((row, index) => <tr key={index}>{sample.schema.map(({ name: column }) =>
            <td key={column}>{row[column] ?? <em>{es ? 'Nulo' : 'Null'}</em>}</td>)}</tr>)}</tbody></table>
        </div>
      </>}
      {(file || steps.length > 0 || target) && <>
        <h4>{es ? 'Pasos' : 'Steps'} ({steps.length}/64)</h4>
        <ol>{steps.map((step, index) => <li key={index}><div className="dv-prep-line">
          <button type="button" className="dv-prep-step" disabled={!!edit} onClick={() => setEdit({ index, step })}>
            {names[step.op]}: {description(step, es)}</button>
          <div className="dv-prep-actions">
            {[-1, 1, 0].map((by) => {
              const action = by === 0 ? (es ? 'Eliminar' : 'Delete') : by < 0 ? (es ? 'Subir' : 'Move up') : (es ? 'Bajar' : 'Move down');
              return <button key={by} type="button" className="dv-button-secondary" title={action} aria-label={`${action}: ${index + 1}`}
                disabled={!!edit || index + by < 0 || index + by >= steps.length}
                onClick={() => by ? move(index, by) : apply(steps.filter((_, i) => i !== index))}>
                <svg aria-hidden="true" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.6">
                  <path d={by === 0 ? 'M3 3l10 10M3 13L13 3' : by < 0 ? 'M2 11l6-6 6 6' : 'M2 5l6 6 6-6'} />
                </svg></button>;
            })}
          </div>
        </div></li>)}</ol>
        {edit ? <form ref={editor} onSubmit={(event) => {
          event.preventDefault(); const next = [...steps]; next[edit.index] = edit.step; apply(next);
        }}>
          <StepEditor step={edit.step} columns={sample?.schema.map((field) => field.name) ?? []} aliases={aliases} locale={locale}
            change={(step) => setEdit({ ...edit, step })} />
          <div className="dv-prep-line"><button type="submit" className="dv-button-secondary">{es ? 'Aplicar paso' : 'Apply step'}</button>
            <button type="button" className="dv-button-secondary" onClick={() => setEdit(undefined)}>{es ? 'Cancelar edición' : 'Cancel edit'}</button></div>
        </form> : <div className="dv-prep-line">
          <button type="button" className="dv-button-secondary" disabled={steps.length >= 64} onClick={() => setEdit({ index: steps.length, step: typeStep(sample?.schema[0]) })}>
            {es ? 'Añadir paso' : 'Add step'}</button>
          <button type="button" className="dv-button-primary" disabled={!sample || !(target || name.trim())} onClick={save}>
            {target ? (es ? 'Reimportar en borrador' : 'Reimport as draft') : (es ? 'Guardar borrador' : 'Save draft')}</button>
        </div>}
      </>}
    </fieldset>
  </section>;
}
