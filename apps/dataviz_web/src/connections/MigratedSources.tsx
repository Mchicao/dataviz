import { useEffect, useId, useRef, useState } from 'react';
import type { FormEvent } from 'react';
import { useReturnFocus } from '../useReturnFocus';
import type { RemoteDurableVersion } from '../authoring/types';
import type { ConnectionsApi, ConnectionState } from './api';
import { connectionCopy } from './copy';
import type { ConnectionsLocale } from './copy';
import { MAX_TABLES_PER_LOAD, groupByServer } from './migrated';
import { MigrationNotes } from './MigrationNotes';
import { SourceQueries } from './SourceQueries';
import type { DatabaseTable, MigratedReport, ServerGroup, SkippedColumn } from './migrated';

interface Props {
  api: ConnectionsApi;
  state: ConnectionState;
  canImport: boolean;
  locale: ConnectionsLocale;
  onImported: (version: RemoteDurableVersion) => void | Promise<void>;
  onBaseReloaded: (state: ConnectionState, message: string) => void;
}

type Skipped = Record<string, SkippedColumn[]>;

function Login({ group, disabled, locale, onSave, onRemove }: {
  group: ServerGroup; disabled: boolean; locale: ConnectionsLocale;
  onSave: (username: string, password: string) => Promise<boolean>; onRemove: () => Promise<boolean>;
}) {
  const copy = connectionCopy(locale).migrated;
  const id = useId();
  const [editing, setEditing] = useState(false);
  const [box, returnFocus] = useReturnFocus<HTMLDivElement>();
  if (group.signedIn && !editing) {
    return <div className="dv-migrated-row" ref={box}>
      <span>{copy.signedInAs(group.username)}</span>
      <button type="button" data-login="change" disabled={disabled} onClick={() => { setEditing(true); returnFocus('[name="username"]'); }}>{copy.changeLogin}</button>
      <button type="button" data-login="remove" disabled={disabled} onClick={() => {
        void onRemove().then((removed) => returnFocus(removed ? '[name="username"]' : '[data-login="remove"]'));
      }}>{copy.removeLogin}</button>
    </div>;
  }
  const save = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = event.currentTarget;
    const values = new FormData(form);
    const username = String(values.get('username') ?? '').trim();
    const password = String(values.get('password') ?? '');
    if (!username || !password) { return; }
    const saved = await onSave(username, password);
    const typed = form.elements.namedItem('password');
    if (typed instanceof HTMLInputElement) { typed.value = ''; }
    if (saved) { setEditing(false); }
    returnFocus(saved ? '[data-login="change"]' : '[name="password"]');
  };
  return <div ref={box}><form className="dv-migrated-login" onSubmit={(event) => { void save(event); }}>
    <label htmlFor={`${id}-user`}>{copy.username}</label>
    <input id={`${id}-user`} name="username" defaultValue={group.username} maxLength={128} required autoComplete="off" spellCheck={false} />
    <label htmlFor={`${id}-password`}>{copy.password}</label>
    <input id={`${id}-password`} name="password" type="password" maxLength={1024} required autoComplete="new-password" />
    <p>{copy.loginNote}</p>
    <div className="dv-migrated-row">
      <button type="submit" className="dv-button-primary" disabled={disabled}>{copy.saveLogin}</button>
      {editing && <button type="button" disabled={disabled} onClick={() => { setEditing(false); returnFocus('[data-login="change"]'); }}>{copy.cancel}</button>}
    </div>
  </form></div>;
}

function Table({ table, disabled, locale, tested, skipped, onTest, onLoad }: {
  table: DatabaseTable; disabled: boolean; locale: ConnectionsLocale; tested: boolean; skipped: SkippedColumn[];
  onTest: () => void; onLoad: () => void;
}) {
  const copy = connectionCopy(locale).migrated;
  const signedIn = table.status === 'connected' || table.status === 'loaded';
  return <li>
    <div className="dv-migrated-row">
      <strong>{table.entity}</strong>
      <span>{table.loaded_at === null ? copy.notLoaded : copy.loaded(table.loaded_rows, table.loaded_at)}</span>
      {signedIn && <>
        <button type="button" disabled={disabled} aria-label={copy.testTable(table.entity)} onClick={onTest}>{copy.test}</button>
        <button type="button" disabled={disabled} aria-label={copy.loadTable(table.entity)} onClick={onLoad}>{table.status === 'loaded' ? copy.reload : copy.load}</button>
      </>}
    </div>
    {tested && <p role="status">{copy.tested}</p>}
    {table.missing_columns.length > 0 && <p>{copy.missingColumns(table.missing_columns)}</p>}
    {skipped.length > 0 && <div>
      <p>{copy.skippedColumns}</p>
      <ul>{skipped.map((column) => <li key={column.name}>{column.name}: {column.reason}</li>)}</ul>
    </div>}
    {table.custom_sql.length > 0 && <details>
      <summary>{copy.customSql}</summary>
      {[...new Set(table.custom_sql)].map((sql) => <pre key={sql}>{sql}</pre>)}
    </details>}
  </li>;
}

