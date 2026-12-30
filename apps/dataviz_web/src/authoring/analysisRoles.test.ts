import { describe, expect, it } from 'vitest';

import { normalizeAnalysisRoles, rolesForKindChange } from './analysisRoles';

const dimensions = ['field:region', 'field:segment', 'field:channel'];

describe('analysis role normalization', () => {
  it('replaces a measure target with an unused categorical field for key influencers', () => {
    expect(normalizeAnalysisRoles('key_influencers', { category: 'field:region', value: 'measure:Sales' }, dimensions))
      .toEqual({ category: 'field:region', value: 'field:segment' });
  });

  it('never keeps the target among the explainers or repeats an explainer', () => {
    expect(normalizeAnalysisRoles('decomposition_tree', {
      category: 'field:region', category_2: 'field:region', series: 'field:segment', value: 'measure:Sales',
    })).toEqual({ category: 'field:region', category_2: 'field:segment', value: 'measure:Sales' });
    expect(normalizeAnalysisRoles('key_influencers', { category: 'field:region', value: 'field:region' }, dimensions))
      .toEqual({ category: 'field:segment', value: 'field:region' });
  });

  it('does not invent a duplicate when only one dimension exists', () => {
    expect(normalizeAnalysisRoles('key_influencers', { category: 'field:region', value: 'measure:Sales' }, ['field:region']))
      .toEqual({ value: 'field:region' });
  });

  it('clears Q&A bindings and drops extra explainers when leaving an analysis kind', () => {
    expect(normalizeAnalysisRoles('qna', { category: 'field:region' })).toEqual({});
    expect(rolesForKindChange('decomposition_tree', 'bar', {
      category: 'field:region', category_2: 'field:segment', value: 'measure:Sales',
    })).toEqual({ category: 'field:region', value: 'measure:Sales' });
    expect(rolesForKindChange('bar', 'line', { category: 'field:region', series: 'field:segment' }))
      .toEqual({ category: 'field:region', series: 'field:segment' });
  });

  it('replaces a categorical outcome with a numeric value when leaving key influencers', () => {
    const numeric = ['measure:Sales', 'field:quantity'];
    expect(rolesForKindChange('key_influencers', 'bar', {
      category: 'field:region', category_2: 'field:channel', value: 'field:segment',
    }, dimensions, numeric)).toEqual({ category: 'field:region', value: 'measure:Sales' });
    expect(rolesForKindChange('key_influencers', 'bar', { category: 'field:region', value: 'field:segment' }, dimensions))
      .toEqual({ category: 'field:region' });
    expect(rolesForKindChange('key_influencers', 'line', { category: 'field:region', value: 'field:quantity' }, dimensions, numeric))
      .toEqual({ category: 'field:region', value: 'field:quantity' });
  });

  it('round-trips decomposition tree to key influencers and back to bars with a numeric value', () => {
    const numeric = ['measure:Sales'];
    const tree = { category: 'field:region', category_2: 'field:segment', value: 'measure:Sales' };
    const influencers = rolesForKindChange('decomposition_tree', 'key_influencers', tree, dimensions, numeric);
    expect(influencers.value?.startsWith('field:')).toBe(true);
    const bar = rolesForKindChange('key_influencers', 'bar', influencers, dimensions, numeric);
    expect(bar.value).toBe('measure:Sales');
    expect(Object.keys(bar).filter((role) => /_\d+$/.test(role))).toEqual([]);
  });

  it('keeps the category and the value of an imported horizontal bar in every other chart', () => {
    const bar = { color: 'measure:Sign', label: 'measure:Sales', x_axis: 'measure:Sales', y_axis: 'field:region' };
    const upright = { category: 'field:region', color: 'measure:Sign', label: 'measure:Sales', value: 'measure:Sales' };
    for (const kind of ['pie', 'column', 'line', 'table']) {
      expect(rolesForKindChange('bar', kind, bar, dimensions)).toEqual(upright);
    }
    expect(rolesForKindChange('bar', 'stacked_bar', bar, dimensions)).toEqual(bar);
    expect(rolesForKindChange('bar', 'pie', { x_axis: 'field:quantity', y_axis: 'field:region' }, dimensions, ['field:quantity']))
      .toEqual({ category: 'field:region', value: 'field:quantity' });
    expect(rolesForKindChange('bar', 'pie', { category: 'field:Sales', y_axis: 'field:region' }, dimensions, ['measure:Sales']))
      .toEqual({ category: 'field:region', value: 'field:Sales' });
    expect(rolesForKindChange('bar', 'pie', { x_axis: 'field:region', y_axis: 'measure:Sales' }, dimensions))
      .toEqual({ x_axis: 'field:region', y_axis: 'measure:Sales' });
  });
});
