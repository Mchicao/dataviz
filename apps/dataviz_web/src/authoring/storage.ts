import { DEFAULT_CSV_LIMITS } from './dataset';
import type { CsvLimits, LocalDataset } from './dataset';
import { readLocalDatasetResult, validateLocalDataset } from './datasetStorage';
import { validateDocument } from './documentValidation';
import {
  LOCAL_DRAFT_ENVELOPE_FORMAT,
  extractLocalDraftEnvelope,
  readDraft,
  readDraftResult,
} from './draftReader';
import type { LocalDraftEnvelope, LocalDraftToken, StoredLocalDraftEnvelope } from './draftReader';
import { presentationToIR } from './presentationBridge';
import type { Document } from './types';
import { tr } from '../uiText';

export {
  AUTHORING_STORAGE_KEY,
  LOCAL_DRAFT_ENVELOPE_FORMAT,
  inspectDraftToken,
  readDraftResult,
} from './draftReader';
export type {
  InspectDraftTokenResult,
  LocalDraftEnvelope,
  LocalDraftToken,
  ReadDraftResult,
} from './draftReader';

export type LoadLocalProjectResult =
  | { readonly status: 'empty'; readonly token: { readonly kind: 'empty' } }
  | {
    readonly status: 'ok';
    readonly document: Document;
    readonly dataset: LocalDataset | null;
    readonly datasetError?: string;
    readonly token: LocalDraftToken;
  }
  | {
    readonly status: 'error';
    readonly kind: 'storage' | 'corrupt';
    readonly message: string;
    readonly backupSaved: boolean;
    readonly backupError?: string;
  };

export type SaveLocalProjectResult =
  | {
    readonly ok: true;
    readonly token: Extract<LocalDraftToken, { readonly kind: 'envelope' }>;
  }
  | {
    readonly ok: false;
    readonly kind: 'conflict' | 'storage' | 'validation';
    readonly message: string;
  };

export interface SaveLocalProjectOptions {
  readonly expectedToken?: LocalDraftToken;
  readonly force?: boolean;
  readonly limits?: CsvLimits;
  readonly writerId?: string;
}

let writerCounter = 0;

export function createLocalWriterId(): string {
  writerCounter += 1;
  return `tab_${Date.now().toString(36)}_${writerCounter.toString(36)}_${Math.random().toString(36).slice(2, 8)}`;
}

export function formatLocalLoadError(result: {
  readonly kind: 'storage' | 'corrupt';
  readonly message: string;
  readonly backupSaved: boolean;
  readonly backupError?: string;
}): string {
  if (result.kind === 'storage') {
    return tr(
      `No se pudo leer el borrador guardado localmente (${result.message}). Se abrió un borrador nuevo sin sobrescribir el almacenamiento.`,
      `The locally saved draft could not be read (${result.message}). A fresh draft was opened without overwriting storage.`,
    );
  }
  if (result.backupSaved) {
    return tr(
      `El borrador guardado estaba dañado (${result.message}). Se creó una copia de respaldo (.corrupt) y se pausó el autoguardado para evitar sobrescribirlo.`,
      `The saved draft was corrupt (${result.message}). A backup copy (.corrupt) was created and autosave was paused to avoid overwriting it.`,
    );
  }
  const backupNote = result.backupError ? ` (${result.backupError})` : '';
  return tr(
    `El borrador guardado estaba dañado (${result.message}) y tampoco se pudo guardar la copia .corrupt${backupNote}. Se conservó el contenido original y se pausó el autoguardado.`,
    `The saved draft was corrupt (${result.message}) and the .corrupt backup could not be saved${backupNote}. The original stored value was preserved and autosave was paused.`,
  );
}

export function loadDraft(storage: Storage, key: string): Document | null {
  return readDraft(storage, key, presentationToIR);
}