export function MigratedSources({ api, state, canImport, locale, onImported, onBaseReloaded }: Props) {
  const texts = connectionCopy(locale);
  const copy = texts.migrated;
  const [{ sources, warnings, advice, tablesWithCode }, setReport] = useState<MigratedReport>({ sources: [], warnings: [], advice: [], tablesWithCode: 0 });
  const [work, setWork] = useState<'' | 'login' | 'test' | 'load'>('');
  const [error, setError] = useState('');
  const [tested, setTested] = useState('');
  const [notice, setNotice] = useState('');
  const [skipped, setSkipped] = useState<Skipped>({});
  const [revision, setRevision] = useState(0);
  const active = useRef<AbortController | null>(null);
  const attempt = useRef<{ key: string; identity: string } | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    api.migratedReport(controller.signal).then((report) => {
      if (!controller.signal.aborted) { setReport(report); }
    }).catch((error_: unknown) => {
      if (!controller.signal.aborted) { setError(error_ instanceof Error ? error_.message : connectionCopy(locale).loadFailed); }
    });
    return () => controller.abort();
  }, [api, state.base_version, revision]);
  useEffect(() => () => active.current?.abort(), [api]);

  async function run(kind: 'login' | 'test' | 'load', action: (signal: AbortSignal) => Promise<void>): Promise<boolean> {
    if (active.current || !canImport) { return false; }
    const controller = new AbortController();
    active.current = controller;
    setWork(kind); setError(''); setTested(''); setNotice('');
    let done = false;
    try {
      await action(controller.signal);
      done = !controller.signal.aborted;
    } catch (error_) {
      if (!controller.signal.aborted) { setError(error_ instanceof Error ? error_.message : texts.importFailed); }
    }
    active.current = null;
    if (!controller.signal.aborted) { setWork(''); }
    return done;
  }

  const saveLogin = async (server: string, username: string, password: string) => {
    const saved = await run('login', (signal) => api.saveLogin(server, username, password, signal));
    if (saved) { setNotice(copy.loginSaved); setRevision((value) => value + 1); }
    return saved;
  };
  const removeLogin = async (server: string) => {
    const removed = await run('login', (signal) => api.removeLogin(server, signal));
    if (removed) { setNotice(copy.loginRemoved); setRevision((value) => value + 1); }
    return removed;
  };
  const test = (entity: string) => run('test', async (signal) => {
    const columns = await api.testSource(entity, signal);
    if (signal.aborted) { return; }
    setTested(entity);
    setSkipped((current) => ({ ...current, [entity]: columns }));
  });
  const load = (entities: string[]) => run('load', async (signal) => {
    const identity = JSON.stringify([entities, state.base_version, state.base_checksum]);
    if (attempt.current?.identity !== identity) { attempt.current = { key: crypto.randomUUID(), identity }; }
    try {
      const result = await api.loadSources(entities, state, attempt.current.key, signal);
      if (signal.aborted) { return; }
      attempt.current = null;
      setSkipped((current) => ({ ...current, ...Object.fromEntries(entities.map((entity) => [entity, []])), ...result.skipped }));
      try { await onImported(result.version); }
      catch { if (!signal.aborted) { setError(texts.reloadFailed); } }
    } catch (error_) {
      if (signal.aborted || !(error_ instanceof Error && 'code' in error_ && error_.code === 'TABULAR_CONFLICT')) { throw error_; }
      attempt.current = null;
      const canonical = await api.discover(signal);
      if (!signal.aborted) { onBaseReloaded(canonical, error_.message); }
    }
  });

  const notes = <MigrationNotes warnings={warnings} advice={advice} locale={locale} />;
  if (sources.length === 0) { return <>{notes}{error && <p role="alert">{error}</p>}</>; }
  const disabled = work !== '' || !canImport;
  const refused = sources.filter((source) => source.status === 'unsupported');
  return <>{notes}<section className="dv-migrated" aria-label={copy.heading} aria-busy={work !== ''}>
    <h4>{copy.heading}</h4>
    {sources.length > refused.length && <p>{copy.intro}</p>}
    {error && <p role="alert">{error}</p>}
    <p role="status">{work === 'load' ? copy.loading : notice}</p>
    {groupByServer(sources).map((group) => {
      const pending = group.tables.filter((table) => table.status !== 'loaded');
      const next = (pending.length > 0 ? pending : group.tables).slice(0, MAX_TABLES_PER_LOAD).map((table) => table.entity);
      return <div key={group.server} role="group" aria-label={group.label}>
        <h5>{group.label}</h5>
        {group.available ? <Login group={group} disabled={disabled} locale={locale}
          onSave={(username, password) => saveLogin(group.server, username, password)}
          onRemove={() => removeLogin(group.server)} /> : <p>{copy.connectorUnavailable}</p>}
        <ul className="dv-migrated-list">{group.tables.map((table) => <Table key={table.entity} table={table} disabled={disabled} locale={locale}
          tested={tested === table.entity} skipped={skipped[table.entity] ?? []}
          onTest={() => { void test(table.entity); }} onLoad={() => { void load([table.entity]); }} />)}</ul>
        {group.available && group.signedIn && group.tables.length > 1 && <button type="button" className="dv-button-primary" disabled={disabled}
          onClick={() => { void load(next); }}>{pending.length > 0 ? copy.loadMany(next.length) : copy.reloadMany(next.length)}</button>}
      </div>;
    })}
    {refused.length > 0 && <details>
      <summary>{copy.unsupported(refused.length)}</summary>
      <ul>{refused.map((source) => <li key={source.entity}><strong>{source.entity}</strong>: {source.reason}</li>)}</ul>
    </details>}
    {!canImport && <p>{texts.noPermission}</p>}
  </section>{tablesWithCode > 0 && <SourceQueries api={api} tables={tablesWithCode} version={state.base_version} locale={locale} />}</>;
}
