export const MAX_TABLES_PER_LOAD = 50;

const STATUSES = ['needs_login', 'connected', 'loaded', 'connector_unavailable'] as const;
const PRODUCTS: Record<string, string> = {
  postgres: 'PostgreSQL', redshift: 'Amazon Redshift', sqlserver: 'SQL Server', mysql: 'MySQL',
};

export interface SkippedColumn { name: string; reason: string }

export interface DatabaseTable {
  entity: string;
  status: typeof STATUSES[number];
  connector: string;
  server: string;
  host: string;
  port: number;
  database: string;
  username: string;
  custom_sql: string[];
  missing_columns: string[];
  loaded_at: string | null;
  loaded_rows: number | null;
}

export type MigratedSource = DatabaseTable | { entity: string; status: 'unsupported'; reason: string };

export interface MigrationWarning { code: string; message: string }

export interface MigratedReport { sources: MigratedSource[]; warnings: MigrationWarning[]; advice: MigrationWarning[]; tablesWithCode: number }

export interface ServerGroup {
  server: string;
  label: string;
  username: string;
  signedIn: boolean;
  available: boolean;
  tables: DatabaseTable[];
}

const record = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);
const texts = (value: unknown): value is string[] => Array.isArray(value) && value.every((item) => typeof item === 'string');
const count = (value: unknown): value is number => Number.isSafeInteger(value) && Number(value) >= 0;

function decodeSource(value: unknown): MigratedSource | null {
  if (!record(value) || typeof value.entity !== 'string' || !value.entity) { return null; }
  if (value.status === 'unsupported') {
    return typeof value.reason === 'string' ? { entity: value.entity, status: 'unsupported', reason: value.reason } : null;
  }
  const status = STATUSES.find((item) => item === value.status);
  if (!status || typeof value.connector !== 'string' || typeof value.server !== 'string' || !value.server
    || typeof value.host !== 'string' || !count(value.port) || typeof value.database !== 'string' || typeof value.username !== 'string'
    || !texts(value.custom_sql) || !texts(value.missing_columns)
    || (value.loaded_at !== null && typeof value.loaded_at !== 'string')
    || (value.loaded_rows !== null && !count(value.loaded_rows))) { return null; }
  return { entity: value.entity, status, connector: value.connector, server: value.server, host: value.host, port: value.port,
    database: value.database, username: value.username, custom_sql: value.custom_sql, missing_columns: value.missing_columns,
    loaded_at: value.loaded_at, loaded_rows: value.loaded_rows };
}

const warning = (value: unknown): value is MigrationWarning =>
  record(value) && typeof value.code === 'string' && typeof value.message === 'string';

const uniqueWarnings = (items: MigrationWarning[]) =>
  [...new Map(items.map((item) => [`${item.code}-${item.message}`, item])).values()];

export function decodeMigratedReport(value: unknown): MigratedReport | null {
  if (!record(value) || !Array.isArray(value.items) || !Array.isArray(value.warnings) || !value.warnings.every(warning)) { return null; }
  const { advice = [] } = value;
  if (!Array.isArray(advice) || !advice.every(warning)) { return null; }
  const items = value.items.map(decodeSource);
  const tablesWithCode = value.items.filter((item: unknown) => record(item) && count(item.queries) && item.queries > 0).length;
  const sources = items.filter((item): item is MigratedSource => item !== null);
  return sources.length === items.length && new Set(sources.map((item) => item.entity)).size === items.length
    ? { sources, tablesWithCode, advice: uniqueWarnings(advice), warnings: uniqueWarnings(value.warnings) } : null;
}

export function decodeSkippedColumns(value: unknown): SkippedColumn[] | null {
  return Array.isArray(value) && value.every((item: unknown): item is SkippedColumn => record(item)
    && typeof item.name === 'string' && typeof item.reason === 'string') ? value : null;
}

export function decodeSkippedByTable(value: unknown): Record<string, SkippedColumn[]> {
  if (!record(value)) { return {}; }
  return Object.fromEntries(Object.entries(value).map(([entity, columns]) => [entity, decodeSkippedColumns(columns) ?? []]));
}

export function groupByServer(sources: MigratedSource[]): ServerGroup[] {
  const groups = new Map<string, ServerGroup>();
  for (const source of sources) {
    if (source.status === 'unsupported') { continue; }
    let group = groups.get(source.server);
    if (!group) {
      group = {
        server: source.server,
        label: `${PRODUCTS[source.connector] ?? source.connector} · ${source.host}:${source.port} · ${source.database}`,
        username: source.username,
        signedIn: source.status === 'connected' || source.status === 'loaded',
        available: source.status !== 'connector_unavailable',
        tables: [],
      };
      groups.set(source.server, group);
    }
    group.tables.push(source);
  }
  return [...groups.values()];
}
