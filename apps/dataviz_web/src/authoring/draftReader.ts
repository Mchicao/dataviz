import type { Document } from './types';
import { presentationFromIR } from './presentationReader';
import { createInteractionIR, snapshot, validateDocument } from './documentValidation';

type Writer = typeof import('./presentationBridge').presentationToIR;

export const AUTHORING_STORAGE_KEY = 'dataviz.authoring.project.v1';
export const LOCAL_DRAFT_ENVELOPE_FORMAT = 'dataviz.local.draft.v2';

export interface LocalDraftEnvelopeMeta {
  readonly format: typeof LOCAL_DRAFT_ENVELOPE_FORMAT;
  readonly revision: number;
  readonly updated_at: string;
  readonly writer_id: string;
  readonly dataset?: unknown;
  readonly dataset_bundled?: boolean;
}

export type StoredLocalDraftEnvelope = Document & {
  readonly __local_envelope: LocalDraftEnvelopeMeta;
};

export interface LocalDraftEnvelope {
  readonly format: typeof LOCAL_DRAFT_ENVELOPE_FORMAT;
  readonly revision: number;
  readonly updated_at: string;
  readonly writer_id: string;
  readonly document: Document;
  readonly dataset?: unknown;
  readonly dataset_bundled?: boolean;
}

export type LocalDraftToken =
  | { readonly kind: 'empty' }
  | { readonly kind: 'legacy'; readonly raw: string }
  | {
    readonly kind: 'envelope';
    readonly revision: number;
    readonly writerId: string;
    readonly updatedAt: string;
  };

export type ReadDraftResult =
  | { readonly status: 'empty'; readonly token: { readonly kind: 'empty' } }
  | {
    readonly status: 'legacy';
    readonly token: LocalDraftToken;
    readonly datasetBundled: boolean;
    readonly rawDataset: unknown;
  }
  | {
    readonly status: 'ok';
    readonly document: Document;
    readonly token: LocalDraftToken;
    readonly datasetBundled: boolean;
    readonly rawDataset: unknown;
  }
  | {
    readonly status: 'error';
    readonly kind: 'storage' | 'corrupt';
    readonly message: string;
    readonly backupSaved: boolean;
    readonly backupError?: string;
  };

export type InspectDraftTokenResult =
  | { readonly status: 'ok'; readonly token: LocalDraftToken }
  | {
    readonly status: 'error';
    readonly kind: 'storage' | 'corrupt';
    readonly message: string;
    readonly backupSaved: boolean;
    readonly backupError?: string;
  };

function isLocalDraftEnvelopeMeta(value: unknown): value is LocalDraftEnvelopeMeta {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {return false;}
  const record = value as Record<string, unknown>;
  return (
    record.format === LOCAL_DRAFT_ENVELOPE_FORMAT
    && typeof record.revision === 'number'
    && Number.isInteger(record.revision)
    && record.revision >= 1
    && typeof record.updated_at === 'string'
    && record.updated_at.length > 0
    && typeof record.writer_id === 'string'
    && record.writer_id.length > 0
  );
}

export function extractLocalDraftEnvelope(value: unknown): LocalDraftEnvelope | null {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {return null;}
  const record = value as Record<string, unknown>;
  if (isLocalDraftEnvelopeMeta(record.__local_envelope)) {
    const { __local_envelope: meta, ...rest } = record;
    return {
      dataset: meta.dataset,
      dataset_bundled: meta.dataset_bundled,
      document: rest as unknown as Document,
      format: meta.format,
      revision: meta.revision,
      updated_at: meta.updated_at,
      writer_id: meta.writer_id,
    };
  }
  if (
    isLocalDraftEnvelopeMeta(record)
    && typeof record.document === 'object'
    && record.document !== null
    && !Array.isArray(record.document)
  ) {
    return record as unknown as LocalDraftEnvelope;
  }
  return null;
}

export function isLocalDraftEnvelope(value: unknown): value is LocalDraftEnvelope {
  return extractLocalDraftEnvelope(value) !== null;
}

export function tryBackupCorrupt(
  storage: Storage,
  key: string,
  raw: string,
): { readonly backupSaved: boolean; readonly backupError?: string } {
  try {
    storage.setItem(`${key}.corrupt`, raw);
    return { backupSaved: true };
  } catch (error: unknown) {
    return {
      backupError: error instanceof Error ? error.message : String(error),
      backupSaved: false,
    };
  }
}

