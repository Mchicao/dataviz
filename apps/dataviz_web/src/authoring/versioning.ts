import type { InteractionIR } from '../interactions/types';
import type {
  CanonicalVisualPresentation,
  Document,
  Operation,
  PresentationIR,
  PresentationSnapshot,
  RemoteDraftRequest,
  RemoteDurableVersion,
  RemoteEdits,
  RemoteInteractionOperation,
  RemotePresentationOperation,
  RemoteRollbackRequest,
  SemanticModel,
  Version,
  VisualLayoutSpec,
  VisualOperation,
} from './types';
import { createInteractionIR, snapshot, validateDocument } from './documentContracts';
import { materialize } from './operations';
import { tr } from '../uiText';
import {
  presentationFromIR,
  presentationToIR,
  updatePresentationIRFromSnapshot,
  visualFromIR,
} from './presentationBridge';
import { isRemoteChecksum } from './remoteHead';

export { isRemoteChecksum, remoteHeadDocument } from './remoteHead';

function getNowISO(): string {
  return new Date().toISOString();
}

function checkBaseVersion(doc: Document, baseVersion?: number): void {
  if (baseVersion === undefined) {return;}
  if (!Number.isInteger(baseVersion)) {
    throw new TypeError('base_version must be an integer');
  }
  if (baseVersion < 1) {
    throw new Error('base_version must be >= 1');
  }
  const actual = getHeadVersion(doc).number;
  if (baseVersion !== actual) {
    throw new Error(`stale base version: expected ${baseVersion}, actual ${actual}`);
  }
}

export function initDocument(
  model: SemanticModel,
  options: {
    doc_id: string;
    message?: string;
    visuals?: VisualLayoutSpec[];
    presentationIR?: PresentationIR;
    interactionIR?: InteractionIR;
  },
): Document {
  const presentationIR = snapshot(options.presentationIR ?? presentationToIR(
    createPresentation(options.visuals ?? []), options.doc_id,
  ));
  const presentation = presentationFromIR(presentationIR);
  const interactionIR = snapshot(options.interactionIR ?? createInteractionIR(options.doc_id));
  const v1: Version = {
    created_at: getNowISO(),
    interaction_ir: interactionIR,
    message: options.message || 'initial',
    model: snapshot(model),
    number: 1,
    parent: null,
    presentation,
    presentation_ir: presentationIR,
    status: 'draft',
  };
  const doc: Document = {
    doc_id: options.doc_id,
    versions: [v1],
  };
  validateDocument(doc);
  return doc;
}

export function getHeadVersion(doc: Document): Version {
  return doc.versions[doc.versions.length - 1];
}

export function getPublishedVersion(doc: Document): Version | null {
  for (let i = doc.versions.length - 1; i >= 0; i--) {
    if (doc.versions[i].status === 'published') {
      return doc.versions[i];
    }
  }
  return null;
}

function getVersion(doc: Document, number: number): Version {
  const found = doc.versions.find((v) => v.number === number);
  if (!found) {
    throw new Error(`version ${number} not found in document "${doc.doc_id}"`);
  }
  return found;
}

export function applyOps(
  doc: Document,
  ops: Operation[],
  options: {
    message?: string;
    presentation?: PresentationSnapshot;
    presentation_ir?: PresentationIR;
    interaction_ir?: InteractionIR;
    modelMetadata?: Pick<SemanticModel, 'schema_version' | 'name' | 'description'>;
    datasetFingerprint?: string;
    base_version?: number;
    activePageId?: string | null;
  } = {},
): Document {
  checkBaseVersion(doc, options.base_version);
  const head = getHeadVersion(doc);
  const materialized = materialize(head.model, ops);
  const newModel = options.modelMetadata
    ? { ...materialized, ...options.modelMetadata }
    : materialized;
  const canonicalPresentation = snapshot(
    options.presentation_ir
      ?? (options.presentation
        ? updatePresentationIRFromSnapshot(head.presentation_ir, options.presentation, doc.doc_id, options.activePageId)
        : head.presentation_ir),
  );
  const removed = new Set(ops.filter((op) => op.target === 'metric' && op.kind === 'remove').map((op) => op.name));
  if (removed.size) {
    for (const metric of newModel.metrics) {removed.delete(metric.name);}
    const uses = new Map<string, Set<string>>();
    for (const page of canonicalPresentation.pages) {
      for (const visual of page.visuals) {
        for (const ref of Object.values(visualFromIR(visual).data_roles)) {
          if (!ref.startsWith('measure:')) {continue;}
          const name = ref.slice('measure:'.length);
          if (!removed.has(name)) {continue;}
          const titles = uses.get(name) ?? new Set<string>();
          titles.add(`${page.display_name || page.name} / ${visual.title || visual.visual_id}`);
          uses.set(name, titles);
        }
      }
    }
    if (uses.size) {
      throw new Error([...uses].map(([name, titles]) => tr(`${name} se usa en ${[...titles].join(', ')}`, `${name} is used by ${[...titles].join(', ')}`)).join('\n'));
    }
  }
  const projectedPresentation = presentationFromIR(canonicalPresentation, options.activePageId);
  const canonicalInteraction = snapshot(options.interaction_ir ?? head.interaction_ir);
  const newVersion: Version = {
    active_page_id: options.activePageId ?? undefined,
    created_at: getNowISO(),
    dataset_fingerprint: options.datasetFingerprint ?? head.dataset_fingerprint,
    interaction_ir: canonicalInteraction,
    message: options.message || '',
    model: snapshot(newModel),
    number: head.number + 1,
    parent: head.number,
    presentation: projectedPresentation,
    presentation_ir: canonicalPresentation,
    status: 'draft',
  };
  const nextDoc: Document = {
    doc_id: doc.doc_id,
    versions: [...doc.versions, newVersion],
  };
  validateDocument(nextDoc);
  return nextDoc;
}

