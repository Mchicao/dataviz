import type { Scalar } from '../runtime/types';
import { DEFAULT_CSV_LIMITS, LOCAL_DATASET_SCHEMA_VERSION } from './dataset';
import type { CsvLimits, LocalDataset } from './dataset';
import { extractLocalDraftEnvelope, tryBackupCorrupt } from './draftReader';
import type { DataType } from './types';

const ALLOWED_DATA_TYPES = new Set<DataType>([
  'string', 'integer', 'decimal', 'boolean', 'date', 'datetime', 'time',
  'binary', 'variant', 'unknown',
]);

export type ReadLocalDatasetResult =
  | { readonly status: 'empty' }
  | { readonly status: 'ok'; readonly dataset: LocalDataset }
  | {
    readonly status: 'error';
    readonly kind: 'storage' | 'corrupt';
    readonly message: string;
    readonly backupSaved: boolean;
    readonly backupError?: string;
  };

export function validateLocalDataset(
  value: unknown,
  limits: CsvLimits = DEFAULT_CSV_LIMITS,
): asserts value is LocalDataset {
  if (!isRecord(value)) {throw new Error('El dataset local debe ser un objeto.');}
  if (value.schema_version !== LOCAL_DATASET_SCHEMA_VERSION) {
    throw new Error('Versión de dataset local no soportada.');
  }
  if (!isSafeText(value.name, 64) || !isSafeText(value.source_filename, 180)) {
    throw new Error('El dataset local no tiene una identidad válida.');
  }
  if (typeof value.imported_at !== 'string' || !Number.isFinite(Date.parse(value.imported_at))) {
    throw new TypeError('El dataset local no tiene una fecha de importación válida.');
  }
  if (!Array.isArray(value.columns) || value.columns.length === 0
    || value.columns.length > limits.maxColumns) {
    throw new Error('El dataset local tiene una cantidad de columnas inválida.');
  }
  if (!Array.isArray(value.rows) || value.rows.length > limits.maxRows) {
    throw new Error('El dataset local tiene una cantidad de filas inválida.');
  }

  const names = new Set<string>();
  for (const column of value.columns) {
    if (!isRecord(column)
      || !isSafeText(column.name, 80)
      || !isSafeText(column.source_name, 180)
      || typeof column.data_type !== 'string'
      || !ALLOWED_DATA_TYPES.has(column.data_type as DataType)
      || typeof column.nullable !== 'boolean') {
      throw new Error('El dataset local contiene una columna inválida.');
    }
    const folded = column.name.toLocaleLowerCase('en');
    if (names.has(folded)) {throw new Error('El dataset local contiene columnas duplicadas.');}
    names.add(folded);
  }

  const expected = new Set(value.columns.map((column) => column.name as string));
  for (const row of value.rows) {
    if (!isRecord(row)) {throw new Error('El dataset local contiene una fila inválida.');}
    const keys = Object.keys(row);
    if (keys.length !== expected.size || keys.some((key) => !expected.has(key))) {
      throw new Error('El dataset local contiene una fila con columnas inesperadas.');
    }
    for (const cell of Object.values(row)) {
      if (!isScalar(cell)) {throw new Error('El dataset local contiene un valor no escalar.');}
    }
  }
}

export function readLocalDatasetResult(
  storage: Storage,
  key: string,
  limits: CsvLimits = DEFAULT_CSV_LIMITS,
): ReadLocalDatasetResult {
  if (key.endsWith('.dataset')) {
    const parentKey = key.slice(0, -'.dataset'.length);
    if (parentKey) {
      let parentRaw: string | null = null;
      try {
        parentRaw = storage.getItem(parentKey);
      } catch (error: unknown) {
        return {
          backupSaved: false,
          kind: 'storage',
          message: error instanceof Error ? error.message : String(error),
          status: 'error',
        };
      }
      if (parentRaw) {
        try {
          const envelope = extractLocalDraftEnvelope(JSON.parse(parentRaw));
          if (envelope && envelope.dataset_bundled === true) {
            if (envelope.dataset === null || envelope.dataset === undefined) {
              return { status: 'empty' };
            }
            validateLocalDataset(envelope.dataset, limits);
            return { dataset: envelope.dataset, status: 'ok' };
          }
        } catch (error: unknown) {
          try {
            const envelope = extractLocalDraftEnvelope(JSON.parse(parentRaw));
            if (envelope && envelope.dataset_bundled === true) {
              const backup = tryBackupCorrupt(storage, key, JSON.stringify(envelope.dataset));
              return {
                ...backup,
                kind: 'corrupt',
                message: error instanceof Error ? error.message : String(error),
                status: 'error',
              };
            }
          } catch {}
        }
      }
    }
  }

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
  if (!raw) {return { status: 'empty' };}
  try {
    const parsed: unknown = JSON.parse(raw);
    validateLocalDataset(parsed, limits);
    return { dataset: parsed, status: 'ok' };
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

export function loadLocalDataset(
  storage: Storage,
  key: string,
  limits: CsvLimits = DEFAULT_CSV_LIMITS,
): LocalDataset | null {
  const result = readLocalDatasetResult(storage, key, limits);
  return result.status === 'ok' ? result.dataset : null;
}

export function saveLocalDataset(
  storage: Storage,
  key: string,
  dataset: LocalDataset,
  limits: CsvLimits = DEFAULT_CSV_LIMITS,
): void {
  validateLocalDataset(dataset, limits);
  storage.setItem(key, JSON.stringify(dataset));
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function isSafeText(value: unknown, maxLength: number): value is string {
  return typeof value === 'string'
    && value.length > 0
    && value.length <= maxLength
    && !/[\u0000-\u001F\u007F]/.test(value);
}

function isScalar(value: unknown): value is Scalar {
  return value === null
    || typeof value === 'string'
    || typeof value === 'boolean'
    || (typeof value === 'number' && Number.isFinite(value));
}
