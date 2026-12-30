import type { RemoteDurableHead, RemoteHistoryPage, RemoteVersionMetadata } from './types';
import { validateCanonicalInteractionIR, validateCanonicalPresentationIR, validateCanonicalSemanticModel } from './types';
import { isRemoteChecksum, remoteHeadDocument } from './remoteHead';
import { describeServiceRefusal, serviceCodeOf } from './serviceRefusal';
import { tr } from '../uiText';

function record(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) { throw new Error(tr('Respuesta de historial inválida.', 'Invalid history response.')); }
  return value as Record<string, unknown>;
}
function positive(value: unknown): value is number { return Number.isSafeInteger(value) && Number(value) > 0; }
function metadata(value: unknown): RemoteVersionMetadata {
  const row = record(value);
  if (typeof row.id !== 'string' || !row.id || !positive(row.version_number)
    || typeof row.checksum !== 'string' || !isRemoteChecksum(row.checksum)
    || typeof row.created_at !== 'string' || !Number.isFinite(Date.parse(row.created_at))
    || ![row.message, row.created_by, row.parent_version_id].every((item) => item === null || typeof item === 'string')) {
    throw new Error(tr('Metadatos de versión inválidos.', 'Invalid version metadata.'));
  }
  return row as unknown as RemoteVersionMetadata;
}

export class RemoteHistory {
  private fetch: (path: string) => Promise<Response>;
  private project: string;
  private active: () => boolean;
  private epoch = 0;
  private listeners = new Set<() => void>();
  private requests = new Map<string, Promise<RemoteDurableHead>>();
  private pinnedDetails = new Set<string>();
  private detailRecency = new Set<string>();
  private state: {
    page: RemoteHistoryPage | null;
    details: ReadonlyMap<string, RemoteDurableHead>;
    loading: boolean;
    pending: ReadonlySet<string>;
    error: string;
    retry: (() => void) | null;
  } = { details: new Map(), error: '', loading: false, page: null, pending: new Set(), retry: null };

