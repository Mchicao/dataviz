import { describe, expect, it } from 'vitest';
import sharedBookmarkState from '../../../rust/service-catalog/tests/fixtures/bookmark_state.json';
import { InteractionEngine } from '../src/interactions/engine';
import { INTERACTION_IR_SCHEMA_VERSION } from '../src/interactions/types';
import { bookmarkFromRemote, bookmarkStateToRemotePayload } from '../src/report/bookmarks';
import { restoreInteractions } from '../src/report/restoreBookmark';

describe('bookmark state contract shared with Rust and Blood', () => {
  const ir = {
    pages: [{
      cross_filters: [
        { behavior: 'filter' as const, rule_id: 'r1', source_visual_id: 'marks', target_visual_ids: ['sales_card'] },
      ],
      drills: [{
        allow_drill_down: true,
        allow_drill_up: true,
        current_level_index: 0,
        drill_id: 'Overview:derived-drill:product_chart',
        drill_through_page_id: 'Details',
        hierarchy_levels: ['Category', 'Sub-Category'],
        target_visual_id: 'product_chart',
      }],
      page_id: 'Overview',
    }],
    schema_version: INTERACTION_IR_SCHEMA_VERSION,
  };

  it('restores selected defaults and keeps workbook and other page filters', () => {
    const saved = { filter_id: 's', is_interactive_slicer: true, operator: 'equals' as const, scope: 'page' as const, target_field: 'Region', values: ['East'] };
    const engine = new InteractionEngine({ ...ir, pages: [{ filters: [saved], page_id: 'a' }, { page_id: 'b' }] });
    engine.applyFilter({ ...saved, values: ['West'] });
    engine.applyFilter({ ...saved, filter_id: 'other' });
    engine.applyFilter({ ...saved, filter_id: 'global', scope: 'workbook' });
    engine.goTo('b');
    engine.applyFilter({ ...saved, filter_id: 'second' });
    engine.goTo('a');
    expect(engine.clearFilters([]).activeFilters.s.values).toEqual(['West']);
    expect(engine.clearFilters(['s']).activeFilters).toMatchObject({ other: {}, s: { values: ['East'] } });
    engine.applyFilter({ ...saved, filter_id: 'bookmark:v:0', is_interactive_slicer: false, scope: 'visual', target_visual_ids: ['v'] });
    expect(engine.clearFilters(['s']).activeFilters['bookmark:v:0']).toBeDefined();
    expect(engine.clearFilters(['v']).activeFilters['bookmark:v:0']).toBeUndefined();
    expect(Object.keys(engine.clearFilters(true).activeFilters).sort()).toEqual(['global', 's']);
    expect(engine.goTo('b').activeFilters.second.values).toEqual(['East']);
  });

  it('produces the exact shared fixture from InteractionEngine and drops cleared selections', () => {
    const engine = new InteractionEngine(ir, 'Overview');
    engine.applyFilter({
      filter_id: 'region_slicer',
      is_interactive_slicer: true,
      name: 'Region',
      operator: 'equals',
      scope: 'page',
      target_entity: 'Stores',
      target_field: 'Region',
      target_visual_ids: ['sales_card', 'marks'],
      values: ['East'],
    });
    engine.select('marks', 'Region', 'East', 'Stores', [
      { target_entity: 'Stores', target_field: 'Category', value: 'Furniture' },
    ]);
    engine.select('cleared_chart', 'Region', 'West', 'Stores');
    engine.select('cleared_chart', 'Region', 'West', 'Stores');
    engine.drill('product_chart', 1);

    const state = engine.getState();
    expect(state.activeSelections).not.toHaveProperty('cleared_chart');

    const payload = bookmarkStateToRemotePayload({
      activeDrills: state.activeDrills,
      activeFilters: state.activeFilters,
      activeSelections: state.activeSelections,
      analysis: {
        tree_1: {
          context: {
            filters: [{ entity: 'Orders', name: 'Region', values: ['West'] }],
            group_by: [{ entity: 'Orders', grain: null, name: 'State' }],
            measure: { entity: 'Orders', name: 'Sales' },
            top: { count: 10, direction: 'desc' },
          },
          mode: 'high',
          question: 'Top sales by state',
          target: 'Sales',
          tree: [
            { alias: 'Region', key: 'n0' },
            { alias: 'State', key: 'n1', parent: 'n0', value: 'West' },
          ],
        },
      },
      createdAt: '2026-12-27T00:00:00Z',
      id: 'bm_draft',
      mapViews: {
        sales_map: { centerLat: 39.5, centerLon: -98.5, clustering: false, mode: 'polygons', zoom: 2.5 },
      },
      name: 'Shared Contract',
      navigatorMarkSelections: { org_table: { fieldRef: 'field:EmployeeId', value: '10' } },
      navigatorSelections: { org_nav: '10' },
      parameterStates: { regions: ['East', 'West'], top_n: 10 },
      slicerValues: { region_slicer: 'East' },
      targetPageId: state.currentPageId,
    });

    expect(payload).toEqual(sharedBookmarkState);

    const cleared = engine.clearFilters();
    expect(cleared.activeSelections).toEqual({});
  });

  it('restores the shared fixture and applies the exact qualified cross-filter predicates', () => {
    const restored = bookmarkFromRemote({
      created_at: '2026-12-27T00:00:00Z',
      description: null,
      id: 'bm_00000000000000000000000000000001',
      is_owner: true,
      name: 'Shared Contract',
      owner_principal_id: 'alice',
      project_id: 'proj-1',
      shared_with: [],
      state: sharedBookmarkState as unknown as Record<string, unknown>,
      updated_at: '2026-12-27T00:00:00Z',
      values_withheld: false,
      version_id: 'ver-1',
      visibility: 'private',
    });

    const engine = new InteractionEngine(ir, 'Overview');
    restoreInteractions(engine, {
      activeDrills: restored.activeDrills,
      activeFilters: restored.activeFilters,
      activeSelections: restored.activeSelections,
      targetPageId: restored.targetPageId,
    });

    const crossFilters = engine
      .generateAllowlistedQueries('sales_card', 'Overview')
      .filter((predicate) => predicate.source === 'cross_filter');
    expect(crossFilters).toEqual([
      { entity: 'Stores', field: 'Category', operator: 'in', source: 'cross_filter', values: ['Furniture'] },
      { entity: 'Stores', field: 'Region', operator: 'in', source: 'cross_filter', values: ['East'] },
    ]);
  });

  it('omits empty legacy activeSelections during bookmark serialization and restore', () => {
    const payload = bookmarkStateToRemotePayload({
      activeFilters: {},
      activeSelections: {
        empty_sel: {
          is_cleared_on_deselect: true,
          mode: 'single',
          selected_values: [],
          selection_id: 'sel_empty',
          source_visual_id: 'empty_sel',
          target_entity: 'Stores',
          target_field: 'Region',
        },
      },
      createdAt: '2026-12-27T00:00:00Z',
      id: 'bm_empty',
      name: 'Empty',
      parameterStates: {},
      targetPageId: 'Overview',
    });
    expect(payload.active_selections).toEqual({});

    const engine = new InteractionEngine(ir, 'Overview');
    const restored = restoreInteractions(engine, {
      activeSelections: {
        empty_sel: {
          is_cleared_on_deselect: true,
          mode: 'single',
          selected_values: [],
          selection_id: 'sel_empty',
          source_visual_id: 'empty_sel',
          target_entity: 'Stores',
          target_field: 'Region',
        },
      },
      targetPageId: 'Overview',
    });
    expect(restored.activeSelections).toEqual({});
  });

  it('maps and restores a row-security withheld remote bookmark with no filters or errors', () => {
    const restored = bookmarkFromRemote({
      created_at: '2026-12-27T00:00:00Z',
      description: null,
      id: 'bm_00000000000000000000000000000002',
      is_owner: false,
      name: 'RLS Shared View',
      owner_principal_id: 'alice',
      project_id: 'proj-1',
      shared_with: [],
      state: {
        schema_version: '1.1.0',
        target_page_id: 'Overview',
      },
      updated_at: '2026-12-27T00:00:00Z',
      values_withheld: true,
      version_id: 'ver-1',
      visibility: 'shared',
    });

    expect(restored.valuesWithheld).toBe(true);
    expect(restored.targetPageId).toBe('Overview');
    expect(restored.activeFilters).toEqual({});
    expect(restored.activeSelections).toEqual({});
    expect(restored.parameterStates).toEqual({});
    expect(restored.slicerValues).toEqual({});
    expect(restored.navigatorSelections).toEqual({});
    expect(restored.navigatorMarkSelections).toEqual({});

    const engine = new InteractionEngine(ir, 'Overview');
    const state = restoreInteractions(engine, {
      activeDrills: restored.activeDrills,
      activeFilters: restored.activeFilters,
      activeSelections: restored.activeSelections,
      targetPageId: restored.targetPageId,
    });
    expect(state.activeFilters).toEqual({});
    expect(state.activeSelections).toEqual({});
    expect(engine.generateAllowlistedQueries('sales_card', 'Overview')).toEqual([]);
  });
});
