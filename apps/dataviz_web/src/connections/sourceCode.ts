export interface SourceOrigin { function: string; location: string[] }

export interface SourceQuery { name: string; text: string }

export interface SourceCode { entity: string; origins: SourceOrigin[]; queries: SourceQuery[]; incomplete: boolean }

const PRODUCTS: Record<string, string> = {
  Access: 'Access', AmazonRedshift: 'Amazon Redshift', AnalysisServices: 'Analysis Services', AzureStorage: 'Azure Storage',
  CommonDataService: 'Dataverse', Databricks: 'Databricks', Exchange: 'Exchange', GoogleAnalytics: 'Google Analytics',
  GoogleBigQuery: 'Google BigQuery', IBM: 'IBM Db2', Lakehouse: 'Microsoft Fabric', MySQL: 'MySQL', OData: 'OData', Odbc: 'ODBC',
  OleDb: 'OLE DB', Oracle: 'Oracle', PostgreSQL: 'PostgreSQL', Salesforce: 'Salesforce', SapHana: 'SAP HANA',
  SharePoint: 'SharePoint', Snowflake: 'Snowflake', Sql: 'SQL Server', Teradata: 'Teradata',
};

const record = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);

const origin = (value: unknown): value is SourceOrigin => record(value) && typeof value.function === 'string'
  && Array.isArray(value.location) && value.location.every((part: unknown) => typeof part === 'string');

const query = (value: unknown): value is SourceQuery =>
  record(value) && typeof value.name === 'string' && typeof value.text === 'string';

const code = (value: unknown): value is SourceCode => record(value) && typeof value.entity === 'string' && !!value.entity
  && typeof value.incomplete === 'boolean' && Array.isArray(value.origins) && value.origins.every(origin)
  && Array.isArray(value.queries) && value.queries.every(query);

export function decodeSourceQueries(value: unknown): SourceCode[] | null {
  return record(value) && Array.isArray(value.items) && value.items.every(code) ? value.items : null;
}

export function originName(name: string, translated: Record<string, string>): string {
  const [product] = name.split('.');
  return translated[product] ?? PRODUCTS[product] ?? name;
}

export function queryDocument(queries: SourceQuery[]): string {
  const unique = [...new Map(queries.map((item) => [JSON.stringify([item.name, item.text]), item])).values()];
  return `section Section1;\n${unique.map(({ name, text }) =>
    `\nshared #"${name.replaceAll('"', '""')}" = ${text}\n;\n`).join('')}`;
}
