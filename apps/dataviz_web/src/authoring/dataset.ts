import type { Scalar } from '../runtime/types';
import type { DataType } from './types';

export const LOCAL_DATASET_SCHEMA_VERSION = '1.0.0';
export const DEFAULT_CSV_LIMITS = Object.freeze({
  maxBytes: 2 * 1024 * 1024,
  maxColumns: 100,
  maxRows: 5_000,
});

export interface CsvLimits {
  maxBytes: number;
  maxRows: number;
  maxColumns: number;
}

export interface LocalDatasetColumn {
  name: string;
  source_name: string;
  data_type: DataType;
  nullable: boolean;
}

export interface LocalDataset {
  schema_version: typeof LOCAL_DATASET_SCHEMA_VERSION;
  name: string;
  source_filename: string;
  imported_at: string;
  columns: LocalDatasetColumn[];
  rows: Record<string, Scalar>[];
}

export function datasetFingerprint(dataset: LocalDataset): string {
  const columns = dataset.columns.map((column) => `${column.name}:${column.data_type}`).join(',');
  return `csv1|${dataset.name}|${columns}|${dataset.rows.length}|${hashRows(dataset.rows)}`;
}

function hashRows(rows: Record<string, Scalar>[]): string {
  let hash = 0x81_1c_9d_c5;
  const text = JSON.stringify(rows);
  for (let index = 0; index < text.length; index += 1) {
    hash ^= text.charCodeAt(index);
    hash = Math.imul(hash, 0x01_00_01_93);
  }
  return (hash >>> 0).toString(16);
}