export function restoreDocument(document: Document, writer: Writer): Document;
export function restoreDocument(document: Document, writer?: Writer): Document | 'legacy';
export function restoreDocument(document: Document, writer?: Writer): Document | 'legacy' {
  const versions: Document['versions'] = [];
  for (const version of document.versions) {
    if (!version.presentation || !Array.isArray(version.presentation.visuals)) {
      throw new Error(`version ${version.number} has no authoring presentation snapshot`);
    }
    const presentationIR = version.presentation_ir
      ?? writer?.(version.presentation, document.doc_id);
    if (presentationIR === undefined) {return 'legacy';}
    const interactionIR = version.interaction_ir ?? createInteractionIR(document.doc_id);
    versions.push({
      ...version,
      interaction_ir: snapshot(interactionIR),
      presentation: presentationFromIR(presentationIR, version.active_page_id),
      presentation_ir: snapshot(presentationIR),
    });
  }
  const upgraded = { ...document, versions };
  validateDocument(upgraded);
  return upgraded;
}

export function inspectDraftToken(storage: Storage, key: string): InspectDraftTokenResult {
  let raw: string | null;
  try {
    raw = storage.getItem(key);
  } catch (error: unknown) {
    return {
      backupSaved: false,
      kind: 'storage',
      message: error instanceof Error ? error.message : String(error),
      status: 'error',
    };
  }
  if (!raw) {
    return { status: 'ok', token: { kind: 'empty' } };
  }
  try {
    const parsed: unknown = JSON.parse(raw);
    const envelope = extractLocalDraftEnvelope(parsed);
    if (envelope) {
      return {
        status: 'ok',
        token: {
          kind: 'envelope',
          revision: envelope.revision,
          updatedAt: envelope.updated_at,
          writerId: envelope.writer_id,
        },
      };
    }
    if (typeof parsed === 'object' && parsed !== null && !Array.isArray(parsed) && Array.isArray((parsed as { versions?: unknown }).versions)) {
      return { status: 'ok', token: { kind: 'legacy', raw } };
    }
    const backup = tryBackupCorrupt(storage, key, raw);
    return {
      ...backup,
      kind: 'corrupt',
      message: 'Invalid local draft structure.',
      status: 'error',
    };
  } catch (error: unknown) {
    const backup = tryBackupCorrupt(storage, key, raw);
    return {
      ...backup,
      kind: 'corrupt',
      message: error instanceof Error ? error.message : String(error),
      status: 'error',
    };
  }
}

export function readDraftResult(storage: Storage, key: string, writer?: Writer): ReadDraftResult {
  let raw: string | null;
  try {
    raw = storage.getItem(key);
  } catch (error: unknown) {
    return {
      backupSaved: false,
      kind: 'storage',
      message: error instanceof Error ? error.message : String(error),
      status: 'error',
    };
  }
  if (!raw) {
    return { status: 'empty', token: { kind: 'empty' } };
  }
  try {
    const parsed: unknown = JSON.parse(raw);
    const envelope = extractLocalDraftEnvelope(parsed);
    if (envelope) {
      const token: LocalDraftToken = {
        kind: 'envelope',
        revision: envelope.revision,
        updatedAt: envelope.updated_at,
        writerId: envelope.writer_id,
      };
      const restored = restoreDocument(envelope.document, writer);
      if (restored === 'legacy') {
        return {
          datasetBundled: envelope.dataset_bundled === true,
          rawDataset: envelope.dataset ?? null,
          status: 'legacy',
          token,
        };
      }
      return {
        datasetBundled: envelope.dataset_bundled === true,
        document: restored,
        rawDataset: envelope.dataset ?? null,
        status: 'ok',
        token,
      };
    }
    const restored = restoreDocument(parsed as Document, writer);
    const token: LocalDraftToken = { kind: 'legacy', raw };
    if (restored === 'legacy') {
      return { datasetBundled: false, rawDataset: undefined, status: 'legacy', token };
    }
    return { datasetBundled: false, document: restored, rawDataset: undefined, status: 'ok', token };
  } catch (error: unknown) {
    const backup = tryBackupCorrupt(storage, key, raw);
    return {
      ...backup,
      kind: 'corrupt',
      message: error instanceof Error ? error.message : String(error),
      status: 'error',
    };
  }
}

export function readDraft(storage: Storage, key: string, writer: Writer): Document | null;
export function readDraft(storage: Storage, key: string, writer?: Writer): Document | null | 'legacy';
export function readDraft(storage: Storage, key: string, writer?: Writer): Document | null | 'legacy' {
  const result = readDraftResult(storage, key, writer);
  if (result.status === 'ok') {return result.document;}
  if (result.status === 'legacy') {return 'legacy';}
  return null;
}
