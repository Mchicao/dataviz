import { afterAll, describe, expect, it } from 'vitest';
import { previewResultsFor } from '../src/authoring/preview';
import { initDocument, remoteHeadDocument } from '../src/authoring/versioning';
import type { RemoteAuthoringState } from '../src/authoring/types';
import { InteractionEngine } from '../src/interactions/engine';
import { INTERACTION_IR_SCHEMA_VERSION } from '../src/interactions/types';
import { measure, saveMeasurements } from '../scripts/performance/measure';
import { previewWorkload } from '../scripts/performance/workloads';

afterAll(() => saveMeasurements('compute'));

describe('bounded essential synchronous work (not browser latency)', () => {
  it.each([1_000, 10_000])('aggregates %i rows, 100-column schema, 12 visuals and compound metrics', (rows) => {
    const { dataset, model, visuals, expected } = previewWorkload(rows);
    const action = () => previewResultsFor(visuals, dataset, model, 'canvas');
    const result = action();
    for (const visual of visuals) {
      expect(result.visuals[visual.name]['measure:Compound']).toEqual(visual.kind === 'card' ? expected.card : expected.values);
      if (visual.kind !== 'card') { expect(result.visuals[visual.name]['field:Category']).toEqual(expected.categories); }
    }
    const p95 = measure('filtered-compound-preview', { rows, schemaColumns: 100, visuals: 12, groups: 40, filters: 2 }, action);
    expect(p95).toBeLessThan(100);
  });

  it('selects, filters, projects state and switches pages in a 48-visual report', () => {
    const engine = new InteractionEngine({ schema_version: INTERACTION_IR_SCHEMA_VERSION, pages: Array.from({ length: 8 }, (_, i) => ({ page_id: `page-${i}` })) });
    const action = () => {
      engine.applyFilter({ filter_id: 'region', target_field: 'Region', operator: 'equals', values: ['North'], scope: 'workbook' });
      engine.select('source', 'Category', ['Category 3']);
      for (let i = 0; i < 48; i++) { engine.generateAllowlistedQueries(`visual-${i}`); }
      engine.navigate({ action_id: 'next', kind: 'page_nav', target_page_id: 'page-1', trigger_source_id: 'tabs' });
      engine.navigate({ action_id: 'back', kind: 'back', trigger_source_id: 'tabs' });
      const snapshot = engine.getState();
      expect(snapshot.currentPageId).toBe('page-0');
      expect(snapshot.activeFilters.region.values).toEqual(['North']);
    };
    expect(measure('interaction-state-projection', { pages: 8, targetVisuals: 48, filters: 1, selections: 1 }, action)).toBeLessThan(100);
  });

  it('projects a canonical history head without expanding metadata into editable versions', () => {
    const { model, visuals } = previewWorkload(1_000);
    const initial = initDocument(model, { doc_id: 'synthetic-history', visuals }).versions[0];
    const metadata = Array.from({ length: 50 }, (_, i) => ({
      id: `version-${50 - i}`, version_number: 50 - i, checksum: 'a'.repeat(64), created_at: '2026-11-11T00:00:00.000Z',
      created_by: null, message: 'synthetic', parent_version_id: i === 49 ? null : `version-${49 - i}`,
    }));
    const state: RemoteAuthoringState = {
      project_id: 'synthetic-history', published_version: null, history: metadata,
      head: { ...metadata[0], semantic: initial.model, presentation: initial.presentation_ir, interaction: initial.interaction_ir },
    };
    const projection = remoteHeadDocument(state);
    expect(projection.versions).toHaveLength(1);
    expect(projection.versions[0].number).toBe(50);
    expect(projection.versions[0].presentation.visuals).toEqual(visuals);
    expect(measure('history-head-projection', { metadataVersions: 50, editableVersions: 1, visuals: 12, schemaColumns: 100 }, () => { remoteHeadDocument(state); })).toBeLessThan(100);
  });
});
