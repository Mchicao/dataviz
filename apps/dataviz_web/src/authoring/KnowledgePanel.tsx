import { useCallback, useLayoutEffect, useRef, useState } from 'react';
import type { RuntimeFetch } from '../runtime/http';
import { usePanelFocus } from '../usePanelFocus';
import { KnowledgeClient, knowledgeError } from './knowledgeClient';
import type { Citation, DocumentWindow, KnowledgeResults } from './knowledgeClient';
import './knowledge.css';
import { counted, tr } from '../uiText';

export interface KnowledgeConnection {
  projectId: string;
  contextKey: symbol;
  fetchImpl: RuntimeFetch;
}

function Passage({ item, page }: { item: Citation; page: DocumentWindow }) {
  const chars = Array.from(page.text);
  const first = Math.max(0, item.char_start - page.char_start);
  const last = Math.min(chars.length, item.char_end - page.char_start);
  return <p className="dv-knowledge-text">{last > first ? <>
    {chars.slice(0, first).join('')}<mark>{chars.slice(first, last).join('')}</mark>{chars.slice(last).join('')}
  </> : page.text}</p>;
}

function DocumentReader({ item, projectId, client, onError }: {
  item: Citation; projectId: string; client: KnowledgeClient; onError: (error: unknown) => void;
}) {
  const [starts, setStarts] = useState([0]);
  const [page, setPage] = useState<DocumentWindow>();
  const start = starts.at(-1);
  const reader = usePanelFocus<HTMLElement>(true, 'h3');
  useLayoutEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    setPage(undefined);
    reader.current?.querySelector('h3')?.focus();
    void client.getProjectKnowledgeDocument(projectId, item.source_id, item.document_id, {
      chunkId: item.chunk_id, charStart: start, signal,
    }).then((result) => {
      if (signal.aborted) {return;}
      if (result.content_checksum !== item.content_checksum || (!start && !result.chunk_ids.includes(item.chunk_id))) {
        throw new Error(tr('El documento cambió.', 'The document changed.'));
      }
      setPage(result);
    }).catch((error: unknown) => {if (!signal.aborted) {onError(error);}});
    return () => controller.abort();
  }, [client, projectId, item, start, onError, reader]);

  const next = page?.next_char_start ?? null;
  return <article ref={reader} aria-label={tr('Pasaje citado', 'Cited passage')}>
    <h3 tabIndex={-1}>{item.title}</h3>
    <p aria-live="polite" className="dv-knowledge-meta">{page
      ? tr(`${item.source_id} · Caracteres ${page.char_start + 1}–${page.char_end} de ${page.total_chars}`, `${item.source_id} · Characters ${page.char_start + 1}–${page.char_end} of ${page.total_chars}`)
      : tr('Cargando pasaje…', 'Loading passage…')}</p>
    {page && <Passage item={item} page={page} />}
    {page && (starts.length > 1 || next !== null) && <div className="dv-knowledge-pages">
      {starts.length > 1 && <button type="button" className="dv-button-secondary" onClick={() => setStarts(starts.slice(0, -1))}>{tr('Anterior', 'Previous')}</button>}
      {next !== null && <button type="button" className="dv-button-secondary" onClick={() => setStarts([...starts, next])}>{tr('Siguiente', 'Next')}</button>}
    </div>}
  </article>;
}

export default function KnowledgePanel({ projectId, fetchImpl, onClose }: KnowledgeConnection & { onClose: () => void }) {
  const [client] = useState(() => new KnowledgeClient(fetchImpl));
  const [query, setQuery] = useState('');
  const [results, setResults] = useState<KnowledgeResults>();
  const [selected, setSelected] = useState<Citation>();
  const [status, setStatus] = useState('');
  const [error, setError] = useState('');
  const input = useRef<HTMLInputElement>(null);
  const pending = useRef<AbortController | null>(null);
  useLayoutEffect(() => () => pending.current?.abort(), []);

  const fail = useCallback((cause: unknown) => {
    setSelected(undefined);
    setResults(undefined);
    setStatus('');
    setError(knowledgeError(cause));
    if (input.current?.closest('.dv-knowledge')?.contains(document.activeElement)) {input.current.focus();}
  }, []);

  const search = (text: string, delay: number) => {
    pending.current?.abort();
    setQuery(text);
    setResults(undefined);
    setSelected(undefined);
    setError('');
    setStatus('');
    if (!text.trim()) {return;}
    const controller = new AbortController();
    pending.current = controller;
    const { signal } = controller;
    const run = () => {
      setStatus(tr('Buscando…', 'Searching…'));
      void client.searchProjectKnowledge(projectId, text, { signal }).then((data) => {
        if (signal.aborted) {return;}
        setResults(data);
        const count = data.items.length;
        setStatus(count === 0 ? tr('No se encontraron pasajes.', 'No passages found.') : `${counted(count, ['pasaje', 'pasajes'], ['passage', 'passages'])}${data.truncated ? tr(' · Acota la búsqueda para ver más.', ' · Narrow the search to see more.') : ''}`);
      }).catch((error_: unknown) => {if (!signal.aborted) {fail(error_);}});
    };
    if (!delay) {run(); return;}
    const timer = window.setTimeout(run, delay);
    signal.addEventListener('abort', () => window.clearTimeout(timer), { once: true });
  };

  return <div className="dv-knowledge" onKeyDown={(event) => {
    if (event.key !== 'Escape' || event.nativeEvent.isComposing) {return;}
    event.preventDefault();
    event.stopPropagation();
    if (selected) {setSelected(undefined);} else {onClose();}
  }}>
    <form role="search" onSubmit={(event) => {event.preventDefault(); search(query, 0);}}>
      <label htmlFor="dv-knowledge-search">{tr('Documentos del proyecto', 'Project documents')}</label>
      <input id="dv-knowledge-search" type="search" ref={input} value={query} maxLength={500} required
        onChange={(event) => search(event.target.value, 350)} />
      <button type="submit" className="dv-button-primary" disabled={!query.trim()}>{tr('Buscar', 'Search')}</button>
    </form>
    <p aria-live="polite" className="dv-knowledge-meta" hidden={!!selected}>{status}</p>
    {error && <p role="alert">{error}</p>}
    {results && results.items.length > 0 && <ul>
      {results.items.map((item) => {
        const open = item === selected;
        return <li key={item.chunk_id} hidden={!!selected && !open}>
          <button type="button" className="dv-knowledge-result" aria-expanded={open}
            onClick={() => setSelected(open ? undefined : item)}>
            {open ? tr('Volver a resultados', 'Back to results') : <>
              <strong>{item.title}</strong>
              <span className="dv-knowledge-meta">{item.source_id} · {item.heading || tr(`Relevancia: ${item.score.toLocaleString('es')}`, `Relevance: ${item.score.toLocaleString('en')}`)}</span>
              <span>{item.snippet}</span>
            </>}
          </button>
          {open && <DocumentReader client={client} projectId={projectId} item={item} onError={fail} />}
        </li>;
      })}
    </ul>}
  </div>;
}
