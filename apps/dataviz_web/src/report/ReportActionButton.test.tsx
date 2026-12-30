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
  it('keeps imported button and chart title styles separate from the automatic ink', async () => {
    const base = plan();
    const visuals = base.visuals.map((item) => ({ ...item, properties: {
      background_color: '#111111', text_color: item.name === 'nav_btn' ? '#ABCDEF' : '#4477AA', vertical_align: 'top',
    } }));
    const view = render(<App initialPayload={{
      plan: { ...base, metadata: { ...base.metadata, pbi_backgrounds: true }, visuals },
      results: { schema_version: '2.0.0', visuals: { detail_card: { 'measure:Sales': [42] }, region_chart: { 'field:Region': ['East'], 'measure:Sales': [42] } } },
    }} />);
    const button = await view.findByRole('button', { name: 'Open detail' });
    const article = button.closest('article')!;
    expect(article.style.getPropertyValue('--pbi-color')).toBe('#ABCDEF');
    expect(article.style.getPropertyValue('--pbi-vertical')).toBe('start');
    expect(article.dataset.pbiText).toContain('--pbi-phone');
    const chart = view.container.querySelector<HTMLElement>('[data-visual="region_chart"]')!;
    expect(chart.style.getPropertyValue('--pbi-color')).toBe('#4477AA');
    expect(chart.style.getPropertyValue('--dv-ink')).toBe('#f1f5f9');
    expect(chart.dataset.pbiText).not.toContain('--pbi-phone');
    view.unmount();
  });

  it('derives only button actions whose target page exists', () => {
    expect([...reportActionsFromPlan(plan())]).toEqual([
      ['nav_btn', { kind: 'page', targetPageId: 'detail' }],
      ['drill_btn', { fields: ['Region'], kind: 'drillthrough', targetPageId: 'detail' }],
      ['back_btn', { kind: 'back' }],
    ]);
  });

  it('leaves hidden pages out of the tabs and still opens them from a button', () => {
    const base = plan();
    const show = (hidden_pages: string[]) => render(<App initialPayload={{
      plan: { ...base, metadata: { ...base.metadata, hidden_pages }, visuals: [...base.visuals, { kind: 'text_box', name: 'note', page: 'notes', title: 'Note' }] },
      results: { schema_version: '2.0.0', visuals: { detail_card: { 'measure:Sales': [42] }, region_chart: { 'field:Region': ['East'], 'measure:Sales': [42] } } },
    }} />);
    const tabs = () => [...document.querySelectorAll('.dv-page-nav button')].map((tab) => tab.textContent);
    const page = () => document.querySelector<HTMLElement>('.dv-page')?.dataset.page;

    const first = show(['detail']);
    expect(tabs()).toEqual(['Overview', 'notes']);
    fireEvent.click(screen.getByRole('button', { name: 'Open detail' }));
    expect(page()).toBe('detail');
    expect(document.querySelector('.dv-page-nav [aria-current]')).toBeNull();
    first.unmount();

    const landing = show(['overview', 'detail']);
    expect(page()).toBe('notes');
    expect(tabs()).toEqual([]);
    expect(screen.queryByText('Volver a Overview')).toBeNull();
    landing.unmount();

    show(['overview', 'detail', 'notes']);
    expect(page()).toBe('overview');
    expect(tabs()).toEqual(['Overview', 'Detail', 'notes']);
  });

  it('keeps a button whose page is empty in the source report, without opening it', () => {
    const base = plan();
    render(<App initialPayload={{
      plan: { ...base, interactions: [{ kind: 'page_navigation', name: 'open', source: 'nav_btn', target: 'blank' }], metadata: { origin: 'tableau' } },
      results: { schema_version: '2.0.0', visuals: {} },
    }} />);
    expect(screen.getByTitle('La página de destino está vacía').hasAttribute('disabled')).toBe(true);
  });

  it('opens the page of a migrated Tableau button and leaves mark actions on their sheet', () => {
    const base = plan();
    const migrated: RuntimePayload['plan'] = {
      ...base,
      interactions: [
        { kind: 'page_navigation', name: 'open', source: 'nav_btn', target: 'detail' },
        { kind: 'page_navigation', name: 'mark', source: 'hidden_chart', target: 'detail', values: ['Go', 'select'] },
      ],
      metadata: { origin: 'tableau' },
      visuals: [...base.visuals, { kind: 'bar', name: 'hidden_chart', page: 'overview', title: 'Unavailable chart' }],
    };
    expect([...reportActionsFromPlan(migrated).keys()]).toEqual(['nav_btn']);
    render(<App initialPayload={{
      plan: migrated,
      results: {
        schema_version: '2.0.0',
        visuals: {
          detail_card: { 'measure:Sales': [42] },
          region_chart: { 'field:Region': ['East'], 'measure:Sales': [42] },
        },
      },
    }} />);
    fireEvent.click(screen.getByRole('button', { name: 'Open detail' }));
    expect(document.querySelector('[data-page="detail"]')).not.toBeNull();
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

      fireEvent.click(screen.getAllByRole('button', { name: 'Seleccionar West' })[0]);
      expect(drillButton().disabled).toBe(false);
      rerender(<App endpoint="/api/versions/v-1/runtime" initialPayload={{ ...payload, plan: { ...payload.plan } }} />);
      expect(drillButton().disabled).toBe(true);

      fireEvent.click(screen.getAllByRole('button', { name: 'Seleccionar West' })[0]);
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

  it.each([['', 'Ir a página'], ['Flag', 'Flag']])('keeps the picture of an image with an action (alt "%s")', async (alt, name) => {
    const base = plan();
    const image = { alt, fit: 'contain' as const };
    render(<App initialPayload={{
      plan: { ...base, visuals: base.visuals.map((item) => item.name === 'nav_btn' ? { ...item, image, kind: 'image', title: 'image' } : item) },
      results: { schema_version: '2.0.0', visuals: {} },
    }} />);
    const button = screen.getByRole('button', { name });
    await waitFor(() => expect(button.querySelector('[role="note"]')).not.toBeNull());
    fireEvent.click(button);
    expect(screen.getByRole('heading', { level: 1 }).textContent).toBe('Detail');
  });

  it('reads the visuals a bookmark button shows and hides', () => {
    const base = plan();
    const withBookmark = (navigation: Record<string, unknown>): RuntimePayload['plan'] => ({
      ...base,
      interactions: [],
      metadata: { interaction_ir: { pages: [{ navigations: [{ kind: 'bookmark', trigger_source_id: 'nav_btn', ...navigation }], page_id: 'overview' }] } },
    });
    const lists = { hide: ['region_chart'], show: ['drill_btn'] };
    expect(reportActionsFromPlan(withBookmark({ parameters: lists, target_page_id: null })).get('nav_btn'))
      .toEqual({ ...lists, kind: 'bookmark', targetPageId: null });
    expect(reportActionsFromPlan(withBookmark({ target_page_id: 'detail' })).get('nav_btn'))
      .toEqual({ hide: [], kind: 'bookmark', show: [], targetPageId: 'detail' });
    expect(reportActionsFromPlan(withBookmark({ parameters: lists, target_page_id: 'missing' })).get('nav_btn'))
      .toEqual({ ...lists, kind: 'bookmark', targetPageId: null, missingPageId: 'missing' });
    expect(reportActionsFromPlan(withBookmark({ parameters: { resets_data: true } })).get('nav_btn')?.kind).toBe('bookmark');
    expect(reportActionsFromPlan(withBookmark({ parameters: { reset_visuals: ['region'], resets_data: true } })).get('nav_btn'))
      .toMatchObject({ reset: ['region'] });
    expect(reportActionsFromPlan(withBookmark({ target_page_id: null })).size).toBe(0);
  });
});
