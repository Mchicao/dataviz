import { fetchRuntime } from '../../runtime/client';
import type { RuntimePayload } from '../../runtime/client';

export interface Localized { en: string; es: string }
export type MigrationSource = 'power-bi' | 'tableau';
export type EvidenceStatus = 'not_run' | 'partial' | 'passed' | 'failed' | 'requires_manual_review' | 'blocked';
export type EvidenceDimension = 'structural' | 'numerical' | 'runtime' | 'visual' | 'operational';

export interface MigrationEvidence {
  dimension: EvidenceDimension;
  status: EvidenceStatus;
  detail: Localized;
  reference?: { source: string; sha256: string; timestamp: string };
}

export interface MigrationPage {
  id: string;
  title: Localized;
  width?: number;
  height?: number;
  variants: { filter: string; runtime: RuntimePayload; sourceValues: { label: Localized; value: number }[] }[];
}

export interface MigrationExample {
  id: MigrationSource;
  title: Localized;
  filter: { label: Localized; options: { value: string; label: Localized }[] };
  pages: MigrationPage[];
  mappings: { kind: 'metric' | 'field' | 'filter'; source: string; destination: string; note: Localized }[];
  evidence: MigrationEvidence[];
}

export interface MigrationShowcaseArtifact {
  schema_version: 'migration-showcase/1';
  kind: 'synthetic_fixture' | 'migration_artifact';
  id: string;
  description: Localized;
  examples: MigrationExample[];
}

function record(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) { throw new Error('Expected an object'); }
  return value as Record<string, unknown>;
}

function text(value: unknown): string {
  if (typeof value !== 'string' || !value.trim() || value.length > 2000) { throw new Error('Expected nonempty text'); }
  return value;
}

function localized(value: unknown): Localized {
  const item = record(value);
  return { en: text(item.en), es: text(item.es) };
}

function list(value: unknown): unknown[] {
  if (!Array.isArray(value) || value.length > 200) { throw new Error('Expected a bounded array'); }
  return value;
}

function member<T extends string>(value: unknown, options: readonly T[]): T {
  const match = options.find((option) => option === value);
  if (!match) { throw new Error('Unsupported contract value'); }
  return match;
}

function unique(values: string[]): void {
  if (new Set(values).size !== values.length) { throw new Error('Duplicate identity'); }
}

function evidence(value: unknown): MigrationEvidence {
  const item = record(value);
  const status = member(item.status, ['not_run', 'partial', 'passed', 'failed', 'requires_manual_review', 'blocked']);
  let reference: MigrationEvidence['reference'];
  if (item.reference !== undefined) {
    const ref = record(item.reference);
    const sha256 = text(ref.sha256);
    const timestamp = text(ref.timestamp);
    if (!/^[a-f0-9]{64}$/i.test(sha256) || !/^\d{4}-\d{2}-\d{2}T/.test(timestamp) || !Number.isFinite(Date.parse(timestamp))) {
      throw new Error('Invalid evidence hash or timestamp');
    }
    reference = { source: text(ref.source), sha256, timestamp };
  }
  if (status === 'passed' && !reference) { throw new Error('Passed evidence requires source, SHA-256 and timestamp'); }
  return {
    dimension: member(item.dimension, ['structural', 'numerical', 'runtime', 'visual', 'operational']),
    status, detail: localized(item.detail), reference,
  };
}

async function page(value: unknown): Promise<MigrationPage> {
  const item = record(value);
  const size = (value: unknown, fallback: number) => {
    if (value === undefined) { return fallback; }
    if (typeof value !== 'number' || !Number.isFinite(value) || value <= 0 || value > 10000) {
      throw new Error('Invalid page dimensions');
    }
    return value;
  };
  const variants = await Promise.all(list(item.variants).map(async (raw) => {
    const variant = record(raw);
    const runtime = await fetchRuntime({
      endpoint: '/migration/in-memory-validation',
      fetchImpl: async () => ({ ok: true, status: 200, statusText: 'OK', json: async () => variant.runtime }),
    });
    const names = runtime.plan.visuals.map((visual) => visual.name);
    if (!names.length) { throw new Error('A page needs a renderable plan'); }
    unique([...names]);
    for (const visual of runtime.plan.visuals) {
      const results = runtime.results.visuals[visual.name];
      if (visual.kind !== 'text_box' && (!results || Object.values(visual.data_roles ?? {}).some((ref) => !(ref in results)))) {
        throw new Error('Missing per-visual query results');
      }
    }
    return {
      filter: text(variant.filter), runtime,
      sourceValues: list(variant.sourceValues).map((rawValue) => {
        const entry = record(rawValue);
        if (typeof entry.value !== 'number' || !Number.isFinite(entry.value)) { throw new Error('Invalid source value'); }
        return { label: localized(entry.label), value: entry.value };
      }),
    };
  }));
  unique(variants.map((variant) => variant.filter));
  return { id: text(item.id), title: localized(item.title), width: size(item.width, 1200), height: size(item.height, 760), variants };
}

export async function parseMigrationShowcase(value: unknown): Promise<MigrationShowcaseArtifact> {
  const root = record(value);
  if (root.schema_version !== 'migration-showcase/1') { throw new Error('Unsupported showcase schema'); }
  const examples = await Promise.all(list(root.examples).map(async (raw): Promise<MigrationExample> => {
    const item = record(raw);
    const filter = record(item.filter);
    const options = list(filter.options).map((rawOption) => {
      const option = record(rawOption);
      return { value: text(option.value), label: localized(option.label) };
    });
    unique(options.map((option) => option.value));
    const pages = await Promise.all(list(item.pages).map(page));
    unique(pages.map((entry) => entry.id));
    if (!options.length || !pages.length || pages.some((entry) => entry.variants.length !== options.length
      || options.some((option) => !entry.variants.some((variant) => variant.filter === option.value)))) {
      throw new Error('Every page needs a snapshot for every filter option');
    }
    const checks = list(item.evidence).map(evidence);
    unique(checks.map((check) => check.dimension));
    if (checks.length !== 5) { throw new Error('All five evidence dimensions must be explicit'); }
    return {
      id: member(item.id, ['power-bi', 'tableau']), title: localized(item.title),
      filter: { label: localized(filter.label), options }, pages, evidence: checks,
      mappings: list(item.mappings).map((rawMapping) => {
        const mapping = record(rawMapping);
        return { kind: member(mapping.kind, ['metric', 'field', 'filter']), source: text(mapping.source),
          destination: text(mapping.destination), note: localized(mapping.note) };
      }),
    };
  }));
  unique(examples.map((example) => example.id));
  if (examples.length !== 2) { throw new Error('Power BI and Tableau examples are required'); }
  return { schema_version: 'migration-showcase/1', kind: member(root.kind, ['synthetic_fixture', 'migration_artifact']),
    id: text(root.id), description: localized(root.description), examples };
}
