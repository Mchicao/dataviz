import type { Scalar } from '../runtime/types';
import {
  addEntity,
  addMetric,
  removeEntity,
  removeFilter,
  removeMetric,
  removeParameter,
  removeRelationship,
  removeRLSIntent,
} from './operations';
import type { DataType, Metric, Operation, SemanticModel } from './types';

import { DEFAULT_CSV_LIMITS, LOCAL_DATASET_SCHEMA_VERSION } from './dataset';
import type { CsvLimits, LocalDataset, LocalDatasetColumn } from './dataset';
import { tr } from '../uiText';

export * from './dataset';

const CASE_FOLD_LOCALE = 'en';
const CONTROL_CHARS = /[\u0000-\u001F\u007F]/;

export function parseLocalCsv(
  text: string,
  filename: string,
  limits: CsvLimits = DEFAULT_CSV_LIMITS,
): LocalDataset {
  assertLimits(limits);
  if (utf8ByteLength(text) > limits.maxBytes) {
    throw new Error(tr(`El CSV supera el límite de ${formatBytes(limits.maxBytes)}.`, `The CSV exceeds the ${formatBytes(limits.maxBytes)} limit.`));
  }

  const records = parseRecords(text);
  if (records.length === 0) {throw new Error(tr('El CSV está vacío.', 'The CSV is empty.'));}
  const rawHeaders = records[0].cells.map((header, index) => (
    index === 0 ? header.replace(/^\uFEFF/, '').trim() : header.trim()
  ));
  if (rawHeaders.length > limits.maxColumns) {
    throw new Error(tr(`El CSV supera el límite de ${limits.maxColumns} columnas.`, `The CSV exceeds the limit of ${limits.maxColumns} columns.`));
  }
  if (rawHeaders.some((header) => header.length === 0)) {
    throw new Error(tr('El CSV contiene encabezados vacíos.', 'The CSV has empty headers.'));
  }
  if (rawHeaders.some((header) => CONTROL_CHARS.test(header))) {
    throw new Error(tr('El CSV contiene caracteres de control en los encabezados.', 'The CSV has control characters in its headers.'));
  }
  const foldedHeaders = rawHeaders.map((header) => header.toLocaleLowerCase(CASE_FOLD_LOCALE));
  if (new Set(foldedHeaders).size !== foldedHeaders.length) {
    throw new Error(tr('El CSV contiene encabezados duplicados.', 'The CSV has duplicate headers.'));
  }

  const dataRecords = records
    .slice(1)
    .filter((entry) => !isBlankRecord(entry));
  if (dataRecords.length > limits.maxRows) {
    throw new Error(tr(`El CSV supera el límite de ${limits.maxRows} filas.`, `The CSV exceeds the limit of ${limits.maxRows} rows.`));
  }
  for (const { cells, line } of dataRecords) {
    if (cells.length !== rawHeaders.length) {
      throw new Error(
        tr(`La fila ${line} tiene ${cells.length} columnas; se esperaban ${rawHeaders.length}.`, `Row ${line} has ${cells.length} columns; ${rawHeaders.length} were expected.`),
      );
    }
  }

  const names = uniqueIdentifiers(rawHeaders);
  const rawColumns = rawHeaders.map((_, columnIndex) => (
    dataRecords.map(({ cells }) => normalizeCell(cells[columnIndex]))
  ));
  const columns: LocalDatasetColumn[] = rawHeaders.map((sourceName, index) => ({
    data_type: inferColumnType(rawColumns[index]),
    name: names[index],
    nullable: rawColumns[index].some((value) => value === null),
    source_name: sourceName.slice(0, 180),
  }));
  const rows = dataRecords.map(({ cells }) => Object.fromEntries(columns.map((column, index) => [
    column.name,
    coerceCell(normalizeCell(cells[index]), column.data_type),
  ])) as Record<string, Scalar>);

  return {
    columns,
    imported_at: new Date().toISOString(),
    name: datasetNameFrom(filename),
    rows,
    schema_version: LOCAL_DATASET_SCHEMA_VERSION,
    source_filename: safeFilename(filename),
  };
}

