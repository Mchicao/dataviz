import { useEffect, useRef, useState } from 'react';
import type { ConnectionsApi } from './api';
import { connectionCopy } from './copy';
import type { ConnectionsLocale } from './copy';
import { originName, queryDocument } from './sourceCode';
import type { SourceCode, SourceQuery } from './sourceCode';

const fileName = (name: string) => `${name.replace(/[^\p{L}\p{N} ._-]+/gu, '_').trim().slice(0, 100) || 'queries'}.pq`;

function save(name: string, queries: SourceQuery[]) {
  const link = document.createElement('a');
  link.href = URL.createObjectURL(new Blob([queryDocument(queries)], { type: 'text/plain;charset=utf-8' }));
  link.download = fileName(name);
  link.click();
  window.setTimeout(() => URL.revokeObjectURL(link.href), 0);
}

function Query({ query, locale }: { query: SourceQuery; locale: ConnectionsLocale }) {
  const copy = connectionCopy(locale).queries;
  const [copied, setCopied] = useState<'' | 'done' | 'failed'>('');
  const write = async () => {
    try { await navigator.clipboard.writeText(query.text); setCopied('done'); }
    catch { setCopied('failed'); }
  };
  return <div role="group" aria-label={query.name}>
    <div className="dv-migrated-row">
      <strong>{query.name}</strong>
      <span role="status">{copied === 'done' ? copy.copied : copied === 'failed' ? copy.copyFailed : ''}</span>
      <button type="button" aria-label={copy.copyQuery(query.name)} onClick={() => { void write(); }}>{copy.copy}</button>
    </div>
    <pre tabIndex={0} aria-label={copy.code(query.name)}>{query.text}</pre>
  </div>;
}

function Table({ table, locale }: { table: SourceCode; locale: ConnectionsLocale }) {
  const copy = connectionCopy(locale).queries;
  return <li><details>
    <summary>{table.entity}</summary>
    {table.origins.length > 0 ? <ul>{table.origins.map((origin) => <li key={JSON.stringify(origin)}>
      {[originName(origin.function, copy.origins), ...origin.location].join(' · ')}
    </li>)}</ul> : <p>{copy.noOrigin}</p>}
    {table.queries.map((query, index) => <Query key={`${index}-${query.name}`} query={query} locale={locale} />)}
    {table.incomplete && <p>{copy.incomplete}</p>}
    {table.queries.length > 0 && <button type="button" aria-label={copy.downloadTable(table.entity)}
      onClick={() => save(table.entity, table.queries)}>{copy.download}</button>}
  </details></li>;
}

export function SourceQueries({ api, tables, version, locale }: {
  api: ConnectionsApi; tables: number; version: number; locale: ConnectionsLocale;
}) {
  const copy = connectionCopy(locale).queries;
  const [open, setOpen] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [found, setFound] = useState<SourceCode[] | null>(null);
  const [error, setError] = useState('');
  const failure = useRef('');
  failure.current = connectionCopy(locale).loadFailed;

  useEffect(() => {
    if (!open) { return; }
    const controller = new AbortController();
    setError('');
    api.sourceQueries(controller.signal).then((result) => {
      if (!controller.signal.aborted) { setFound(result); }
    }).catch((error_: unknown) => {
      if (!controller.signal.aborted) { setError(error_ instanceof Error ? error_.message : failure.current); }
    });
    return () => controller.abort();
  }, [api, open, version, attempt]);

  return <details className="dv-migrated" onToggle={(event) => {
    if (event.target === event.currentTarget) { setOpen(event.currentTarget.open); }
  }}>
    <summary>{copy.heading(tables)}</summary>
    {error && <><p role="alert">{error}</p>
      <button type="button" onClick={() => setAttempt((value) => value + 1)}>{copy.retry}</button></>}
    {!found && !error && open && <p role="status">{copy.loading}</p>}
    {found && <>
      <p>{copy.intro}</p>
      <ul className="dv-migrated-list">{found.map((table) => <Table key={table.entity} table={table} locale={locale} />)}</ul>
      {found.length > 1 && <button type="button" onClick={() => save(copy.file, found.flatMap((table) => table.queries))}>{copy.downloadAll}</button>}
    </>}
  </details>;
}
