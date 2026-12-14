import { describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';

import { App } from '../app';
import type { RuntimePayload } from '../app';
import { reportActionsFromPlan } from './ReportActionButton';

const query = { from_datasource: 'orders', select: [] };

function plan(): RuntimePayload['plan'] {
  return {
    interactions: [
      { kind: 'page_navigation', name: 'nav', source: 'nav_btn', target: 'detail' },
      { kind: 'page_navigation', name: 'data-nav', source: 'region_chart', target: 'detail' },
      { kind: 'drill', name: 'drill', source: 'drill_btn', target: 'drill_btn' },
    ],
    metadata: {
      interaction_ir: {
        pages: [
          {
            drills: [
              {
                allow_drill_down: false, allow_drill_up: false, drill_id: 'd', drill_through_page_id: 'detail',
                hierarchy_levels: ['Region'], target_visual_id: 'drill_btn',
              },
              {
                allow_drill_down: false, allow_drill_up: false, drill_id: 'chart', drill_through_page_id: 'detail',
                hierarchy_levels: ['Region'], target_visual_id: 'region_chart',
              },
            ],
            navigations: [
              { action_id: 'gone', kind: 'page_nav', target_page_id: 'missing', trigger_source_id: 'stale_btn' },
            ],
            page_id: 'overview',
          },
          {
            navigations: [{ action_id: 'b', kind: 'back', target_page_id: null, trigger_source_id: 'back_btn' }],
            page_id: 'detail',
          },
        ],
        schema_version: '1.1.0',
      },
      origin: 'power_bi',
      page_titles: { detail: 'Detail', overview: 'Overview' },
    },
    schema_version: '2.1.0',
    visuals: [
      {
        data_roles: { category: 'field:Region', value: 'measure:Sales' }, kind: 'bar', name: 'region_chart',
        page: 'overview', title: 'Sales by region',
        query: {
          from_datasource: 'Sales',
          select: [{ alias: 'Region', expression: { entity: 'Accounts', kind: 'field_ref', name: 'Region' } }],
        },
      },
      { kind: 'custom_visual', name: 'drill_btn', page: 'overview', title: 'Drill through to Detail' },
      { kind: 'custom_visual', name: 'nav_btn', page: 'overview', title: 'Open detail' },
      { kind: 'custom_visual', name: 'stale_btn', page: 'overview', title: 'Insights' },
      { data_roles: { value: 'measure:Sales' }, kind: 'card', name: 'detail_card', page: 'detail', query },
      { kind: 'custom_visual', name: 'back_btn', page: 'detail', title: 'actionButton' },
    ],
  };
}

describe('report action buttons', () => {
  it('derives only button actions whose target page exists', () => {
    expect([...reportActionsFromPlan(plan())]).toEqual([
      ['nav_btn', { kind: 'page', targetPageId: 'detail' }],
      ['drill_btn', { fields: ['Region'], kind: 'drillthrough', targetPageId: 'detail' }],
      ['back_btn', { kind: 'back' }],
    ]);
  });

  it('drills through with the selected value, then navigates back and by page action', async () => {
    const originalFetch = globalThis.fetch;
    const queryFetch = vi.fn().mockResolvedValue({
      json: async () => ({ results: [{ dataset: { rows: [{ Sales: 7 }] }, status: 200 }] }),
      ok: true,
      status: 200,
    });
    globalThis.fetch = queryFetch as typeof fetch;
    const payload: RuntimePayload = {
      plan: plan(),
      results: {
        schema_version: '2.0.0',
        visuals: {
          detail_card: { 'measure:Sales': [42] },
          region_chart: { 'field:Region': ['East', 'West'], 'measure:Sales': [42, 7] },
        },
      },
    };
    try {
      const { rerender } = render(<App endpoint="/api/versions/v-1/runtime" initialPayload={payload} />);
      const drillButton = () => screen.getByRole('button', { name: 'Drill through to Detail' }) as HTMLButtonElement;
      expect(drillButton().disabled).toBe(true);
      expect(drillButton().title).toContain('Region');
      expect(screen.queryByRole('button', { name: 'Insights' })).toBeNull();

      fireEvent.click(screen.getAllByRole('button', { name: 'Select West' })[0]);
      expect(drillButton().disabled).toBe(false);
      rerender(<App endpoint="/api/versions/v-1/runtime" initialPayload={{ ...payload, plan: { ...payload.plan } }} />);
      expect(drillButton().disabled).toBe(true);

      fireEvent.click(screen.getAllByRole('button', { name: 'Select West' })[0]);
      const drill = drillButton();
      expect(drill.disabled).toBe(false);
      expect(queryFetch).not.toHaveBeenCalled();

      fireEvent.click(drill);
      expect(screen.getByRole('heading', { level: 1 }).textContent).toBe('Detail');
      await waitFor(() => expect(queryFetch).toHaveBeenCalledOnce());
      expect(JSON.parse(String(queryFetch.mock.calls[0][1].body)).queries[0].filters).toContainEqual({
        expression: { entity: 'Accounts', kind: 'field_ref', name: 'Region' },
        op: 'in',
        values: ['West'],
      });

      fireEvent.click(screen.getByRole('button', { name: 'Atrás' }));
      expect(screen.getByRole('heading', { level: 1 }).textContent).toBe('Overview');

      fireEvent.click(screen.getByRole('button', { name: 'Open detail' }));
      expect(screen.getByRole('heading', { level: 1 }).textContent).toBe('Detail');
    } finally {
      globalThis.fetch = originalFetch;
    }
  });
});
