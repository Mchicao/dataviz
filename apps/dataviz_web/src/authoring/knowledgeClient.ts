import { Effect, Schema } from 'effect';
import { HttpRequestError, requestJsonEffect } from '../runtime/http';
import type { RuntimeFetch } from '../runtime/http';
import { tr } from '../uiText';

const metadata = {
  document_id: Schema.NonEmptyString,
  source_id: Schema.NonEmptyString,
  title: Schema.NonEmptyString,
  source_url: Schema.String,
  kind: Schema.String,
  updated_at: Schema.NullOr(Schema.String),
  content_checksum: Schema.NonEmptyString,
};
const range = { char_start: Schema.Int, char_end: Schema.Int };
const envelope = { project_id: Schema.NonEmptyString, as_of: Schema.String };
const citation = Schema.Struct({
  ...metadata,
  ...range,
  id: Schema.NonEmptyString,
  chunk_id: Schema.NonEmptyString,
  chunk_ix: Schema.Int,
  chunk_checksum: Schema.NonEmptyString,
  heading: Schema.optional(Schema.String),
  score: Schema.Finite,
  snippet: Schema.String,
  observed_at: Schema.String,
  context_before: Schema.NullOr(Schema.String),
  context_after: Schema.NullOr(Schema.String),
});
const search = Schema.Struct({
  ...envelope,
  schema_version: Schema.Literal('2.0.0'),
  retrieval_version: Schema.Literal('rag-v1'),
  query: Schema.String,
  truncated: Schema.Boolean,
  items: Schema.Array(citation),
});
const documentWindow = Schema.Struct({
  ...envelope,
  ...metadata,
  ...range,
  schema_version: Schema.Literal('1.0.0'),
  total_chars: Schema.Int,
  chunk_ids: Schema.Array(Schema.NonEmptyString),
  text: Schema.String,
  has_more: Schema.Boolean,
  next_char_start: Schema.NullOr(Schema.Int),
});

export type Citation = Schema.Schema.Type<typeof citation>;
export type KnowledgeResults = Schema.Schema.Type<typeof search>;
export type DocumentWindow = Schema.Schema.Type<typeof documentWindow>;

function segment(id: string) {
  if (!id.trim() || id === '.' || id === '..' || id.includes('/')) {throw new Error(tr('Referencia no válida.', 'Invalid reference.'));}
  return encodeURIComponent(id);
}

export class KnowledgeClient {
  private readonly fetchImpl: RuntimeFetch;

  constructor(fetchImpl: RuntimeFetch) {this.fetchImpl = fetchImpl;}

  private async get<T extends { project_id: string }>(projectId: string, path: string, schema: Schema.Codec<T, unknown>, signal?: AbortSignal) {
    const endpoint = `/api/projects/${segment(projectId)}/knowledge/${path}`;
    const result = await Effect.runPromise(requestJsonEffect({ endpoint, fetchImpl: this.fetchImpl, signal }).pipe(
      Effect.flatMap(Schema.decodeUnknownEffect(schema)),
    ));
    if (result.project_id !== projectId) {throw new Error(tr('El resultado pertenece a otro proyecto.', 'The result belongs to another project.'));}
    return result;
  }

  async searchProjectKnowledge(projectId: string, query: string, options: { limit?: number; sourceId?: string; signal?: AbortSignal } = {}) {
    const params = new URLSearchParams({ q: query.trim() });
    if (options.limit !== undefined) {params.set('limit', String(options.limit));}
    if (options.sourceId !== undefined) {params.set('source_ids', options.sourceId);}
    const result = await this.get(projectId, `search?${params}`, search, options.signal);
    if (result.query !== query.trim() || result.items.some((item) => item.id !== item.document_id
      || item.char_start < 0 || item.char_end - item.char_start !== Array.from(item.snippet).length
      || (options.sourceId !== undefined && item.source_id !== options.sourceId))) {
      throw new Error(tr('Resultados incompatibles con la búsqueda.', 'The results do not match the search.'));
    }
    return result;
  }

  async getProjectKnowledgeDocument(projectId: string, sourceId: string, documentId: string, options: {
    chunkId?: string; neighborChunks?: number; charStart?: number; maxChars?: number; signal?: AbortSignal;
  } = {}) {
    const params = new URLSearchParams();
    if (options.chunkId !== undefined) {params.set('chunk_id', options.chunkId);}
    if (options.neighborChunks !== undefined) {params.set('neighbor_chunks', String(options.neighborChunks));}
    if (options.charStart !== undefined) {params.set('char_start', String(options.charStart));}
    if (options.maxChars !== undefined) {params.set('max_chars', String(options.maxChars));}
    const path = `documents/${segment(sourceId)}/${segment(documentId)}`;
    const page = await this.get(projectId, params.size ? `${path}?${params}` : path, documentWindow, options.signal);
    if (page.source_id !== sourceId || page.document_id !== documentId || page.char_start < (options.charStart ?? 0)
      || page.char_end > page.total_chars || page.char_end - page.char_start > (options.maxChars ?? 8000)
      || page.char_end - page.char_start !== Array.from(page.text).length
      || (page.has_more ? page.next_char_start !== page.char_end || page.char_end <= page.char_start : page.next_char_start !== null)) {
      throw new Error(tr('El pasaje no corresponde al documento solicitado.', 'The passage does not match the requested document.'));
    }
    return page;
  }
}

export function knowledgeError(error: unknown): string {
  if (error instanceof HttpRequestError) {
    if (error.status === 401) {return tr('La sesión venció. Vuelve a iniciar sesión.', 'Your session expired. Sign in again.');}
    if (error.status === 403) {return tr('No tienes acceso a estos documentos.', 'You do not have access to these documents.');}
    if (error.status === 404) {return tr('El proyecto o el documento ya no está disponible.', 'The project or document is no longer available.');}
    if (error.status === 400) {return tr('Revisa los términos de búsqueda.', 'Check the search terms.');}
  }
  return tr('No se pudo completar la consulta. Vuelve a buscar.', 'The query could not be completed. Search again.');
}
