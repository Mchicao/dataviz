import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, test, vi } from 'vitest';
import { AgentPanel } from '../src/authoring/AgentPanel';
import { KnowledgeClient } from '../src/authoring/knowledgeClient';
import type { RuntimeFetch } from '../src/runtime/http';

afterEach(cleanup);

const now = '2026-11-01T12:00:00Z';
const metadata = {
  content_checksum: 'a'.repeat(64), document_id: 'Guía #1', source_id: 'Ventas & soporte',
  kind: 'document', source_url: 'https://example.test/guia', title: 'Política de ventas', updated_at: null,
};
const snippet = 'Margen neto';
const citation = {
  ...metadata, id: metadata.document_id, chunk_id: 'c:1', chunk_ix: 1, chunk_checksum: 'b'.repeat(64),
  snippet, observed_at: now, score: 4.5, context_before: null, context_after: null,
  char_start: 2, char_end: 2 + snippet.length,
};
const results = {
  schema_version: '2.0.0', retrieval_version: 'rag-v1', project_id: 'p', as_of: now,
  query: 'margen', items: [citation], truncated: false,
};
const text = `📊 ${snippet} por región.`;
const end = Array.from(text).length;
const page = {
  ...metadata, schema_version: '1.0.0', project_id: 'p', as_of: now,
  chunk_ids: ['c:1'], text, total_chars: end + 4, char_start: 0, char_end: end, has_more: true, next_char_start: end,
};
const json = (value: unknown, status = 200) => new Response(JSON.stringify(value), { status });
const panel = (fetchImpl: RuntimeFetch, projectId = 'p', contextKey = Symbol('session')) => (
  <AgentPanel knowledge={{ contextKey, fetchImpl, projectId }} proposal={null}
    onPlan={() => false} onApply={vi.fn()} onCollapse={vi.fn()} onReject={vi.fn()} />
);

async function open() {
  const design = screen.getByRole('tab', { name: 'Diseño' });
  design.focus();
  fireEvent.keyDown(design, { key: 'ArrowRight' });
  expect(document.activeElement).toBe(screen.getByRole('tab', { name: 'Conocimiento' }));
  return screen.findByRole<HTMLInputElement>('searchbox');
}

async function findCitation() {
  const input = await open();
  fireEvent.change(input, { target: { value: 'margen' } });
  fireEvent.submit(screen.getByRole('search'));
  return screen.findByRole('button', { name: /Política de ventas/ });
}

test.each(['1 passage', '2 passages'])('announces %s in English', async (expected) => {
  const items = expected === '1 passage' ? [citation] : [citation, { ...citation, chunk_id: 'c:2', chunk_ix: 2 }];
  const previous = document.documentElement.lang;
  document.documentElement.lang = 'en';
  try {
    render(panel(async () => json({ ...results, items })));
    fireEvent.click(screen.getByRole('tab', { name: 'Knowledge' }));
    fireEvent.change(await screen.findByRole('searchbox'), { target: { value: 'margen' } });
    fireEvent.submit(screen.getByRole('search'));
    await screen.findAllByRole('button', { name: /Política de ventas/ });
    expect(document.querySelector('.dv-knowledge-meta')?.textContent).toBe(expected);
  } finally {
    document.documentElement.lang = previous;
  }
});

test('reads the cited chunk, marks the exact Unicode range, pages and restores keyboard focus', async () => {
  const fetchImpl = vi.fn<RuntimeFetch>()
    .mockResolvedValueOnce(json(results))
    .mockResolvedValueOnce(json(page))
    .mockResolvedValueOnce(json({ ...page, char_start: end, char_end: end + 4, text: 'Fin.', chunk_ids: ['c:2'], has_more: false, next_char_start: null }))
    .mockResolvedValueOnce(json(page));
  render(panel(fetchImpl));
  const button = await findCitation();
  expect(button.textContent).toContain(snippet);
  expect(button.textContent).toContain('Ventas & soporte · Relevancia: 4,5');
  button.focus();
  fireEvent.click(button);
  await screen.findByRole('button', { name: 'Siguiente' });
  expect(screen.getByRole('article').textContent).toContain(text);
  expect(screen.getByText(snippet).tagName).toBe('MARK');
  expect(document.activeElement).toBe(screen.getByRole('heading', { name: metadata.title }));
  fireEvent.click(screen.getByRole('button', { name: 'Siguiente' }));
  await screen.findByText('Fin.');
  fireEvent.click(screen.getByRole('button', { name: 'Anterior' }));
  await screen.findByText(snippet);
  const path = '/api/projects/p/knowledge/documents/Ventas%20%26%20soporte/Gu%C3%ADa%20%231?chunk_id=c%3A1&char_start=';
  expect(fetchImpl.mock.calls.map(([url, init]) => [init.method, url])).toEqual([
    ['GET', '/api/projects/p/knowledge/search?q=margen'], ['GET', `${path}0`], ['GET', `${path}${end}`], ['GET', `${path}0`],
  ]);
  fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
  expect(document.activeElement).toBe(button);
  expect(screen.queryByRole('article')).toBeNull();
  fireEvent.keyDown(button, { key: 'Escape' });
  expect(document.activeElement).toBe(screen.getByRole('tab', { name: 'Diseño' }));
});