  constructor(fetch: (path: string) => Promise<Response>, project: string, active: () => boolean) {
    this.fetch = fetch;
    this.project = project;
    this.active = active;
  }
  snapshot = () => this.state;
  subscribe = (listener: () => void) => { this.listeners.add(listener); return () => { this.listeners.delete(listener); }; };
  pinDetails(selected?: string, comparison?: string) {
    this.pinnedDetails = new Set([selected, comparison].filter((id): id is string => id !== undefined));
  }
  private markRecent(id: string) {
    this.detailRecency.delete(id);
    this.detailRecency.add(id);
  }
  private cacheDetail(detail: RemoteDurableHead) {
    const details = new Map(this.state.details).set(detail.id, detail);
    this.markRecent(detail.id);
    for (const id of this.detailRecency) {
      if (details.size <= 32) {break;}
      if (id === this.state.page?.anchor?.id || this.pinnedDetails.has(id)) {continue;}
      details.delete(id);
      this.detailRecency.delete(id);
    }
    this.update({ details });
  }
  private update(patch: Partial<typeof this.state>) {
    this.state = { ...this.state, ...patch };
    this.listeners.forEach((listener) => listener());
  }
  private current(epoch: number) {
    if (!this.active() || epoch !== this.epoch) { throw new DOMException('Proyecto remoto cambiado', 'AbortError'); }
  }
  private async read(suffix: string, epoch: number): Promise<Record<string, unknown>> {
    this.current(epoch);
    const response = await this.fetch(`/api/projects/${encodeURIComponent(this.project)}/authoring/versions${suffix}`);
    const body: unknown = await response.json().catch(() => null);
    this.current(epoch);
    if (!response.ok) {
      if ([401, 403, 404].includes(response.status)) {
        this.detailRecency.clear();
        this.update({ details: new Map(), page: null });
      }
      const refusal = describeServiceRefusal('read', response.status, serviceCodeOf(body));
      throw new Error(`${tr('No se pudo leer el historial.', 'The history could not be read.')} ${refusal.reason}${refusal.retry ? ` ${tr('Reintenta o recarga desde el servicio.', 'Retry or reload from the service.')}` : ''}`);
    }
    const envelope = record(body);
    if (envelope.schema_version !== '1.0' || envelope.project_id !== this.project) { throw new Error(tr('Respuesta de historial incompatible con este proyecto.', 'The history response does not match this project.')); }
    return envelope;
  }
  private async page(cursor: string | null, epoch: number): Promise<RemoteHistoryPage> {
    const body = await this.read(`?limit=50${cursor ? `&cursor=${encodeURIComponent(cursor)}` : ''}`, epoch);
    const anchor = body.anchor === null ? null : record(body.anchor);
    const rows = Array.isArray(body.versions) ? body.versions.map(metadata) : [];
    if (!Array.isArray(body.versions) || rows.length > 50
      || (anchor && (typeof anchor.id !== 'string' || !positive(anchor.version_number)))
      || typeof body.has_more !== 'boolean'
      || (body.has_more ? typeof body.next_cursor !== 'string' || !body.next_cursor || !rows.length : body.next_cursor !== null)
      || (body.published_version === null ? body.published_version_id !== null : !positive(body.published_version) || typeof body.published_version_id !== 'string')
      || rows.some((row, i) => !anchor || row.version_number > Number(anchor.version_number) || (i > 0 && row.version_number >= rows[i - 1].version_number))
      || new Set(rows.map((row) => row.id)).size !== rows.length) { throw new Error(tr('Página de historial inválida.', 'Invalid history page.')); }
    return { ...body, versions: rows } as unknown as RemoteHistoryPage;
  }
  async bootstrap(): Promise<RemoteDurableHead> {
    const epoch = ++this.epoch;
    this.requests.clear();
    this.detailRecency.clear();
    this.update({ details: new Map(), error: '', loading: true, pending: new Set(), retry: null });
    try {
      const page = await this.page(null, epoch);
      if (!page.anchor || page.versions[0]?.id !== page.anchor.id || page.versions[0].version_number !== page.anchor.version_number) { throw new Error(tr('El proyecto no tiene un head canónico disponible.', 'The project has no current version available.')); }
      const head = await this.detail(page.versions[0], epoch);
      this.current(epoch);
      this.update({ loading: false, page });
      return head;
    } catch (error) {
      if (this.active() && epoch === this.epoch) { this.update({ loading: false }); }
      throw error;
    }
  }
  async more(): Promise<void> {
    const previous = this.state.page;
    if (!previous?.next_cursor || this.state.loading) { return; }
    const epoch = this.epoch;
    this.update({ error: '', loading: true, retry: null });
    try {
      const page = await this.page(previous.next_cursor, epoch);
      if (page.anchor?.id !== previous.anchor?.id || page.anchor?.version_number !== previous.anchor?.version_number
        || page.next_cursor === previous.next_cursor
        || page.versions.some((row) => row.version_number >= previous.versions.at(-1)!.version_number)) { throw new Error(tr('El ancla del historial cambió. Recarga desde el servicio.', 'The history changed. Reload from the service.')); }
      const seen = new Set(previous.versions.map((row) => row.id));
      this.update({ page: { ...page, versions: [...previous.versions, ...page.versions.filter((row) => !seen.has(row.id))] } });
    } catch (error) {
      if (this.active() && epoch === this.epoch) { this.update({ error: error instanceof Error ? error.message : tr('No se pudo leer el historial.', 'The history could not be read.'), retry: () => { void this.more(); } }); }
    } finally {
      if (this.active() && epoch === this.epoch) { this.update({ loading: false }); }
    }
  }
  async detail(selector: Pick<RemoteVersionMetadata, 'id' | 'version_number'> & { checksum?: string }, epoch = this.epoch): Promise<RemoteDurableHead> {
    this.current(epoch);
    const cached = this.state.details.get(selector.id);
    if (cached) {
      if (cached.version_number !== selector.version_number || (selector.checksum && cached.checksum !== selector.checksum)) { throw new Error(tr('El detalle no coincide con la versión solicitada.', 'The detail does not match the requested version.')); }
      this.markRecent(selector.id);
      return cached;
    }
    const pending = this.requests.get(selector.id);
    if (pending) { await pending; return this.detail(selector, epoch); }
    const request = (async () => {
      this.update({ pending: new Set([...this.state.pending, selector.id]) });
      try {
        const body = await this.read(`/${encodeURIComponent(selector.id)}`, epoch);
        const row = metadata(body.version);
        const raw = record(body.version);
        if (row.id !== selector.id || row.version_number !== selector.version_number || (selector.checksum && row.checksum !== selector.checksum)) { throw new Error(tr('El detalle no coincide con la versión solicitada.', 'The detail does not match the requested version.')); }
        const detail: RemoteDurableHead = { ...row, interaction: validateCanonicalInteractionIR(raw.interaction), presentation: validateCanonicalPresentationIR(raw.presentation), semantic: validateCanonicalSemanticModel(raw.semantic) };
        if (detail.interaction.doc_id !== detail.presentation.doc_id) { throw new Error(tr('El detalle canónico no coincide con su documento.', 'The version detail does not match its document.')); }
        remoteHeadDocument({ head: detail, history: [], project_id: this.project, published_version: null });
        this.current(epoch);
        this.cacheDetail(detail);
        return detail;
      } finally {
        if (this.active() && epoch === this.epoch) {
          this.requests.delete(selector.id);
          const pending = new Set(this.state.pending);
          pending.delete(selector.id);
          this.update({ pending });
        }
      }
    })();
    this.requests.set(selector.id, request);
    return request;
  }
  async inspect(selector: Pick<RemoteVersionMetadata, 'id' | 'version_number'> & { checksum?: string }): Promise<void> {
    const epoch = this.epoch;
    this.update({ error: '', retry: null });
    try { await this.detail(selector, epoch); }
    catch (error) {
      if (this.active() && epoch === this.epoch) { this.update({ error: error instanceof Error ? error.message : tr('No se pudo leer la versión.', 'The version could not be read.'), retry: () => { void this.inspect(selector); } }); }
    }
  }
}
