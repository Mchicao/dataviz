import { describe, expect, it } from 'vitest';
import { parseMigrationShowcase } from '../src/demos/migration/artifact';
import { syntheticMigrationFixture } from '../src/demos/migration/fixture';

const fixture = () => structuredClone(syntheticMigrationFixture);

describe('migration showcase public artifact boundary', () => {
  it('accepts the versioned synthetic fixture without promoting it to a verified migration', async () => {
    const result = await parseMigrationShowcase(fixture());
    expect(result.kind).toBe('synthetic_fixture');
    expect(result.examples.map((entry) => entry.id)).toEqual(['power-bi', 'tableau']);
    expect(result.examples.flatMap((entry) => entry.evidence).every((check) => check.status === 'not_run' && !check.reference)).toBe(true);
  });

  it.each([null, {}, [], { schema_version: 'migration-showcase/2' }])('rejects malformed or unsupported envelopes: %j', async (input) => {
    await expect(parseMigrationShowcase(input)).rejects.toThrow();
  });

  it('validates canonical payloads using the existing runtime decoder', async () => {
    const input = fixture();
    input.examples[0].pages[0].variants[0].runtime.plan.schema_version = 'unsupported';
    await expect(parseMigrationShowcase(input)).rejects.toThrow();
  });

  it('rejects missing query results rather than fabricating empty charts', async () => {
    const input = fixture();
    input.examples[0].pages[0].variants[0].runtime.results.visuals = {};
    await expect(parseMigrationShowcase(input)).rejects.toThrow('Missing per-visual query results');
  });

  it('rejects duplicate identities', async () => {
    const input = fixture();
    input.examples[1].id = 'power-bi';
    await expect(parseMigrationShowcase(input)).rejects.toThrow('Duplicate identity');
  });

  it('requires every advertised filter to have a complete page snapshot', async () => {
    const input = fixture();
    input.examples[0].pages[1].variants.pop();
    await expect(parseMigrationShowcase(input)).rejects.toThrow('Every page needs a snapshot');
  });

  it('requires explicit independent evidence dimensions', async () => {
    const input = fixture();
    input.examples[0].evidence.pop();
    await expect(parseMigrationShowcase(input)).rejects.toThrow('All five evidence dimensions');
  });

  it('rejects unsupported passed assertions without traceable evidence', async () => {
    const input = fixture();
    input.examples[0].evidence[0].status = 'passed';
    await expect(parseMigrationShowcase(input)).rejects.toThrow('Passed evidence requires');
  });

  it('accepts reported evidence without upgrading the other dimensions', async () => {
    const input = fixture();
    input.kind = 'migration_artifact';
    input.examples[0].evidence[0] = {
      dimension: 'structural', status: 'passed', detail: { en: 'Reported structural audit', es: 'Auditoría estructural aportada' },
      reference: { source: 'public-synthetic-audit.json', sha256: 'a'.repeat(64), timestamp: '2026-11-11T12:00:00Z' },
    };
    const result = await parseMigrationShowcase(input);
    expect(result.examples[0].evidence[0].status).toBe('passed');
    expect(result.examples[0].evidence.slice(1).map((check) => check.status)).toEqual(['not_run', 'not_run', 'not_run', 'not_run']);
  });

  it.each(['not-a-hash', ''])('rejects malformed evidence references: %s', async (hash) => {
    const input = fixture();
    input.examples[0].evidence[0].reference = { source: 'audit.json', sha256: hash, timestamp: '2026-11-11T12:00:00Z' };
    await expect(parseMigrationShowcase(input)).rejects.toThrow();
  });

  it('rejects nonfinite source values at the artifact boundary', async () => {
    const input = fixture();
    input.examples[0].pages[0].variants[0].sourceValues[0].value = Number.NaN;
    await expect(parseMigrationShowcase(input)).rejects.toThrow('Invalid source value');
  });

  it.each([0, -1, Number.NaN, 10001])('rejects invalid native page dimensions: %s', async (width) => {
    const input = fixture();
    input.examples[0].pages[0].width = width;
    await expect(parseMigrationShowcase(input)).rejects.toThrow('Invalid page dimensions');
  });
});