export function loadLocalProject(
  storage: Storage,
  key: string,
  limits: CsvLimits = DEFAULT_CSV_LIMITS,
): LoadLocalProjectResult {
  const draftResult = readDraftResult(storage, key, presentationToIR);
  if (draftResult.status === 'empty') {
    return { status: 'empty', token: draftResult.token };
  }
  if (draftResult.status === 'error') {
    return draftResult;
  }
  if (draftResult.status !== 'ok') {
    return {
      backupSaved: false,
      kind: 'corrupt',
      message: 'Legacy draft could not be upgraded.',
      status: 'error',
    };
  }
  if (draftResult.datasetBundled) {
    if (draftResult.rawDataset === null || draftResult.rawDataset === undefined) {
      return {
        dataset: null,
        document: draftResult.document,
        status: 'ok',
        token: draftResult.token,
      };
    }
    try {
      validateLocalDataset(draftResult.rawDataset, limits);
      return {
        dataset: draftResult.rawDataset,
        document: draftResult.document,
        status: 'ok',
        token: draftResult.token,
      };
    } catch (error: unknown) {
      return {
        dataset: null,
        datasetError: error instanceof Error ? error.message : String(error),
        document: draftResult.document,
        status: 'ok',
        token: draftResult.token,
      };
    }
  }
  const datasetResult = readLocalDatasetResult(storage, `${key}.dataset`, limits);
  if (datasetResult.status === 'ok') {
    return {
      dataset: datasetResult.dataset,
      document: draftResult.document,
      status: 'ok',
      token: draftResult.token,
    };
  }
  if (datasetResult.status === 'empty') {
    return {
      dataset: null,
      document: draftResult.document,
      status: 'ok',
      token: draftResult.token,
    };
  }
  return {
    dataset: null,
    datasetError: datasetResult.message,
    document: draftResult.document,
    status: 'ok',
    token: draftResult.token,
  };
}

function parseEnvelope(raw: string | null): LocalDraftEnvelope | null {
  if (!raw) {return null;}
  try {
    return extractLocalDraftEnvelope(JSON.parse(raw));
  } catch {
    return null;
  }
}

function matchesExpectedToken(raw: string | null, expected: LocalDraftToken): boolean {
  if (expected.kind === 'empty') {return raw === null;}
  if (expected.kind === 'legacy') {return raw === expected.raw;}
  const current = parseEnvelope(raw);
  return Boolean(
    current
    && current.revision === expected.revision
    && current.writer_id === expected.writerId
    && current.updated_at === expected.updatedAt,
  );
}

export function saveLocalProject(
  storage: Storage,
  key: string,
  payload: { readonly document: Document; readonly dataset?: LocalDataset | null },
  options: SaveLocalProjectOptions = {},
): SaveLocalProjectResult {
  try {
    validateDocument(payload.document);
    if (payload.dataset !== null && payload.dataset !== undefined) {
      validateLocalDataset(payload.dataset, options.limits ?? DEFAULT_CSV_LIMITS);
    }
  } catch (error: unknown) {
    return {
      kind: 'validation',
      message: error instanceof Error ? error.message : String(error),
      ok: false,
    };
  }

  let currentRaw: string | null;
  try {
    currentRaw = storage.getItem(key);
  } catch (error: unknown) {
    return {
      kind: 'storage',
      message: error instanceof Error ? error.message : String(error),
      ok: false,
    };
  }

  if (!options.force && options.expectedToken && !matchesExpectedToken(currentRaw, options.expectedToken)) {
    return {
      kind: 'conflict',
      message: tr(
        'El borrador cambió en otra pestaña. Recarga la versión guardada o confirma si deseas sobrescribirla.',
        'The draft changed in another tab. Reload the saved version or confirm if you want to overwrite it.',
      ),
      ok: false,
    };
  }

  const currentEnvelope = parseEnvelope(currentRaw);
  const nextRevision = (currentEnvelope?.revision ?? 0) + 1;
  const writerId = options.writerId ?? createLocalWriterId();
  const updatedAt = new Date().toISOString();
  const envelope: StoredLocalDraftEnvelope = {
    ...payload.document,
    __local_envelope: {
      dataset: payload.dataset ?? null,
      dataset_bundled: true,
      format: LOCAL_DRAFT_ENVELOPE_FORMAT,
      revision: nextRevision,
      updated_at: updatedAt,
      writer_id: writerId,
    },
  };

  try {
    storage.setItem(key, JSON.stringify(envelope));
  } catch (error: unknown) {
    return {
      kind: 'storage',
      message: error instanceof Error ? error.message : String(error),
      ok: false,
    };
  }

  try {
    storage.removeItem(`${key}.dataset`);
  } catch {}

  return {
    ok: true,
    token: {
      kind: 'envelope',
      revision: nextRevision,
      updatedAt,
      writerId,
    },
  };
}

export function saveDraft(storage: Storage, key: string, document: Document): void {
  validateDocument(document);
  let currentRevision = 0;
  try {
    const existing = parseEnvelope(storage.getItem(key));
    if (existing) {currentRevision = existing.revision;}
  } catch {}
  const envelope: StoredLocalDraftEnvelope = {
    ...document,
    __local_envelope: {
      dataset_bundled: false,
      format: LOCAL_DRAFT_ENVELOPE_FORMAT,
      revision: currentRevision + 1,
      updated_at: new Date().toISOString(),
      writer_id: createLocalWriterId(),
    },
  };
  storage.setItem(key, JSON.stringify(envelope));
}