export function semanticModelForDataset(dataset: LocalDataset): SemanticModel {
  const entity = dataset.name;
  const metrics = dataset.columns
    .filter((column) => column.data_type === 'integer' || column.data_type === 'decimal')
    .map((column) => sumMetric(entity, column));
  return {
    description: `Modelo local importado desde ${dataset.source_filename}.`,
    entities: [{
      name: entity,
      description: `Datos locales de ${dataset.source_filename}; no se enviaron a un servidor.`,
      fields: dataset.columns.map((column) => ({
        name: column.name,
        source_column: column.source_name,
        data_type: column.data_type,
        nullable: column.nullable,
      })),
    }],
    filters: [],
    metrics,
    name: dataset.name,
    parameters: [],
    relationships: [],
    rls_intents: [],
    schema_version: '2.0.0',
  };
}

export function semanticReplacementOps(
  current: SemanticModel,
  replacement: SemanticModel,
): Operation[] {
  return [
    ...current.relationships.map((item) => removeRelationship(item.name)),
    ...current.rls_intents.map((item) => removeRLSIntent(item.name)),
    ...current.filters.map((item) => removeFilter(item.name)),
    ...current.parameters.map((item) => removeParameter(item.name)),
    ...current.metrics.map((item) => removeMetric(item.name)),
    ...current.entities.map((item) => removeEntity(item.name)),
    ...replacement.entities.map(addEntity),
    ...replacement.metrics.map(addMetric),
  ];
}

interface ParsedRecord {
  line: number;
  cells: string[];
  quoted: boolean;
}

function parseRecords(text: string): ParsedRecord[] {
  const rows: ParsedRecord[] = [];
  let row: string[] = [];
  let field = '';
  let quoted = false;
  let afterQuote = false;
  let rowQuoted = false;
  let currentLine = 1;
  let rowStartLine = 1;

  const pushField = () => {
    row.push(field);
    field = '';
    afterQuote = false;
  };
  const pushRow = () => {
    pushField();
    rows.push({
      cells: row,
      line: rowStartLine,
      quoted: rowQuoted,
    });
    row = [];
    rowQuoted = false;
  };

  for (let index = 0; index < text.length; index += 1) {
    const char = text[index];
    if (quoted) {
      if (char === '"') {
        if (text[index + 1] === '"') {
          field += '"';
          index += 1;
        } else {
          quoted = false;
          afterQuote = true;
        }
      } else if (char === '\r' || char === '\n') {
        if (char === '\r' && text[index + 1] === '\n') {
          field += '\r\n';
          index += 1;
        } else {
          field += char;
        }
        currentLine += 1;
      } else {
        field += char;
      }
      continue;
    }
    if (afterQuote && char !== ',' && char !== '\r' && char !== '\n') {
      if (/\s/.test(char)) {continue;}
      throw new Error(tr(`CSV inválido: carácter inesperado después de una comilla en posición ${index + 1}.`, `Invalid CSV: unexpected character after a quote at position ${index + 1}.`));
    }
    if (char === '"') {
      if (field.length > 0) {
        throw new Error(tr(`CSV inválido: comilla inesperada en posición ${index + 1}.`, `Invalid CSV: unexpected quote at position ${index + 1}.`));
      }
      quoted = true;
      rowQuoted = true;
    } else if (char === ',') {
      pushField();
    } else if (char === '\n' || char === '\r') {
      if (char === '\r' && text[index + 1] === '\n') {index += 1;}
      pushRow();
      currentLine += 1;
      rowStartLine = currentLine;
    } else {
      field += char;
    }
  }
  if (quoted) {throw new Error(tr('CSV inválido: falta cerrar una comilla.', 'Invalid CSV: a quote is not closed.'));}
  if (field.length > 0 || row.length > 0 || afterQuote) {pushRow();}
  return rows;
}

function normalizeCell(value: string): string | null {
  const trimmed = value.trim();
  return trimmed === '' ? null : trimmed;
}

function inferColumnType(values: (string | null)[]): DataType {
  const present = values.filter((value): value is string => value !== null);
  if (present.length === 0) {return 'string';}
  if (present.every(isInteger)) {return 'integer';}
  if (present.every(isNumeric)) {return 'decimal';}
  if (present.every(isBoolean)) {return 'boolean';}
  if (present.every(isIsoDate)) {return 'date';}
  return 'string';
}

