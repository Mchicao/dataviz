import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { renderToString } from 'react-dom/server';
import { describe, expect, it } from 'vitest';

import { renderPlan } from '../src/visuals/base/registry';
import type { QueryResults, RenderPlan, RuntimeResults } from '../src/runtime/types';

const PLAN_ROOT = resolve(process.cwd(), 'tests/fixtures/real_snapshot_bridge');
const SNAPSHOTS = ['dimensional_flat', 'hierarchy_legacy', 'hierarchy_v2'] as const;

function readPlan(name: string): { body: RenderPlan; metadata: Record<string, unknown> } {
  const payload = JSON.parse(readFileSync(resolve(PLAN_ROOT, `${name}.json`), 'utf-8')) as {
    body: RenderPlan;
  };
  return { body: payload.body, metadata: payload.body.metadata ?? {} };
}

function syntheticResults(plan: RenderPlan): RuntimeResults {
  const visuals: Record<string, QueryResults> = {};
  for (const visual of plan.visuals) {
    const results: QueryResults = {};
    for (const ref of Object.values(visual.data_roles ?? {})) {
      results[ref] = ref.startsWith('measure:') ? 42 : ['North', 'South'];
    }
    visuals[visual.name] = results;
  }
  return { schema_version: '2.0.0', visuals };
}

describe('real Tableau snapshot -> neutral DataVIZ runtime', () => {
  it.each(SNAPSHOTS)('renders every visual from %s without unsupported fallbacks', (name) => {
    const { body, metadata } = readPlan(name);
    const elements = renderPlan(body, syntheticResults(body));
    const html = elements.map((element) => renderToString(element)).join('\n');

    expect(body.visuals.length).toBeGreaterThan(0);
    expect(new Set(body.visuals.map((visual) => visual.name)).size).toBe(body.visuals.length);
    expect(body.interactions?.every((item) =>
      body.visuals.some((visual) => visual.name === item.source) &&
      body.visuals.some((visual) => visual.name === item.target),
    )).toBe(true);
    expect(html).not.toContain('dv-unsupported');
    expect(html).not.toContain('Tipo de visual no soportado');

    const sourceCounts = metadata.source_counts as Record<string, number>;
    expect(sourceCounts.calculations).toBeGreaterThan(0);
    expect(sourceCounts.worksheets).toBeGreaterThan(0);
  });
});
