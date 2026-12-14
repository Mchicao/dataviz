import { describe, expect, it } from 'vitest';

import { pathToTree, sanitizeAnalysisState } from './analysisState';

describe('analysis state', () => {
  it('converts a legacy path into a connected tree where each node carries its parent member', () => {
    expect(pathToTree([{ alias: 'region', value: 'West' }, { alias: 'segment', value: 'SMB' }, { alias: 'churn' }])).toEqual([
      { alias: 'region', key: 'n0' },
      { alias: 'segment', key: 'n1', parent: 'n0', value: 'West' },
      { alias: 'churn', key: 'n2', parent: 'n1', value: 'SMB' },
    ]);
    expect(pathToTree([{ alias: 'region' }, { alias: 'segment' }])).toEqual([{ alias: 'region', key: 'n0' }]);
  });

  it('rejects orphaned, oversized and credential-shaped trees', () => {
    expect(sanitizeAnalysisState({ tree: [{ alias: 'region', key: 'a', parent: 'missing' }] })).toBeUndefined();
    expect(sanitizeAnalysisState({ tree: Array.from({ length: 129 }, (_, i) => ({ alias: 'region', key: `k${i}` })) })).toBeUndefined();
    expect(sanitizeAnalysisState({ tree: [{ alias: 'api_key', key: 'a' }] })).toBeUndefined();
    expect(sanitizeAnalysisState({ tree: [{ alias: 'region', key: '__proto__' }] })).toBeUndefined();
  });

  it('keeps a bounded question context and drops invalid fields', () => {
    const context = { filters: [{ entity: '', name: 'region', values: ['West'] }], group_by: [{ entity: '', grain: 'month', name: 'order_date' }],
      measure: { entity: '', name: 'Revenue' }, top: { count: 5, direction: 'desc' } };
    expect(sanitizeAnalysisState({ context, mode: 'sideways', question: 'x'.repeat(501), target: 'churn' }))
      .toEqual({ context, target: 'churn' });
    expect(sanitizeAnalysisState({ context: { ...context, top: { count: 0, direction: 'desc' } } })).toBeUndefined();
  });
});