export function rollback(
  doc: Document,
  to_number: number,
  options: { message?: string; base_version?: number } = {},
): Document {
  checkBaseVersion(doc, options.base_version);
  const target = getVersion(doc, to_number);
  const head = getHeadVersion(doc);
  const restoredVersion: Version = {
    created_at: getNowISO(),
    dataset_fingerprint: target.dataset_fingerprint,
    interaction_ir: snapshot(target.interaction_ir),
    message: options.message || `rollback to v${to_number}`,
    model: snapshot(target.model),
    number: head.number + 1,
    parent: to_number,
    presentation: presentationFromIR(target.presentation_ir),
    presentation_ir: snapshot(target.presentation_ir),
    status: 'draft',
  };
  const nextDoc: Document = {
    doc_id: doc.doc_id,
    versions: [...doc.versions, restoredVersion],
  };
  validateDocument(nextDoc);
  return nextDoc;
}

export function createPresentation(visuals: VisualLayoutSpec[]): PresentationSnapshot {
  return {
    canvas: {
      background_color: '#f4f7fa',
      height: 760,
      width: 1200,
    },
    visuals: snapshot(visuals),
  };
}


export function remoteBaseFromVersion(version: Pick<RemoteDurableVersion, 'version_number' | 'checksum'>): {
  version_number: number;
  checksum: string;
} {
  return { checksum: version.checksum, version_number: version.version_number };
}

export function presentationOpsFromVisualOps(
  nextPresentationIR: PresentationIR,
  ops: VisualOperation[],
  activePageId?: string | null,
): RemotePresentationOperation[] {
  const page = (activePageId ? nextPresentationIR.pages.find((p) => p.page_id === activePageId) : null)
    ?? nextPresentationIR.pages[0];
  if (!page) {
    throw new Error('No se pudo construir el payload canónico: el PresentationIR no tiene una página de canvas.');
  }
  const visualsById = new Map(page.visuals.map((visual) => [visual.visual_id, visual]));
  return ops.map((op) => {
    const payload = op.kind === 'remove' ? null : visualsById.get(op.visual_id) ?? null;
    if (op.kind !== 'remove' && payload === null) {
      throw new Error(
        `No se pudo construir el payload canónico del visual "${op.visual_id}" sobre la página "${page.page_id}".`,
      );
    }
    return {
      kind: op.kind,
      name: op.visual_id,
      page_id: page.page_id,
      payload: payload as CanonicalVisualPresentation | null,
      target: 'visual',
    };
  });
}

function lastUpdates<T extends { kind: string; name: string; target: string; page_id?: string | null }>(ops: readonly T[]): T[] {
  return ops.filter((op, index) => {
    const next = ops[index + 1];
    return !(op.kind === 'update' && next?.kind === 'update' && next.target === op.target && next.name === op.name && next.page_id === op.page_id);
  });
}

export function joinRemoteEdits(edits: readonly RemoteEdits[]): RemoteEdits {
  return {
    interaction_ops: lastUpdates(edits.flatMap((edit) => edit.interaction_ops)),
    message: Array.from([...new Set(edits.map((edit) => edit.message))].join(' · ')).slice(0, 500).join(''),
    presentation_ops: lastUpdates(edits.flatMap((edit) => edit.presentation_ops)),
    semantic_ops: lastUpdates(edits.flatMap((edit) => edit.semantic_ops)),
  };
}

export function buildRemoteDraftRequest(options: {
  version_number: number;
  checksum: string;
  semantic_ops: Operation[];
  presentation_ops: RemotePresentationOperation[];
  interaction_ops: RemoteInteractionOperation[];
  message: string;
}): RemoteDraftRequest {
  if (!Number.isInteger(options.version_number) || options.version_number < 1) {
    throw new Error('base_version del head remoto inválido');
  }
  if (!isRemoteChecksum(options.checksum)) {
    throw new Error('checksum del head remoto inválido');
  }
  return {
    base_checksum: options.checksum,
    base_version: options.version_number,
    interaction_ops: options.interaction_ops,
    message: options.message,
    presentation_ops: options.presentation_ops,
    semantic_ops: options.semantic_ops,
  };
}

export function buildRemoteRollbackRequest(options: {
  version_number: number;
  checksum: string;
  target_version: number;
  message: string;
}): RemoteRollbackRequest {
  if (!Number.isInteger(options.version_number) || options.version_number < 1) {
    throw new Error('base_version del head remoto inválido');
  }
  if (!Number.isInteger(options.target_version) || options.target_version < 1) {
    throw new Error('target_version inválido');
  }
  if (options.target_version >= options.version_number) {
    throw new Error('El target del rollback debe preceder al head remoto actual');
  }
  if (!isRemoteChecksum(options.checksum)) {
    throw new Error('checksum del head remoto inválido');
  }
  return {
    base_checksum: options.checksum,
    base_version: options.version_number,
    message: options.message,
    target_version: options.target_version,
  };
}

export function newRemoteIdempotencyKey(): string {
  const cryptoObject = typeof crypto === 'undefined' ? null : crypto;
  if (cryptoObject && typeof cryptoObject.randomUUID === 'function') {
    return cryptoObject.randomUUID();
  }
  return `au-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 12)}`;
}