function coerceCell(value: string | null, type: DataType): Scalar {
  if (value === null) {return null;}
  if (type === 'integer' || type === 'decimal') {
    const parsed = Number(value);
    if (!Number.isFinite(parsed)) {return null;}
    return Object.is(parsed, -0) ? 0 : parsed;
  }
  if (type === 'boolean') {return value.toLocaleLowerCase('en') === 'true';}
  return value;
}

function isInteger(value: string): boolean {
  return /^[-+]?\d+$/.test(value) && Number.isSafeInteger(Number(value));
}

function isNumeric(value: string): boolean {
  return /^[-+]?(?:\d+(?:\.\d+)?|\.\d+)(?:[eE][-+]?\d+)?$/.test(value)
    && Number.isFinite(Number(value))
    && (!/^[-+]?\d+$/.test(value) || Number.isSafeInteger(Number(value)));
}

function isBoolean(value: string): boolean {
  return /^(?:true|false)$/i.test(value);
}

function isIsoDate(value: string): boolean {
  if (!/^\d{4}-\d{2}-\d{2}$/.test(value)) {return false;}
  const [year, month, day] = value.split('-').map(Number);
  const date = new Date(Date.UTC(year, month - 1, day));
  return date.getUTCFullYear() === year
    && date.getUTCMonth() === month - 1
    && date.getUTCDate() === day;
}

function uniqueIdentifiers(headers: string[]): string[] {
  const used = new Set<string>();
  return headers.map((header) => {
    const base = sanitizeIdentifier(header);
    let candidate = base;
    let suffix = 2;
    while (used.has(candidate.toLocaleLowerCase(CASE_FOLD_LOCALE))) {
      candidate = `${base}_${suffix}`;
      suffix += 1;
    }
    used.add(candidate.toLocaleLowerCase(CASE_FOLD_LOCALE));
    return candidate;
  });
}

function sanitizeIdentifier(value: string): string {
  const normalized = value
    .normalize('NFKD')
    .replaceAll(/[\u0300-\u036F]/g, '')
    .replaceAll(/[^A-Za-z0-9_]+/g, '_')
    .replaceAll(/^_+|_+$/g, '')
    .slice(0, 64) || 'column';
  return /^\d/.test(normalized) ? `field_${normalized}` : normalized;
}

function datasetNameFrom(filename: string): string {
  return sanitizeIdentifier(filename.replace(/\.[^.]+$/, '') || 'dataset').slice(0, 64);
}

function safeFilename(filename: string): string {
  const leaf = filename.replaceAll('\\', '/').split('/').pop() ?? 'datos.csv';
  return leaf.replaceAll(/[\u0000-\u001F\u007F]/g, '').slice(0, 180) || 'datos.csv';
}

function sumMetric(entity: string, column: LocalDatasetColumn): Metric {
  return {
    data_type: column.data_type,
    description: `Suma de ${column.source_name}.`,
    expression: {
      children: [{ kind: 'field_ref', entity, name: column.name }],
      kind: 'agg',
      name: 'sum',
    },
    format_string: column.data_type === 'integer' ? '#,##0' : '#,##0.00',
    name: uniqueMetricName(column.name),
  };
}

function uniqueMetricName(fieldName: string): string {
  return `Sum_${fieldName}`.slice(0, 80);
}

function isBlankRecord(record: ParsedRecord): boolean {
  return !record.quoted && record.cells.every((cell) => cell.trim() === '');
}

function assertLimits(limits: CsvLimits): void {
  if (![limits.maxBytes, limits.maxRows, limits.maxColumns].every(Number.isSafeInteger)
    || limits.maxBytes <= 0 || limits.maxRows <= 0 || limits.maxColumns <= 0) {
    throw new Error('Los límites CSV deben ser enteros positivos.');
  }
}

function utf8ByteLength(value: string): number {
  return new TextEncoder().encode(value).byteLength;
}

function formatBytes(bytes: number): string {
  return bytes >= 1024 * 1024
    ? `${Math.floor(bytes / (1024 * 1024))} MiB`
    : `${Math.floor(bytes / 1024)} KiB`;
}
