import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { renderToString } from 'react-dom/server';
import { describe, expect, it } from 'vitest';

import { renderPlan } from '../src/visuals/base/registry';
import type { QueryResults, RenderPlan, RuntimeResults } from '../src/runtime/types';

const PLAN_ROOT = resolve(process.cwd(), 'tests/fixtures/real_snapshot_bridge');
const SNAPSHOTS: [string, RegExp[]][] = [
  ['dimensional_flat', [/"dv-text-box".*Dimensional Hierarchy Example/, /"dv-card".*aria-label="Sales: 42"/]],
  ['hierarchy_legacy', [/"dv-text-box".*Hierarchy Navigator/, /"dv-card".*aria-label="Selected Employee: 42"/, /"dv-table".*Employees.*North.*South/]],
  ['hierarchy_v2', [/"dv-text-box".*Hierarchy Navigator v2/, /"dv-slicer".*Employee.*North.*South/, /"dv-card".*aria-label="Spend: 42"/]],
];

function readPlan(name: string): RenderPlan {
  const payload = JSON.parse(readFileSync(resolve(PLAN_ROOT, `${name}.json`), 'utf-8')) as {
    body: RenderPlan;
  };
  return payload.body;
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
  it.each(SNAPSHOTS)('draws every visual from %s with its own kind and data', (name, expected) => {
    const plan = readPlan(name);
    const drawn = renderPlan(plan, syntheticResults(plan)).map((element) => renderToString(element));

    expect(drawn).toEqual(expected.map((pattern) => expect.stringMatching(pattern)));
  });
});