test.each([[401, 'sesión venció'], [403, 'No tienes acceso'], [404, 'no está disponible']] as const)('removes all citations on HTTP %i', async (status, message) => {
  const fetchImpl = vi.fn<RuntimeFetch>().mockResolvedValueOnce(json(results)).mockResolvedValueOnce(json({}, status));
  render(panel(fetchImpl));
  fireEvent.click(await findCitation());
  expect((await screen.findByRole('alert')).textContent).toContain(message);
  expect(screen.queryByText(metadata.title)).toBeNull();
  expect(screen.queryByText(snippet)).toBeNull();
  expect(fetchImpl).toHaveBeenCalledTimes(2);
});

test('shows available heading context and rejects a document revised after retrieval', async () => {
  const fetchImpl = vi.fn<RuntimeFetch>()
    .mockResolvedValueOnce(json({ ...results, items: [{ ...citation, heading: 'Rentabilidad regional' }] }))
    .mockResolvedValueOnce(json({ ...page, content_checksum: 'c'.repeat(64) }));
  render(panel(fetchImpl));
  const result = await findCitation();
  expect(result.textContent).toContain('Ventas & soporte · Rentabilidad regional');
  fireEvent.click(result);
  await screen.findByRole('alert');
  expect(screen.queryByRole('article')).toBeNull();
  expect(screen.queryByText(snippet)).toBeNull();
});

test.each(['new-project', 'p'])('drops results and aborts late document reads after changing project or session (%s)', async (projectId) => {
  const pending = Promise.withResolvers<Response>();
  const fetchImpl = vi.fn<RuntimeFetch>().mockResolvedValueOnce(json(results)).mockReturnValueOnce(pending.promise);
  const view = render(panel(fetchImpl));
  fireEvent.click(await findCitation());
  await screen.findByText('Cargando pasaje…');
  const signal = fetchImpl.mock.calls[1][1].signal;
  view.rerender(panel(fetchImpl, projectId));
  expect(signal?.aborted).toBe(true);
  expect(screen.queryByText(metadata.title)).toBeNull();
  await act(async () => {pending.resolve(json(page)); await pending.promise;});
  expect((await open()).value).toBe('');
  expect(screen.queryByText(snippet)).toBeNull();
});

test('aborts on edit before the debounced query starts and ignores a late response', async () => {
  const pending = Promise.withResolvers<Response>();
  const fetchImpl = vi.fn<RuntimeFetch>().mockReturnValueOnce(pending.promise).mockResolvedValueOnce(json({ ...results, query: 'costo', items: [] }));
  render(panel(fetchImpl));
  const input = await open();
  fireEvent.change(input, { target: { value: 'margen' } });
  fireEvent.submit(screen.getByRole('search'));
  await waitFor(() => expect(fetchImpl).toHaveBeenCalledOnce());
  fireEvent.change(input, { target: { value: 'costo' } });
  expect(fetchImpl.mock.calls[0][1].signal?.aborted).toBe(true);
  await screen.findByText('No se encontraron pasajes.');
  await act(async () => {pending.resolve(json(results)); await pending.promise;});
  expect(screen.queryByText(snippet)).toBeNull();
  expect(fetchImpl).toHaveBeenCalledTimes(2);
});

test('encodes filters and rejects responses for other projects or documents', async () => {
  const fetchImpl = vi.fn<RuntimeFetch>().mockResolvedValueOnce(json(results)).mockResolvedValueOnce(json(page));
  const client = new KnowledgeClient(fetchImpl);
  await expect(client.searchProjectKnowledge('otro', 'margen', { limit: 4, sourceId: metadata.source_id })).rejects.toThrow('otro proyecto');
  expect(fetchImpl.mock.calls[0][0]).toBe('/api/projects/otro/knowledge/search?q=margen&limit=4&source_ids=Ventas+%26+soporte');
  await expect(client.getProjectKnowledgeDocument('p', metadata.source_id, 'otro')).rejects.toThrow('no corresponde');
});
